//! Язык интерфейса. Английский текст служит ключом, переводы лежат в `lang/*.json`.
//!
//! Чтобы добавить язык, положите рядом `lang/xx.json` и допишите строку в `LANGS`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::OnceLock;

pub struct Language {
    /// Код языка, он же имя файла и значение в config.json.
    pub code: &'static str,
    /// Название на самом языке.
    pub name: &'static str,
    /// Название на английском.
    pub english: &'static str,
    json: &'static str,
    table: OnceLock<HashMap<String, String>>,
    /// Системный шрифт, если в Noto Sans нет нужных букв, и его сдвиг вниз
    /// в долях кегля, чтобы буквы стояли вровень с латиницей.
    pub font: Option<(&'static str, f32)>,
}

macro_rules! lang {
    ($code:literal, $name:literal, $english:literal, $font:expr) => {
        Language {
            code: $code,
            name: $name,
            english: $english,
            json: include_str!(concat!("../lang/", $code, ".json")),
            table: OnceLock::new(),
            font: $font,
        }
    };
}

/// Первый язык основной: он включён по умолчанию.
pub static LANGS: [Language; 20] = [
    Language {
        code: "en",
        name: "English",
        english: "English",
        json: "{}",
        table: OnceLock::new(),
        font: None,
    },
    lang!("ru", "Русский", "Russian", None),
    lang!("uk", "Українська", "Ukrainian", None),
    lang!("be", "Беларуская", "Belarusian", None),
    lang!("pl", "Polski", "Polish", None),
    lang!("de", "Deutsch", "German", None),
    lang!("fr", "Français", "French", None),
    lang!("es", "Español", "Spanish", None),
    lang!("it", "Italiano", "Italian", None),
    lang!("pt", "Português", "Portuguese", None),
    lang!("nl", "Nederlands", "Dutch", None),
    lang!("cs", "Čeština", "Czech", None),
    lang!("ro", "Română", "Romanian", None),
    lang!("lt", "Lietuvių", "Lithuanian", None),
    lang!("sv", "Svenska", "Swedish", None),
    lang!("tr", "Türkçe", "Turkish", None),
    lang!("bg", "Български", "Bulgarian", None),
    lang!("zh", "中文", "Chinese", Some(("msyh.ttc", 0.0))),
    lang!("ja", "日本語", "Japanese", Some(("YuGothM.ttc", 0.25))),
    lang!("ko", "한국어", "Korean", Some(("malgun.ttf", 0.0))),
];

/// Номер языка в `LANGS`. Общий для всех потоков: сообщения создаются и в фоновых.
static CURRENT: AtomicUsize = AtomicUsize::new(0);

pub fn current() -> &'static Language {
    &LANGS[CURRENT.load(Relaxed)]
}

/// Включает язык по коду. Неизвестный код означает английский.
pub fn set(code: &str) {
    let index = LANGS.iter().position(|l| l.code.eq_ignore_ascii_case(code));
    CURRENT.store(index.unwrap_or(0), Relaxed);
}

/// Кириллические языки пишут «КБ» вместо «KB».
pub fn cyrillic_units() -> bool {
    matches!(current().code, "ru" | "uk" | "be" | "bg")
}

/// Перевод английского текста на текущий язык.
pub fn t(text: &'static str) -> &'static str {
    let lang = current();
    let table = lang.table.get_or_init(|| serde_json::from_str(lang.json).unwrap_or_default());
    table.get(text).map_or(text, String::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::Path;

    /// Ключи из всех вызовов `t("…")` в исходниках.
    fn keys_in_code(dir: &Path, out: &mut BTreeSet<String>) {
        for item in std::fs::read_dir(dir).unwrap() {
            let path = item.unwrap().path();
            if path.is_dir() {
                keys_in_code(&path, out);
            } else if path.file_name().unwrap() != "i18n.rs" {
                let code = std::fs::read_to_string(&path).unwrap();
                for (at, _) in code.match_indices("t(") {
                    let word = code[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_');
                    let rest = code[at + 2..].trim_start();
                    if let (false, Some(text)) = (word, rest.strip_prefix('"')) {
                        out.insert(text[..text.find('"').unwrap()].to_owned());
                    }
                }
            }
        }
    }

    #[test]
    fn every_language_has_every_string() {
        let mut keys = BTreeSet::new();
        keys_in_code(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/src")), &mut keys);
        assert!(keys.len() > 100);
        for lang in &LANGS[1..] {
            let table: HashMap<String, String> = serde_json::from_str(lang.json).unwrap();
            let have: BTreeSet<String> = table.keys().cloned().collect();
            let missing: Vec<_> = keys.difference(&have).collect();
            let extra: Vec<_> = have.difference(&keys).collect();
            assert!(missing.is_empty(), "{}: нет перевода {missing:?}", lang.code);
            assert!(extra.is_empty(), "{}: лишние строки {extra:?}", lang.code);
            assert!(table.values().all(|v| !v.trim().is_empty()), "{}: пусто", lang.code);
        }
    }
}
