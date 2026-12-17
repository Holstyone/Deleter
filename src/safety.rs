//! Защита от удаления системных папок.

use std::path::{Component, Path, PathBuf, Prefix};

use crate::i18n::t;
use crate::scan::{strip_verbatim, to_verbatim};

/// Путь, разобранный на части в нижнем регистре: `["c:", "users", "ivan"]`.
type Key = Vec<String>;

/// Набор защищённых путей.
pub struct Guard {
    /// Нельзя удалять ни саму папку, ни что-либо внутри неё.
    trees: Vec<Key>,
    /// Нельзя удалять папку целиком, но содержимое можно.
    exact: Vec<Key>,
    /// Папки профилей (`C:\Users`): каждый профиль внутри тоже нельзя удалять целиком.
    profiles: Vec<Key>,
}

impl Guard {
    /// Собирает список из переменных окружения. Стандартные пути на C: добавляются всегда.
    pub fn from_env() -> Self {
        let env = |name: &str| std::env::var_os(name).map(PathBuf::from);
        let keys = |paths: Vec<Option<PathBuf>>, defaults: &[&str]| -> Vec<Key> {
            paths
                .into_iter()
                .flatten()
                .chain(defaults.iter().map(PathBuf::from))
                .filter_map(|p| key(&p))
                // Пустое значение или корень диска запретили бы вообще всё.
                .filter(|k| k.len() > 1)
                .collect()
        };
        let home = env("USERPROFILE");
        let users = home.as_ref().and_then(|h| h.parent().map(Path::to_path_buf));
        Guard {
            trees: keys(
                vec![
                    env("SystemRoot"),
                    env("ProgramFiles"),
                    env("ProgramFiles(x86)"),
                    env("ProgramW6432"),
                ],
                &[r"C:\Windows", r"C:\Program Files", r"C:\Program Files (x86)"],
            ),
            exact: keys(vec![home, env("ProgramData")], &[r"C:\ProgramData"]),
            profiles: keys(vec![users], &[r"C:\Users"]),
        }
    }

    /// Можно ли удалить путь. `Err` содержит причину запрета.
    ///
    /// Проверяется и путь как он записан, и настоящий путь на диске: так не обойти
    /// защиту через junction, короткое имя вида `PROGRA~1` или диск subst.
    pub fn check(&self, path: &Path) -> Result<(), String> {
        let shown = strip_verbatim(path);
        let absolute =
            std::path::absolute(&shown).map_err(|e| format!("{}: {e}", shown.display()))?;
        self.judge(&absolute)?;
        let real = real_path(path)
            .map_err(|e| format!("{}: {} ({e})", shown.display(), t("could not check the path")))?;
        self.judge(&real)
    }

    /// Проверка самого пути, без обращения к диску.
    fn judge(&self, path: &Path) -> Result<(), String> {
        let shown = strip_verbatim(path);
        let deny = |why: &str| Err(format!("{}: {why}", shown.display()));
        let Some(k) = key(path) else {
            return deny(t("unrecognized path"));
        };
        if k.len() == 1 {
            return deny(t("drive root"));
        }
        if self.trees.iter().any(|p| k.starts_with(p)) {
            return deny(t("system folder"));
        }
        if self.profiles.contains(&k) {
            return deny(t("folder with all user profiles"));
        }
        if self.exact.contains(&k)
            || self.profiles.iter().any(|p| k.len() == p.len() + 1 && k.starts_with(p))
        {
            return deny(t("an entire home or system folder"));
        }
        let mut all = self.trees.iter().chain(&self.exact).chain(&self.profiles);
        if all.any(|p| p.starts_with(&k)) {
            return deny(t("contains a protected folder"));
        }
        Ok(())
    }
}

/// Настоящий путь на диске. Для ссылки раскрывается только родитель:
/// удаляется сама ссылка, а не то, на что она указывает.
fn real_path(path: &Path) -> std::io::Result<PathBuf> {
    let path = to_verbatim(path);
    if path.symlink_metadata()?.is_symlink() {
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
            return Ok(parent.canonicalize()?.join(name));
        }
    }
    path.canonicalize()
}

