//! Настройки: размер окна, последняя папка, тема. Хранятся в %APPDATA%\Deleter.

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub window: [f32; 2],
    pub maximized: bool,
    pub last_dir: Option<PathBuf>,
    pub dark: bool,
    /// Код языка из `i18n::LANGS`.
    pub lang: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            window: [1280.0, 800.0],
            maximized: false,
            last_dir: None,
            dark: true,
            lang: "en".into(),
        }
    }
}

/// Папка для настроек и журнала ошибок.
pub fn data_dir() -> PathBuf {
    let dir = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Deleter");
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn log_path() -> PathBuf {
    data_dir().join("errors.log")
}

/// Если файла нет или он повреждён, берутся значения по умолчанию.
pub fn load() -> Config {
    fs::read(data_dir().join("config.json"))
        .ok()
        .and_then(|text| serde_json::from_slice(&text).ok())
        .unwrap_or_default()
}

pub fn save(config: &Config) -> anyhow::Result<()> {
    fs::write(data_dir().join("config.json"), serde_json::to_vec_pretty(config)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_config_without_language_still_loads() {
        let c: Config = serde_json::from_str(r#"{"dark":false}"#).unwrap();
        assert_eq!((c.dark, c.lang.as_str()), (false, "en"));
    }
}
