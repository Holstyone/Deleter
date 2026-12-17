//! Чтение папок, подсчёт размеров, фильтры и план удаления.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use rayon::prelude::*;
use windows_sys::Win32::Storage::FileSystem::{GetLogicalDrives, FILE_ATTRIBUTE_DIRECTORY};

use crate::i18n::{self, t};

// ---------- Пути ----------

/// Добавляет префикс `\\?\`, чтобы работали пути длиннее 260 символов.
pub fn to_verbatim(path: &Path) -> PathBuf {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return path.to_path_buf();
    };
    // Для \\server\share две первые косые черты заменяются на \\?\UNC\.
    let (mut out, skip) = match prefix.kind() {
        Prefix::Disk(_) => (OsString::from(r"\\?\"), 0),
        Prefix::UNC(..) => (OsString::from(r"\\?\UNC\"), 2),
        _ => return path.to_path_buf(),
    };
    // После `\\?\` Windows не разбирает `/` и `..`, поэтому сначала нормализуем.
    let full = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let wide: Vec<u16> = full.as_os_str().encode_wide().skip(skip).collect();
    out.push(OsString::from_wide(&wide));
    out.into()
}

/// Убирает `\\?\` для показа пользователю и для оболочки Windows.
pub fn strip_verbatim(path: &Path) -> PathBuf {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return path.to_path_buf();
    };
    // Сколько символов префикса отрезать и что поставить вместо них.
    let (skip, start) = match prefix.kind() {
        Prefix::VerbatimDisk(_) => (4, ""),
        Prefix::VerbatimUNC(..) => (8, r"\\"),
        _ => return path.to_path_buf(),
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().skip(skip).collect();
    let mut out = OsString::from(start);
    out.push(OsString::from_wide(&wide));
    out.into()
}

/// Список дисков: `C:\`, `D:\`…
pub fn drives() -> Vec<PathBuf> {
    // SAFETY: функция без параметров, возвращает битовую маску.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| PathBuf::from(format!(r"{}:\", (b'A' + i) as char)))
        .collect()
}

// ---------- Список файлов в папке ----------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Folder,
    Link,
    Image,
    Document,
    Archive,
    Executable,
    Media,
    Other,
}

impl Kind {
    fn from_ext(ext: &str) -> Self {
        match ext {
            "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "ico" | "svg" | "tif" | "tiff"
            | "heic" | "psd" | "raw" | "cr2" | "nef" => Kind::Image,
            "txt" | "md" | "pdf" | "doc" | "docx" | "odt" | "rtf" | "xls" | "xlsx" | "csv"
            | "ppt" | "pptx" | "log" | "json" | "xml" | "html" | "htm" | "ini" | "yaml" | "yml"
            | "toml" => Kind::Document,
            "zip" | "rar" | "7z" | "tar" | "gz" | "xz" | "bz2" | "zst" | "iso" | "cab" => {
                Kind::Archive
            }
            "exe" | "msi" | "bat" | "cmd" | "ps1" | "com" | "dll" | "sys" => Kind::Executable,
            "mp4" | "mkv" | "avi" | "mov" | "webm" | "wmv" | "mp3" | "wav" | "flac" | "ogg"
            | "m4a" | "aac" => Kind::Media,
            _ => Kind::Other,
        }
    }
}

fn extension(name_lower: &str) -> String {
    let ext = Path::new(name_lower).extension();
    ext.map(|e| e.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Название типа на текущем языке.
fn type_name(kind: Kind, ext: &str) -> String {
    let title = match kind {
        Kind::Folder => return t("Folder").to_owned(),
        Kind::Link => return t("Link").to_owned(),
        Kind::Other => t("File"),
        Kind::Image => t("Image"),
        Kind::Document => t("Document"),
        Kind::Archive => t("Archive"),
        Kind::Executable => t("Program"),
        Kind::Media => t("Media"),
    };
    let ext = ext.to_uppercase();
    // «ZIP archive», но «Архив ZIP».
    match i18n::current().code {
        "en" | "de" | "nl" | "sv" | "tr" | "zh" | "ja" | "ko" => format!("{ext} {title}"),
        _ => format!("{title} {ext}"),
    }
    .trim()
    .to_owned()
}

/// Строка таблицы.
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    /// Имя в нижнем регистре: для сортировки и поиска.
    pub name_lower: String,
    pub type_name: String,
    pub kind: Kind,
    /// Для папки `None`, пока размер не посчитан.
    pub size: Option<u64>,
    /// Размер папки уже поставлен в очередь.
    pub size_requested: bool,
    pub modified: Option<SystemTime>,
    pub selected: bool,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        self.kind == Kind::Folder
    }

    /// Обновляет название типа после смены языка.
    pub fn translate(&mut self) {
        self.type_name = type_name(self.kind, &extension(&self.name_lower));
    }
}

/// Читает содержимое папки (без вложенных). Вызывать из фонового потока.
pub fn list_dir(dir: &Path) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    for item in fs::read_dir(to_verbatim(dir))? {
        let item = item?;
        // В Windows это не отдельный запрос к диску: данные пришли вместе с именем.
        let meta = item.metadata()?;
        let name = item.file_name().to_string_lossy().into_owned();
        let name_lower = name.to_lowercase();
        let ext = extension(&name_lower);
        let kind = if meta.is_symlink() {
            Kind::Link
        } else if meta.is_dir() {
            Kind::Folder
        } else {
            Kind::from_ext(&ext)
        };
        out.push(Entry {
            path: strip_verbatim(&item.path()),
            name_lower,
            name,
            type_name: type_name(kind, &ext),
            kind,
            size: (kind != Kind::Folder).then_some(meta.len()),
            size_requested: false,
            modified: meta.modified().ok(),
            selected: false,
        });
    }
    Ok(out)
}

/// Вложенные папки для дерева.
pub fn list_subdirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(items) = fs::read_dir(to_verbatim(dir)) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = items
        .flatten()
        .filter(|i| i.file_type().is_ok_and(|t| t.is_dir()))
        .map(|i| strip_verbatim(&i.path()))
        .collect();
    out.sort_by_cached_key(|p| p.to_string_lossy().to_lowercase());
    out
}

