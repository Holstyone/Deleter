//! Предпросмотр: свойства, первые строки текста, миниатюра картинки.

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::windows::fs::MetadataExt;
use std::path::Path;
use std::time::SystemTime;

use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_ACP};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_ENCRYPTED,
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_SYSTEM,
};

use crate::i18n::t;
use crate::scan::to_verbatim;

const MAX_LINES: usize = 50;
const MAX_TEXT: u64 = 64 * 1024;
const MAX_IMAGE: u64 = 64 * 1024 * 1024;
const THUMB: u32 = 512;

pub struct Info {
    pub size: u64,
    pub created: Option<SystemTime>,
    pub modified: Option<SystemTime>,
    pub attributes: String,
    pub content: Content,
}

pub enum Content {
    /// Папка или ссылка: показывать нечего.
    None,
    Text(String),
    Image {
        size: [usize; 2],
        original: [u32; 2],
        rgba: Vec<u8>,
    },
    Note(&'static str),
}

/// Собирает сведения о файле или папке. Вызывать из фонового потока.
pub fn load(path: &Path) -> io::Result<Info> {
    let path = to_verbatim(path);
    let meta = fs::symlink_metadata(&path)?;
    let attrs = meta.file_attributes();
    let content = if meta.is_dir() || meta.is_symlink() {
        Content::None
    } else if attrs & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS) != 0 {
        // Чтение заставило бы OneDrive скачать файл.
        Content::Note(t("The file is stored in the cloud"))
    } else {
        load_content(&path, meta.len())
    };
    Ok(Info {
        size: meta.len(),
        created: meta.created().ok(),
        modified: meta.modified().ok(),
        attributes: describe_attributes(attrs),
        content,
    })
}

fn load_content(path: &Path, size: u64) -> Content {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "ico") {
        if size > MAX_IMAGE {
            return Content::Note(t("The image is too large for a thumbnail"));
        }
        return thumbnail(path).unwrap_or(Content::Note(t("Could not open the image")));
    }
    let mut data = Vec::new();
    match File::open(path).and_then(|f| f.take(MAX_TEXT).read_to_end(&mut data)) {
        Err(_) => Content::Note(t("No access to the content")),
        Ok(0) => Content::Note(t("The file is empty")),
        Ok(_) => match decode_text(&data) {
            Some(text) => {
                Content::Text(text.lines().take(MAX_LINES).collect::<Vec<_>>().join("\n"))
            }
            None => Content::Note(t("Preview is not available")),
        },
    }
}

fn thumbnail(path: &Path) -> Option<Content> {
    let mut reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(20_000);
    limits.max_image_height = Some(20_000);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    let original = [img.width(), img.height()];
    let big = original[0].max(original[1]) > THUMB;
    let rgba = if big { img.thumbnail(THUMB, THUMB) } else { img }.to_rgba8();
    Some(Content::Image {
        size: [rgba.width() as usize, rgba.height() as usize],
        original,
        rgba: rgba.into_raw(),
    })
}

/// Распознаёт UTF-8, UTF-16 с BOM и системную кодировку (для русской Windows это 1251).
/// `None`, если данные двоичные.
fn decode_text(data: &[u8]) -> Option<String> {
    let utf16 = |order: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = data[2..].as_chunks().0.iter().map(|b| order(*b)).collect();
        Some(String::from_utf16_lossy(&units))
    };
    match data {
        [0xFF, 0xFE, ..] => return utf16(u16::from_le_bytes),
        [0xFE, 0xFF, ..] => return utf16(u16::from_be_bytes),
        _ => {}
    }
    if data.contains(&0) {
        return None;
    }
    let data = data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(data);
    match std::str::from_utf8(data) {
        Ok(text) => Some(text.to_owned()),
        // Последний символ мог быть разрезан границей чтения.
        Err(e) if e.error_len().is_none() => {
            Some(String::from_utf8_lossy(&data[..e.valid_up_to()]).into_owned())
        }
        Err(_) => {
            let mut out = vec![0u16; data.len()];
            // SAFETY: длины обоих буферов переданы верно; символов не больше, чем байтов.
            let n = unsafe {
                MultiByteToWideChar(
                    CP_ACP,
                    0,
                    data.as_ptr(),
                    data.len() as i32,
                    out.as_mut_ptr(),
                    out.len() as i32,
                )
            };
            (n > 0).then(|| String::from_utf16_lossy(&out[..n as usize]))
        }
    }
}

fn describe_attributes(attrs: u32) -> String {
    let names: Vec<&str> = [
        (FILE_ATTRIBUTE_READONLY, t("read-only")),
        (FILE_ATTRIBUTE_HIDDEN, t("hidden")),
        (FILE_ATTRIBUTE_SYSTEM, t("system")),
        (FILE_ATTRIBUTE_ARCHIVE, t("archive")),
        (FILE_ATTRIBUTE_COMPRESSED, t("compressed")),
        (FILE_ATTRIBUTE_ENCRYPTED, t("encrypted")),
    ]
    .into_iter()
    .filter(|(flag, _)| attrs & flag != 0)
    .map(|(_, name)| name)
    .collect();
    if names.is_empty() {
        t("none").into()
    } else {
        names.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_text_and_rejects_binary() {
        assert_eq!(decode_text("привет".as_bytes()).unwrap(), "привет");
        assert_eq!(decode_text(b"\xEF\xBB\xBFabc").unwrap(), "abc");
        assert_eq!(decode_text(b"\xFF\xFEa\0b\0").unwrap(), "ab");
        assert!(decode_text(b"MZ\0\0\x01").is_none());
        // Обрезанный посередине символ UTF-8.
        assert_eq!(decode_text(&"аб".as_bytes()[..3]).unwrap(), "а");
    }

    #[test]
    fn text_is_limited_to_50_lines() {
        let dir = crate::scan::test_dir("preview");
        let file = dir.join("a.log");
        fs::write(&file, "строка\n".repeat(200)).unwrap();
        match load(&file).unwrap().content {
            Content::Text(t) => assert_eq!(t.lines().count(), 50),
            _ => panic!("ожидался текст"),
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
