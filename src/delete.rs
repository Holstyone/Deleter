//! Удаление по готовому плану: параллельно, мимо Корзины или в Корзину.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rayon::prelude::*;
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_DIR_NOT_EMPTY};
use windows_sys::Win32::Storage::FileSystem::{
    DeleteFileW, GetDriveTypeW, GetFileAttributesW, RemoveDirectoryW, SetFileAttributesW,
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY, INVALID_FILE_ATTRIBUTES,
};
use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::UI::Shell::{
    SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
    FOF_WANTNUKEWARNING, FO_DELETE, SHFILEOPSTRUCTW,
};

use crate::i18n::t;
use crate::safety::Guard;
use crate::scan::{strip_verbatim, ErrorItem, FileItem, Plan, RootPlan};

#[derive(Clone, Copy, Default)]
pub struct Options {
    /// Пробный запуск: ничего не трогать, только посчитать.
    pub dry_run: bool,
    /// Отправлять в Корзину вместо удаления насовсем.
    pub recycle: bool,
}

/// Счётчики, которые интерфейс читает во время работы.
#[derive(Default)]
pub struct Progress {
    pub files: AtomicU64,
    pub dirs: AtomicU64,
    pub bytes: AtomicU64,
    pub skipped: AtomicU64,
    pub errors: AtomicU64,
}

impl Progress {
    /// Сколько объектов уже обработано.
    pub fn done(&self) -> u64 {
        [&self.files, &self.dirs, &self.skipped, &self.errors].iter().map(|c| c.load(Relaxed)).sum()
    }
}

pub struct Summary {
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
    pub skipped: u64,
    pub errors: u64,
    pub elapsed: Duration,
    pub cancelled: bool,
    pub options: Options,
}

/// Общее состояние одного запуска.
struct Run<'a> {
    options: Options,
    cancel: &'a AtomicBool,
    progress: &'a Progress,
    log: Mutex<Option<File>>,
    on_error: &'a (dyn Fn(ErrorItem) + Sync),
    /// Папки, внутри которых что-то не удалилось: их пропускаем без лишних ошибок.
    not_empty: Mutex<HashSet<PathBuf>>,
}

/// Выполняет план. Ошибки не останавливают работу: они уходят в `on_error` и в файл `log`.
pub fn run(
    plan: Plan,
    guard: &Guard,
    options: Options,
    cancel: &AtomicBool,
    progress: &Progress,
    log: &Path,
    on_error: &(dyn Fn(ErrorItem) + Sync),
) -> Summary {
    let started = Instant::now();
    let log = if options.dry_run {
        None
    } else {
        File::options().create(true).append(true).open(log).ok()
    };
    let run = Run {
        options,
        cancel,
        progress,
        log: Mutex::new(log),
        on_error,
        not_empty: Mutex::default(),
    };

    for error in plan.roots.iter().flat_map(|r| &r.errors) {
        run.report(error.clone());
    }
    progress.skipped.fetch_add(plan.skipped, Relaxed);

    // Последняя проверка прямо перед удалением: она не зависит от интерфейса.
    let blocked: Vec<String> =
        plan.roots.iter().filter_map(|r| guard.check(&r.path).err()).collect();
    if blocked.is_empty() {
        if options.recycle && !options.dry_run {
            run.recycle_all(&plan.roots);
        } else {
            run.delete_files(plan.roots.iter().flat_map(|r| &r.files).collect());
            run.delete_dirs(&plan.roots);
        }
    } else {
        for message in blocked {
            run.report(ErrorItem { path: PathBuf::new(), message });
        }
    }

    Summary {
        files: progress.files.load(Relaxed),
        dirs: progress.dirs.load(Relaxed),
        bytes: progress.bytes.load(Relaxed),
        skipped: progress.skipped.load(Relaxed),
        errors: progress.errors.load(Relaxed),
        elapsed: started.elapsed(),
        cancelled: cancel.load(Relaxed),
        options,
    }
}