// ---------- Фильтры ----------

/// Подходит ли имя под запрос. `*` и `?` включают режим маски, иначе ищется подстрока.
/// Несколько условий разделяются точкой с запятой: `*.tmp;*.log`.
pub fn name_matches(name_lower: &str, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    let mut parts = query.split(';').map(str::trim).filter(|p| !p.is_empty()).peekable();
    if parts.peek().is_none() {
        return true;
    }
    parts.any(
        |p| {
            if p.contains(['*', '?']) {
                wildcard(p, name_lower)
            } else {
                name_lower.contains(p)
            }
        },
    )
}

fn wildcard(mask: &str, name: &str) -> bool {
    let (m, n): (Vec<char>, Vec<char>) = (mask.chars().collect(), name.chars().collect());
    let (mut i, mut j) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while j < n.len() {
        if i < m.len() && m[i] == '*' {
            star = Some((i, j));
            i += 1;
        } else if i < m.len() && (m[i] == '?' || m[i] == n[j]) {
            i += 1;
            j += 1;
        } else if let Some((si, sj)) = star {
            // Звёздочка забирает ещё один символ.
            i = si + 1;
            j = sj + 1;
            star = Some((si, sj + 1));
        } else {
            return false;
        }
    }
    m[i..].iter().all(|c| *c == '*')
}

/// Граница фильтра «старше N дней».
pub fn age_cutoff(now: SystemTime, days: u32) -> SystemTime {
    now.checked_sub(Duration::from_secs(u64::from(days) * 86_400)).unwrap_or(SystemTime::UNIX_EPOCH)
}

/// Изменён ли раньше границы. Неизвестная дата считается новой, чтобы не удалить лишнего.
pub fn is_older(modified: Option<SystemTime>, cutoff: SystemTime) -> bool {
    modified.is_some_and(|m| m < cutoff)
}

// ---------- Параллельный обход ----------

struct Found {
    path: PathBuf,
    size: u64,
    modified: Option<SystemTime>,
    /// Настоящая папка, в которую нужно зайти (не ссылка).
    is_dir: bool,
    /// Ссылка или junction на папку: удаляется как папка, внутрь не заходим.
    is_dir_link: bool,
}

impl Found {
    fn new(path: PathBuf, meta: &fs::Metadata) -> Self {
        let link = meta.is_symlink();
        let dir_attr = meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0;
        Found {
            path,
            size: if dir_attr || link { 0 } else { meta.len() },
            modified: meta.modified().ok(),
            is_dir: dir_attr && !link,
            is_dir_link: dir_attr && link,
        }
    }
}

/// Обходит папку параллельно и отдаёт содержимое каждой папки в `visit`.
/// Папки ставятся в очередь rayon, без рекурсии: глубина вложенности не ограничена стеком.
fn walk<F>(root: PathBuf, cancel: &AtomicBool, visit: &F)
where
    F: Fn(&Path, u32, io::Result<Vec<Found>>) + Sync,
{
    fn step<'s, F>(
        s: &rayon::Scope<'s>,
        dir: PathBuf,
        depth: u32,
        cancel: &'s AtomicBool,
        visit: &'s F,
    ) where
        F: Fn(&Path, u32, io::Result<Vec<Found>>) + Sync,
    {
        if cancel.load(Relaxed) {
            return;
        }
        let items = fs::read_dir(&dir).and_then(|items| {
            items
                .map(|i| i.and_then(|i| Ok(Found::new(i.path(), &i.metadata()?))))
                .collect::<io::Result<Vec<_>>>()
        });
        for sub in items.iter().flatten().filter(|f| f.is_dir) {
            let path = sub.path.clone();
            s.spawn(move |s| step(s, path, depth + 1, cancel, visit));
        }
        visit(&dir, depth, items);
    }
    rayon::scope(|s| step(s, root, 0, cancel, visit));
}

