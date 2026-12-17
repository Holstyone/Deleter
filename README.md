![Deleter](docs/banner.png)

[![CI](https://github.com/Holstyone/Deleter/actions/workflows/ci.yml/badge.svg)](https://github.com/Holstyone/Deleter/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/Holstyone/Deleter)](https://github.com/Holstyone/Deleter/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-3b82f6)](LICENSE)

**English** · [Русский](README.ru.md)

Deleter removes large folders quickly on Windows 10 and 11, and shows you exactly what will go before it does. It is a single file with no installer, and it is free for everyone.

**[Download deleter.exe](https://github.com/Holstyone/Deleter/releases/latest/download/deleter.exe)**

Windows may show a SmartScreen warning on first launch, because the program has no paid code signature. Choose "More info", then "Run anyway", or build it yourself.

![Main window with the largest folders first and an image preview](docs/main.png)

## Speed

Deleting 50,000 small files, three runs each, Ryzen 7 3700U:

| | Time |
| --- | --- |
| Deleter | 3.9–4.5 s |
| `rd /s /q` | 13.1–15.0 s |

Results depend on the drive and the antivirus.

## Features

- **Find what takes space.** "Largest" calculates folder sizes in the background and puts the biggest first.
- **Filter.** Search by name or by mask (`*.tmp;*.log`). "Older than N days" keeps newer files, even inside selected folders.
- **Preview.** Dates, attributes, the first 50 lines of text, image thumbnails, folder size.
- **Dry run.** See the result without deleting anything.
- **Recycle Bin mode.** Slower, but files can be restored.
- **20 languages.** English, Русский, Українська, Беларуская, Polski, Deutsch, Français, Español, Italiano, Português, Nederlands, Čeština, Română, Lietuvių, Svenska, Türkçe, Български, 中文, 日本語, 한국어.
- **Dark and light themes.**

| Settings | Light theme |
| --- | --- |
| ![Settings menu](docs/settings.png) | ![Light theme](docs/light.png) |

| Key | Action |
| --- | --- |
| Delete | Delete the checked items, or the current row if nothing is checked |
| Ctrl+A | Select all |
| Ctrl+click | Check a row |
| F5 | Refresh |
| Backspace | Go up |

## Safety

Unless "Use Recycle Bin" is checked, files **bypass the Recycle Bin and cannot be restored**.

![Confirmation with file count, size and paths](docs/confirm.png)

- Before deleting, Deleter shows the number of files, the total size and the first 20 paths. Only files found at that moment are deleted.
- For more than 1000 files you have to type a confirmation word.
- Drive roots, `C:\Windows`, `C:\Program Files`, `C:\Users`, a whole user profile and any folder that contains them are blocked. The check uses the real path, so junctions, short names and `subst` drives do not get around it.
- Symbolic links and junctions are removed as links. Their targets are not touched.
- Errors do not stop the work. They are listed in the window and in `%APPDATA%\Deleter\errors.log`.

## Build

You need stable [Rust](https://rustup.rs) and Visual Studio Build Tools with MSVC and the Windows SDK.

```powershell
cargo build --release
```

The program appears at `target\release\deleter.exe`. Run the tests with `cargo test`.

## Add a language

1. Copy any file in [`lang`](lang) to `lang/xx.json` and translate the values. The keys are the English texts.
2. Add a line to `LANGS` in [`src/i18n.rs`](src/i18n.rs).
3. Run `cargo test`. It reports missing and extra strings.

Corrections to existing translations are welcome too.

## License

[MIT](LICENSE). Anyone may use, share and modify Deleter for free.

Developed by **Vladislav Romanovski**. The bundled Noto Sans font is licensed under the [SIL OFL](assets/OFL.txt).