impl Run<'_> {
    fn report(&self, error: ErrorItem) {
        self.progress.errors.fetch_add(1, Relaxed);
        if let Some(log) = self.log.lock().unwrap().as_mut() {
            let time = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
            // Если журнал недоступен, ошибка всё равно видна в окне.
            let _ = writeln!(log, "{time}\t{}\t{}", error.path.display(), error.message);
        }
        (self.on_error)(error);
    }

    /// Ошибка на конкретном пути: родительскую папку удалить уже не получится.
    fn failed(&self, path: &Path, message: String) {
        self.mark_parent(path);
        self.report(ErrorItem { path: strip_verbatim(path), message });
    }

    fn mark_parent(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            self.not_empty.lock().unwrap().insert(parent.to_path_buf());
        }
    }

    fn file_done(&self, file: &FileItem) {
        self.progress.files.fetch_add(1, Relaxed);
        self.progress.bytes.fetch_add(file.size, Relaxed);
    }

    fn delete_files(&self, files: Vec<&FileItem>) {
        files.par_iter().with_min_len(8).for_each(|file| {
            if self.cancel.load(Relaxed) {
                return;
            }
            let result = if self.options.dry_run {
                Ok(())
            } else if file.is_dir_link {
                remove(&file.path, RemoveDirectoryW)
            } else {
                remove(&file.path, DeleteFileW)
            };
            match result {
                Ok(()) => self.file_done(file),
                Err(e) => self.failed(&file.path, e.to_string()),
            }
        });
    }

    /// Удаляет опустевшие папки снизу вверх: каждый уровень вложенности параллельно.
    fn delete_dirs(&self, roots: &[RootPlan]) {
        let mut levels: BTreeMap<u32, Vec<&Path>> = BTreeMap::new();
        for dir in roots.iter().flat_map(|r| &r.dirs) {
            levels.entry(dir.depth).or_default().push(&dir.path);
        }
        for dirs in levels.values().rev() {
            dirs.par_iter().for_each(|dir| {
                if self.cancel.load(Relaxed) {
                    return;
                }
                let blocked = self.not_empty.lock().unwrap().contains(*dir);
                if blocked {
                    self.progress.skipped.fetch_add(1, Relaxed);
                    self.mark_parent(dir);
                    return;
                }
                let result = if self.options.dry_run { Ok(()) } else { remove_empty_dir(dir) };
                match result {
                    Ok(()) => {
                        self.progress.dirs.fetch_add(1, Relaxed);
                    }
                    Err(e) => self.failed(dir, e.to_string()),
                }
            });
        }
    }

    fn recycle_all(&self, roots: &[RootPlan]) {
        // SAFETY: пара CoInitializeEx/CoUninitialize на одном потоке, её просит оболочка.
        let com = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
        for root in roots {
            if self.cancel.load(Relaxed) {
                break;
            }
            if root.skipped == 0 && root.errors.is_empty() {
                // Путь уходит в Корзину целиком, его можно восстановить одним действием.
                match recycle(&root.path) {
                    Ok(()) => {
                        root.files.iter().for_each(|f| self.file_done(f));
                        self.progress.dirs.fetch_add(root.dirs.len() as u64, Relaxed);
                    }
                    Err(message) => self.failed(&root.path, message),
                }
            } else {
                // Часть содержимого остаётся на месте, поэтому отправляем файлы по одному.
                for file in &root.files {
                    if self.cancel.load(Relaxed) {
                        break;
                    }
                    match recycle(&file.path) {
                        Ok(()) => self.file_done(file),
                        Err(message) => self.failed(&file.path, message),
                    }
                }
                self.delete_dirs(std::slice::from_ref(root));
            }
        }
        if com >= 0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// Вызывает DeleteFileW или RemoveDirectoryW. Если мешает «только чтение», снимает его.
fn remove(path: &Path, api: unsafe extern "system" fn(*const u16) -> i32) -> io::Result<()> {
    let path = wide(path);
    // SAFETY: здесь и ниже указатель ведёт на строку с нулём в конце, живую до конца функции.
    let call = || match unsafe { api(path.as_ptr()) } {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    };
    let first = match call() {
        Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => e,
        other => return other,
    };
    let attrs = unsafe { GetFileAttributesW(path.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES || attrs & FILE_ATTRIBUTE_READONLY == 0 {
        return Err(first);
    }
    let writable = match attrs & !FILE_ATTRIBUTE_READONLY {
        0 => FILE_ATTRIBUTE_NORMAL,
        a => a,
    };
    unsafe { SetFileAttributesW(path.as_ptr(), writable) };
    call().inspect_err(|_| {
        // Удалить не вышло: возвращаем атрибуты как были.
        unsafe { SetFileAttributesW(path.as_ptr(), attrs) };
    })
}

/// Антивирус или индексатор может ненадолго удержать удалённый файл,
/// и папка кажется непустой. Поэтому несколько коротких повторов.
fn remove_empty_dir(dir: &Path) -> io::Result<()> {
    for pause_ms in [5, 20, 80] {
        match remove(dir, RemoveDirectoryW) {
            Err(e) if e.raw_os_error() == Some(ERROR_DIR_NOT_EMPTY as i32) => {
                std::thread::sleep(Duration::from_millis(pause_ms));
            }
            other => return other,
        }
    }
    remove(dir, RemoveDirectoryW)
}

/// Отправляет файл или папку в Корзину.
fn recycle(path: &Path) -> Result<(), String> {
    const DRIVE_FIXED: u32 = 3;
    let plain = strip_verbatim(path);
    let text = plain.as_os_str();
    // Оболочка Windows не понимает \\?\ и молча «исправляет» имена с точкой или пробелом
    // на конце, то есть могла бы удалить другой файл.
    if text.encode_wide().count() >= 260 {
        return Err(t("path is too long for the Recycle Bin").into());
    }
    if plain.iter().skip(2).any(|c| c.to_string_lossy().ends_with(['.', ' '])) {
        return Err(t("the Recycle Bin does not support names ending with a dot or a space").into());
    }
    // На сетевых и съёмных дисках Корзины нет, и Windows удалила бы файл насовсем.
    let root = plain.ancestors().last().map(wide).unwrap_or_default();
    if unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_FIXED {
        return Err(t("this drive has no Recycle Bin").into());
    }
    let from: Vec<u16> = text.encode_wide().chain([0, 0]).collect();
    // SAFETY: структура из чисел и указателей, нули для неё допустимы.
    let mut op: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    op.wFunc = FO_DELETE;
    op.pFrom = from.as_ptr();
    // FOF_WANTNUKEWARNING: если файл не помещается в Корзину, Windows спросит сама.
    op.fFlags =
        (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOF_WANTNUKEWARNING)
            as u16;
    let code = unsafe { SHFileOperationW(&mut op) };
    if op.fAnyOperationsAborted != 0 {
        return Err(t("moving to the Recycle Bin was cancelled").into());
    }
    if code != 0 || fs::symlink_metadata(path).is_ok() {
        return Err(format!("{} ({code})", t("could not move to the Recycle Bin, code")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{age_cutoff, build_plan, make_junction, test_dir, to_verbatim, Stats};
    use std::time::SystemTime;

    fn plan(root: &Path, cutoff: Option<SystemTime>) -> Plan {
        build_plan(&[root.to_path_buf()], cutoff, &AtomicBool::new(false), &Stats::default())
    }

    fn execute(plan: Plan, options: Options) -> (Summary, Vec<ErrorItem>) {
        let errors = Mutex::new(Vec::new());
        let log = std::env::temp_dir().join("deleter_test.log");
        let summary = run(
            plan,
            &Guard::from_env(),
            options,
            &AtomicBool::new(false),
            &Progress::default(),
            &log,
            &|e| errors.lock().unwrap().push(e),
        );
        (summary, errors.into_inner().unwrap())
    }

    fn make_old(path: &Path) {
        let file = File::options().write(true).open(path).unwrap();
        file.set_modified(age_cutoff(SystemTime::now(), 100)).unwrap();
    }

    #[test]
    fn deletes_tree_with_readonly_files() {
        let base = test_dir("tree");
        let root = base.join("root");
        fs::create_dir_all(root.join("a/b/c")).unwrap();
        fs::create_dir_all(root.join("empty")).unwrap();
        for i in 0..200 {
            fs::write(root.join(format!("a/b/{i}.txt")), b"12345").unwrap();
        }
        let ro = root.join("a/readonly.txt");
        fs::write(&ro, b"x").unwrap();
        let mut perm = fs::metadata(&ro).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(&ro, perm).unwrap();

        let (s, errors) = execute(plan(&root, None), Options::default());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!((s.files, s.dirs, s.bytes), (201, 5, 1001));
        assert!(!root.exists());
        fs::remove_dir(&base).unwrap();
    }

    #[test]
    fn deletes_long_paths_and_odd_names() {
        let base = test_dir("long");
        let root = to_verbatim(&base).join("root");
        let mut deep = root.clone();
        for _ in 0..12 {
            deep.push("д".repeat(60));
        }
        fs::create_dir_all(&deep).unwrap();
        assert!(deep.as_os_str().encode_wide().count() > 600);
        fs::write(deep.join("file.txt"), b"x").unwrap();
        // Имя с точкой на конце возможно только через \\?\.
        fs::write(root.join("dot."), b"x").unwrap();

        let (s, errors) = execute(plan(&base.join("root"), None), Options::default());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!((s.files, s.dirs), (2, 13));
        assert!(!root.exists());
        fs::remove_dir(&base).unwrap();
    }

    #[test]
    fn junction_is_removed_but_target_survives() {
        let base = test_dir("junction");
        let (target, root, outer) = (base.join("target"), base.join("root"), base.join("outer"));
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(&root).unwrap();
        fs::write(target.join("keep.txt"), b"important").unwrap();
        make_junction(&root.join("inner"), &target);
        make_junction(&outer, &target);

        // Ссылка внутри папки и ссылка, выбранная напрямую.
        for (path, expected) in [(&root, (1, 1)), (&outer, (1, 0))] {
            let (s, errors) = execute(plan(path, None), Options::default());
            assert!(errors.is_empty(), "{errors:?}");
            assert_eq!((s.files, s.dirs), expected);
            assert!(fs::symlink_metadata(path).is_err());
        }
        assert!(target.join("keep.txt").exists());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn age_filter_keeps_new_files_inside_folders() {
        let root = test_dir("age");
        fs::create_dir_all(root.join("sub")).unwrap();
        for name in ["old.txt", "new.txt", "sub/old.txt"] {
            fs::write(root.join(name), b"x").unwrap();
        }
        make_old(&root.join("old.txt"));
        make_old(&root.join("sub/old.txt"));

        let cutoff = Some(age_cutoff(SystemTime::now(), 30));
        let (s, errors) = execute(plan(&root, cutoff), Options::default());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!((s.files, s.skipped), (2, 1));
        assert!(root.join("new.txt").exists());
        assert!(!root.join("sub/old.txt").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn locked_file_does_not_stop_the_rest() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = test_dir("locked");
        let locked = root.join("sub/locked.txt");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(&locked, b"x").unwrap();
        fs::write(root.join("free.txt"), b"x").unwrap();
        let hold = File::options().read(true).share_mode(0).open(&locked).unwrap();

        let (s, errors) = execute(plan(&root, None), Options::default());
        // Одна ошибка на файл; две папки над ним пропущены без отдельных ошибок.
        assert_eq!((s.files, s.errors, s.skipped), (1, 1, 2), "{errors:?}");
        assert!(!root.join("free.txt").exists());
        drop(hold);
        assert!(locked.exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn file_added_after_confirmation_survives() {
        let root = test_dir("late");
        fs::write(root.join("a.txt"), b"x").unwrap();
        let p = plan(&root, None);
        fs::write(root.join("late.txt"), b"x").unwrap();
        let (s, _) = execute(p, Options::default());
        assert_eq!((s.files, s.errors), (1, 1));
        assert!(root.join("late.txt").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn dry_run_touches_nothing() {
        let root = test_dir("dry");
        fs::write(root.join("a.txt"), b"123").unwrap();
        for recycle in [false, true] {
            let (s, _) = execute(plan(&root, None), Options { dry_run: true, recycle });
            assert_eq!((s.files, s.dirs, s.bytes), (1, 1, 3));
            assert!(root.join("a.txt").exists());
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn cancelled_run_deletes_nothing_more() {
        let root = test_dir("cancel");
        fs::write(root.join("a.txt"), b"x").unwrap();
        let s = run(
            plan(&root, None),
            &Guard::from_env(),
            Options::default(),
            &AtomicBool::new(true),
            &Progress::default(),
            &std::env::temp_dir().join("deleter_test.log"),
            &|_| {},
        );
        assert!(s.cancelled && s.files == 0 && root.join("a.txt").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn protected_root_is_refused_even_with_ready_plan() {
        // В плане нет ни одного файла, и запуск пробный: проверяется только отказ.
        let root = RootPlan {
            path: PathBuf::from(r"C:\Windows"),
            files: vec![],
            dirs: vec![],
            skipped: 0,
            errors: vec![],
        };
        let p = Plan { roots: vec![root], files: 0, dirs: 0, bytes: 0, skipped: 0, errors: 0 };
        let (s, errors) = execute(p, Options { dry_run: true, recycle: false });
        assert_eq!(s.errors, 1);
        assert!(errors[0].message.contains("system folder"));
    }

    /// Кладёт одну маленькую папку в настоящую Корзину, поэтому запускается вручную:
    /// `cargo test -- --ignored recycle`.
    #[test]
    #[ignore]
    fn recycle_moves_folder_to_bin() {
        let root = test_dir("recycle");
        fs::write(root.join("a.txt"), b"x").unwrap();
        let (s, errors) = execute(plan(&root, None), Options { dry_run: false, recycle: true });
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!((s.files, s.dirs), (1, 1));
        assert!(!root.exists());
    }

    /// Замер скорости на 50 000 файлов:
    /// `cargo test --release -- --ignored speed --nocapture`.
    #[test]
    #[ignore]
    fn speed() {
        let root = test_dir("speed");
        (0..500).into_par_iter().for_each(|d| {
            let dir = root.join(format!("d{d}"));
            fs::create_dir_all(&dir).unwrap();
            for f in 0..100 {
                fs::write(dir.join(format!("{f}.txt")), b"hello").unwrap();
            }
        });
        let t = Instant::now();
        let p = plan(&root, None);
        let scan = t.elapsed();
        let (s, errors) = execute(p, Options::default());
        assert!(errors.is_empty(), "{errors:?}");
        println!(
            "файлов {}, обход {scan:?}, удаление {:?}, {:.0} файлов/с",
            s.files,
            s.elapsed,
            s.files as f64 / s.elapsed.as_secs_f64()
        );
    }
}