/// Счётчики, которые видны интерфейсу во время обхода.
#[derive(Default)]
pub struct Stats {
    pub files: AtomicU64,
    pub dirs: AtomicU64,
    pub bytes: AtomicU64,
    /// Папки, которые не удалось прочитать.
    pub errors: AtomicU64,
}

/// Считает файлы и общий размер папки.
pub fn dir_stats(dir: &Path, cancel: &AtomicBool, stats: &Stats) {
    let visit = |_: &Path, _: u32, items: io::Result<Vec<Found>>| match items {
        Ok(items) => {
            let dirs = items.iter().filter(|f| f.is_dir).count() as u64;
            stats.dirs.fetch_add(dirs, Relaxed);
            stats.files.fetch_add(items.len() as u64 - dirs, Relaxed);
            stats.bytes.fetch_add(items.iter().map(|f| f.size).sum(), Relaxed);
        }
        Err(_) => {
            stats.errors.fetch_add(1, Relaxed);
        }
    };
    walk(to_verbatim(dir), cancel, &visit);
}

// ---------- План удаления ----------

#[derive(Clone, Debug)]
pub struct ErrorItem {
    pub path: PathBuf,
    pub message: String,
}

pub struct FileItem {
    pub path: PathBuf,
    pub size: u64,
    pub is_dir_link: bool,
}

pub struct DirItem {
    pub path: PathBuf,
    pub depth: u32,
}

/// Что будет удалено для одного выбранного пользователем пути.
pub struct RootPlan {
    pub path: PathBuf,
    pub files: Vec<FileItem>,
    pub dirs: Vec<DirItem>,
    /// Файлы, оставленные фильтром «старше N дней».
    pub skipped: u64,
    pub errors: Vec<ErrorItem>,
}

/// Точный список того, что увидел и подтвердил пользователь. Удаляется только он.
pub struct Plan {
    pub roots: Vec<RootPlan>,
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
    pub skipped: u64,
    pub errors: u64,
}

/// Составляет план. С `cutoff` всё, что изменено позже этой даты, остаётся на месте,
/// в том числе внутри выбранных папок.
pub fn build_plan(
    roots: &[PathBuf],
    cutoff: Option<SystemTime>,
    cancel: &AtomicBool,
    stats: &Stats,
) -> Plan {
    let roots: Vec<RootPlan> =
        roots.par_iter().map(|r| plan_root(r, cutoff, cancel, stats)).collect();
    Plan {
        files: roots.iter().map(|r| r.files.len() as u64).sum(),
        dirs: roots.iter().map(|r| r.dirs.len() as u64).sum(),
        bytes: roots.iter().flat_map(|r| &r.files).map(|f| f.size).sum(),
        skipped: roots.iter().map(|r| r.skipped).sum(),
        errors: roots.iter().map(|r| r.errors.len() as u64).sum(),
        roots,
    }
}