/// Разбирает абсолютный путь. `None`, если формат неизвестен.
fn key(path: &Path) -> Option<Key> {
    let mut out = Key::new();
    for part in path.components() {
        match part {
            Component::Prefix(p) => out.push(match p.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
                    format!("{}:", (d as char).to_ascii_lowercase())
                }
                Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                    let share = share.to_string_lossy().to_lowercase();
                    match share.strip_suffix('$') {
                        // \\server\C$ это тот же диск C:, только по сети.
                        Some(d) if d.len() == 1 => format!("{d}:"),
                        _ => format!(r"\\{}\{share}", server.to_string_lossy().to_lowercase()),
                    }
                }
                _ => return None,
            }),
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                if out.len() > 1 {
                    out.pop();
                }
            }
            Component::Normal(name) => {
                if out.is_empty() {
                    return None; // относительный путь
                }
                out.push(name.to_string_lossy().to_lowercase());
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guard() -> Guard {
        let k = |p: &str| key(Path::new(p)).unwrap();
        Guard {
            trees: vec![k(r"C:\Windows"), k(r"C:\Program Files"), k(r"C:\Program Files (x86)")],
            exact: vec![k(r"D:\Profiles\ivan"), k(r"C:\ProgramData")],
            profiles: vec![k(r"C:\Users")],
        }
    }

    fn denied(p: &str) -> bool {
        guard().judge(Path::new(p)).is_err()
    }

    #[test]
    fn blocks_drive_roots() {
        for p in [r"C:\", r"c:\", "C:", r"D:\", r"\\?\C:\", r"\\server\share", r"C:\a\.."] {
            assert!(denied(p), "{p}");
        }
    }

    #[test]
    fn blocks_system_folders_and_their_content() {
        for p in [
            r"C:\Windows",
            r"c:\WINDOWS\",
            r"C:/Windows/System32",
            r"\\?\C:\Windows\System32\drivers",
            r"C:\Program Files",
            r"C:\Program Files (x86)\App",
            r"C:\Temp\..\Windows",
            r"\\localhost\C$\Windows",
        ] {
            assert!(denied(p), "{p}");
        }
    }

    #[test]
    fn blocks_users_and_whole_profiles() {
        for p in [r"C:\Users", r"C:\Users\ivan", r"C:\Users\Public\", r"D:\Profiles\Ivan"] {
            assert!(denied(p), "{p}");
        }
    }

    #[test]
    fn blocks_parent_of_protected() {
        assert!(denied(r"D:\Profiles"));
    }

    #[test]
    fn blocks_relative_paths() {
        assert!(denied("folder"));
    }

    #[test]
    fn allows_ordinary_paths() {
        for p in [
            r"C:\Users\ivan\Downloads",
            r"C:\Users\ivan\AppData\Local\Temp\x",
            r"C:\Temp",
            r"C:\Windows.old",
            r"C:\WindowsBackup",
            r"D:\Windows",
            r"\\server\share\dir",
        ] {
            assert!(!denied(p), "{p}");
        }
    }

    #[test]
    fn env_guard_blocks_real_system_paths() {
        let g = Guard::from_env();
        for name in ["SystemRoot", "ProgramFiles", "USERPROFILE"] {
            let p = PathBuf::from(std::env::var_os(name).unwrap());
            assert!(g.check(&p).is_err(), "{}", p.display());
        }
        // Короткое имя 8.3 ведёт в ту же папку (если короткие имена включены).
        let short = Path::new(r"C:\PROGRA~1");
        if short.exists() {
            assert!(g.check(short).is_err());
        }
    }

    #[test]
    fn junction_does_not_bypass_guard() {
        let dir = crate::scan::test_dir("guard_junction");
        let link = dir.join("link");
        crate::scan::make_junction(&link, Path::new(r"C:\Windows"));
        let g = Guard::from_env();
        // Саму ссылку удалить можно, а системную папку через неё нельзя.
        assert!(g.check(&link).is_ok());
        assert!(g.check(&link.join("System32")).is_err());
        // remove_dir снимает только саму ссылку.
        std::fs::remove_dir(&link).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }
}