fn plan_root(
    root: &Path,
    cutoff: Option<SystemTime>,
    cancel: &AtomicBool,
    stats: &Stats,
) -> RootPlan {
    /// То, что собирают потоки обхода.
    struct Acc {
        plan: RootPlan,
        /// Пути, которые останутся на месте: их родителей удалять нельзя.
        kept: Vec<PathBuf>,
    }
    let root = to_verbatim(root);
    let acc = Mutex::new(Acc {
        plan: RootPlan {
            path: root.clone(),
            files: Vec::new(),
            dirs: Vec::new(),
            skipped: 0,
            errors: Vec::new(),
        },
        kept: Vec::new(),
    });

    // Раскладывает содержимое одной папки по спискам.
    let add = |items: Vec<Found>, depth: u32| {
        let mut files = Vec::with_capacity(items.len());
        let (mut dirs, mut kept) = (Vec::new(), Vec::new());
        let (mut bytes, mut skipped) = (0, 0);
        for f in items {
            if cutoff.is_some_and(|c| !is_older(f.modified, c)) {
                skipped += u64::from(!f.is_dir);
                kept.push(f.path);
            } else if f.is_dir {
                dirs.push(DirItem { path: f.path, depth });
            } else {
                bytes += f.size;
                files.push(FileItem { path: f.path, size: f.size, is_dir_link: f.is_dir_link });
            }
        }
        stats.files.fetch_add(files.len() as u64, Relaxed);
        stats.dirs.fetch_add(dirs.len() as u64, Relaxed);
        stats.bytes.fetch_add(bytes, Relaxed);
        let mut acc = acc.lock().unwrap();
        acc.plan.files.append(&mut files);
        acc.plan.dirs.append(&mut dirs);
        acc.plan.skipped += skipped;
        acc.kept.append(&mut kept);
    };
    let fail = |path: &Path, e: io::Error| {
        let mut acc = acc.lock().unwrap();
        acc.plan.errors.push(ErrorItem { path: strip_verbatim(path), message: e.to_string() });
        acc.kept.push(path.to_path_buf());
    };

    match fs::symlink_metadata(&root) {
        Ok(meta) => {
            let found = Found::new(root.clone(), &meta);
            let is_dir = found.is_dir;
            add(vec![found], 0);
            if is_dir {
                let visit = |dir: &Path, depth: u32, items: io::Result<Vec<Found>>| match items {
                    Ok(items) => add(items, depth + 1),
                    Err(e) => fail(dir, e),
                };
                walk(root.clone(), cancel, &visit);
            }
        }
        Err(e) => fail(&root, e),
    }

    let Acc { mut plan, kept } = acc.into_inner().unwrap();
    if !kept.is_empty() {
        let mut blocked: HashSet<&Path> = HashSet::new();
        for path in &kept {
            for p in path.ancestors().take_while(|p| p.starts_with(&root)) {
                if !blocked.insert(p) {
                    break;
                }
            }
        }
        plan.dirs.retain(|d| !blocked.contains(d.path.as_path()));
    }
    plan
}

// ---------- Помощники для тестов ----------

#[cfg(test)]
pub fn test_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("deleter_test_{}_{name}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(test)]
pub fn make_junction(link: &Path, target: &Path) {
    let out = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .unwrap();
    assert!(out.status.success(), "mklink не сработал");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mask_filter() {
        assert!(name_matches("a.tmp", "*.tmp"));
        assert!(name_matches("отчёт.tmp", "*.TMP"));
        assert!(!name_matches("a.tmp.bak", "*.tmp"));
        assert!(name_matches("file1.log", "file?.log"));
        assert!(!name_matches("file12.log", "file?.log"));
        assert!(name_matches("axbxc", "a*b*c"));
        assert!(name_matches("anything", "*"));
        assert!(name_matches("b.log", "*.tmp; *.log"));
        assert!(!name_matches("b.txt", "*.tmp;*.log"));
    }

    #[test]
    fn substring_filter() {
        assert!(name_matches("мой отчёт.docx", "ОТЧЁТ"));
        assert!(!name_matches("photo.png", "отчёт"));
        assert!(name_matches("photo.png", "  "));
        assert!(name_matches("photo.png", ""));
        // Точка без звёздочки это обычный символ.
        assert!(!name_matches("photopng", ".png"));
    }

    #[test]
    fn age_filter() {
        let now = SystemTime::now();
        let cutoff = age_cutoff(now, 30);
        let days = |d: u64| Some(now - Duration::from_secs(d * 86_400));
        assert!(is_older(days(31), cutoff));
        assert!(!is_older(days(29), cutoff));
        assert!(!is_older(None, cutoff));
        // Огромное число дней не должно приводить к панике.
        assert!(!is_older(days(1), age_cutoff(now, u32::MAX)));
    }

    #[test]
    fn verbatim_paths() {
        let cases = [
            (r"C:\a\b", r"\\?\C:\a\b"),
            (r"C:\", r"\\?\C:\"),
            (r"\\srv\share\a", r"\\?\UNC\srv\share\a"),
        ];
        for (plain, long) in cases {
            assert_eq!(to_verbatim(Path::new(plain)).as_os_str(), long);
            assert_eq!(strip_verbatim(Path::new(long)).as_os_str(), plain);
        }
        assert_eq!(to_verbatim(Path::new(r"C:/a/../b")).as_os_str(), r"\\?\C:\b");
        assert_eq!(to_verbatim(Path::new(r"\\?\C:\a.")).as_os_str(), r"\\?\C:\a.");
    }

    #[test]
    fn stats_count_files_and_bytes() {
        let dir = test_dir("stats");
        fs::create_dir_all(dir.join("a/b")).unwrap();
        fs::write(dir.join("1.bin"), [0u8; 10]).unwrap();
        fs::write(dir.join("a/b/2.bin"), [0u8; 32]).unwrap();
        let stats = Stats::default();
        dir_stats(&dir, &AtomicBool::new(false), &stats);
        assert_eq!(stats.files.load(Relaxed), 2);
        assert_eq!(stats.dirs.load(Relaxed), 2);
        assert_eq!(stats.bytes.load(Relaxed), 42);
        fs::remove_dir_all(&dir).unwrap();
    }
}
