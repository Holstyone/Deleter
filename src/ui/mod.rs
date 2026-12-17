//! Интерфейс: состояние окна и связь с фоновыми потоками.
//!
//! Фоновые потоки присылают `Event` через канал, счётчики прогресса читаются из атомиков.
//! Сам интерфейс к диску не обращается.

mod dialogs;
mod panels;
pub mod theme;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, SystemTime};

use crossbeam_channel::{unbounded, Receiver, Sender};
use eframe::egui::{self, Key, Modifiers};

use crate::config::{self, Config};
use crate::delete::{self, Options, Progress, Summary};
use crate::i18n;
use crate::preview::{self, Content, Info};
use crate::safety::Guard;
use crate::scan::{self, Entry, ErrorItem, Plan, Stats};

/// Больше ошибок в окне не храним: остальные есть в errors.log.
const MAX_ERRORS: usize = 5_000;

/// Отдельные потоки для удаления, чтобы подсчёт размеров его не тормозил.
static DELETE_POOL: LazyLock<rayon::ThreadPool> = LazyLock::new(|| {
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    rayon::ThreadPoolBuilder::new()
        .num_threads((cores * 2).clamp(4, 32))
        .build()
        .expect("не удалось создать потоки")
});

type Cancel = Arc<AtomicBool>;

/// Сообщения от фоновых потоков.
enum Event {
    Listing {
        id: u64,
        result: std::io::Result<Vec<Entry>>,
    },
    Subdirs {
        path: PathBuf,
        dirs: Vec<PathBuf>,
    },
    DirSize {
        id: u64,
        index: usize,
        bytes: u64,
    },
    Preview {
        id: u64,
        result: std::io::Result<Info>,
    },
    FolderCounted {
        id: u64,
    },
    Picked(PathBuf),
    /// План готов или удаление запрещено (список причин).
    Plan {
        id: u64,
        result: Result<Plan, Vec<String>>,
    },
    DeleteError(ErrorItem),
    DeleteDone(Summary),
}

/// Отправляет событие и будит окно.
#[derive(Clone)]
struct Tx {
    sender: Sender<Event>,
    ctx: egui::Context,
}

impl Tx {
    fn send(&self, event: Event) {
        // Ошибка означает, что окно уже закрыто.
        let _ = self.sender.send(event);
        self.ctx.request_repaint();
    }
}

struct SizeJob {
    id: u64,
    index: usize,
    path: PathBuf,
    cancel: Cancel,
}

struct PreviewJob {
    id: u64,
    path: PathBuf,
    is_dir: bool,
    cancel: Cancel,
    stats: Arc<Stats>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortKey {
    Name,
    Type,
    Size,
    Modified,
}

/// Правая панель.
struct PreviewState {
    path: PathBuf,
    is_dir: bool,
    info: Option<std::io::Result<Info>>,
    texture: Option<egui::TextureHandle>,
    stats: Arc<Stats>,
    /// Подсчёт папки завершён.
    counted: bool,
    cancel: Cancel,
}

/// Окно подтверждения.
struct Confirm {
    roots: Vec<PathBuf>,
    plan: Option<Plan>,
    stats: Arc<Stats>,
    cancel: Cancel,
    options: Options,
    days: Option<u32>,
    /// Что пользователь ввёл вместо «УДАЛИТЬ».
    word: String,
}

enum Dialog {
    None,
    Confirm(Box<Confirm>),
    Blocked(Vec<String>),
    Done(Summary),
    About,
}

/// Идущее удаление.
struct Job {
    progress: Arc<Progress>,
    cancel: Cancel,
    total: u64,
    options: Options,
    /// Для скорости: время и счётчик прошлого замера, файлов в секунду.
    sample: (Instant, u64),
    speed: f64,
}

pub struct App {
    config: Config,
    tx: Tx,
    rx: Receiver<Event>,
    size_jobs: Sender<SizeJob>,
    preview_jobs: Sender<PreviewJob>,
    /// Номер последнего запроса: ответы со старым номером отбрасываются.
    next_id: u64,

    cwd: PathBuf,
    address: String,
    history: Vec<PathBuf>,

    list_id: u64,
    list_cancel: Cancel,
    loading: bool,
    list_error: Option<String>,
    entries: Vec<Entry>,
    /// Индексы видимых строк после фильтра и сортировки.
    view: Vec<usize>,
    view_dirty: bool,
    sizes_dirty: bool,
    last_sort: Instant,
    sort: SortKey,
    ascending: bool,
    all_sizes: bool,
    query: String,
    age_on: bool,
    age_days: u32,
    focused: Option<usize>,

    drives: Vec<PathBuf>,
    /// `None`, пока папка читается.
    tree: HashMap<PathBuf, Option<Vec<PathBuf>>>,
    expanded: HashSet<PathBuf>,
    /// Прокрутить дерево к открытой папке, когда она в нём появится.
    reveal_cwd: bool,

    preview: Option<PreviewState>,
    preview_id: u64,

    dialog: Dialog,
    plan_id: u64,
    job: Option<Job>,
    dry_run: bool,
    recycle: bool,
    errors: Vec<ErrorItem>,
    show_errors: bool,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, config: Config) -> Self {
        i18n::set(&config.lang);
        theme::setup(&cc.egui_ctx, config.dark);
        let (sender, rx) = unbounded();
        let tx = Tx { sender, ctx: cc.egui_ctx.clone() };
        let start = config
            .last_dir
            .clone()
            .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from(r"C:\"));
        let mut app = App {
            size_jobs: spawn_size_worker(tx.clone()),
            preview_jobs: spawn_preview_worker(tx.clone()),
            config,
            tx,
            rx,
            next_id: 0,
            cwd: PathBuf::new(),
            address: String::new(),
            history: Vec::new(),
            list_id: 0,
            list_cancel: Cancel::default(),
            loading: false,
            list_error: None,
            entries: Vec::new(),
            view: Vec::new(),
            view_dirty: false,
            sizes_dirty: false,
            last_sort: Instant::now(),
            sort: SortKey::Name,
            ascending: true,
            all_sizes: false,
            query: String::new(),
            age_on: false,
            age_days: 30,
            focused: None,
            drives: scan::drives(),
            tree: HashMap::new(),
            expanded: HashSet::new(),
            reveal_cwd: false,
            preview: None,
            preview_id: 0,
            dialog: Dialog::None,
            plan_id: 0,
            job: None,
            dry_run: false,
            recycle: false,
            errors: Vec::new(),
            show_errors: false,
        };
        app.open_dir(start);
        app
    }

    fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    // ---------- Переходы ----------

    /// Переход с записью в историю.
    fn navigate(&mut self, path: PathBuf) {
        if path != self.cwd {
            self.history.push(self.cwd.clone());
        }
        self.open_dir(path);
    }

    fn back(&mut self) {
        if let Some(path) = self.history.pop() {
            self.open_dir(path);
        }
    }

    fn up(&mut self) {
        if let Some(parent) = self.cwd.parent().map(Path::to_path_buf) {
            self.navigate(parent);
        }
    }

    /// Обновляет список и раскрытые папки дерева.
    fn refresh(&mut self) {
        self.drives = scan::drives();
        self.tree.clear();
        for dir in self.expanded.clone() {
            self.load_subdirs(dir);
        }
        self.open_dir(self.cwd.clone());
    }

    fn go_to_address(&mut self) {
        let mut text = self.address.trim().trim_matches('"').to_owned();
        if text.ends_with(':') {
            text.push('\\'); // «C:» без черты означает текущую папку диска, а не корень
        }
        match std::path::absolute(&text) {
            Ok(path) => self.navigate(path),
            Err(_) => self.address = self.cwd.display().to_string(),
        }
    }

    fn open_dir(&mut self, path: PathBuf) {
        self.list_cancel.store(true, Relaxed);
        self.list_cancel = Cancel::default();
        self.list_id = self.new_id();
        self.loading = true;
        self.list_error = None;
        self.entries.clear();
        self.view.clear();
        self.focus(None);
        self.address = path.display().to_string();
        self.cwd = path.clone();
        self.reveal_cwd = true;

        // Раскрываем путь в дереве слева.
        for dir in path.ancestors().skip(1) {
            if self.expanded.insert(dir.to_path_buf()) {
                self.load_subdirs(dir.to_path_buf());
            }
        }

        let (tx, id) = (self.tx.clone(), self.list_id);
        std::thread::spawn(move || {
            tx.send(Event::Listing { id, result: scan::list_dir(&path) });
        });
    }

    fn load_subdirs(&mut self, path: PathBuf) {
        self.tree.insert(path.clone(), None);
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let dirs = scan::list_subdirs(&path);
            tx.send(Event::Subdirs { path, dirs });
        });
    }

    fn pick_folder(&self) {
        let (tx, start) = (self.tx.clone(), self.cwd.clone());
        std::thread::spawn(move || {
            if let Some(path) = rfd::FileDialog::new().set_directory(start).pick_folder() {
                tx.send(Event::Picked(path));
            }
        });
    }

    // ---------- Список ----------

    /// Граница фильтра по возрасту, если он включён.
    fn cutoff(&self) -> Option<SystemTime> {
        self.age_on.then(|| scan::age_cutoff(SystemTime::now(), self.age_days))
    }

    /// Пересобирает видимые строки. Скрытые фильтром строки теряют отметку,
    /// чтобы нельзя было удалить то, чего не видно.
    fn rebuild_view(&mut self) {
        let cutoff = self.cutoff();
        self.view.clear();
        for (i, e) in self.entries.iter_mut().enumerate() {
            // Папки по дате не скрываем: старые файлы могут лежать внутри.
            let visible = scan::name_matches(&e.name_lower, &self.query)
                && (e.is_dir() || cutoff.is_none_or(|c| scan::is_older(e.modified, c)));
            if visible {
                self.view.push(i);
            } else {
                e.selected = false;
            }
        }
        let (entries, sort, ascending) = (&self.entries, self.sort, self.ascending);
        self.view.sort_by(|&a, &b| {
            let (a, b) = (&entries[a], &entries[b]);
            let order = match sort {
                SortKey::Name => a.name_lower.cmp(&b.name_lower),
                SortKey::Type => a.type_name.cmp(&b.type_name),
                SortKey::Size => a.size.cmp(&b.size),
                SortKey::Modified => a.modified.cmp(&b.modified),
            };
            let order = if ascending { order } else { order.reverse() };
            // По размеру папки и файлы идут вперемешку, иначе папки сверху.
            let group = match sort {
                SortKey::Size => std::cmp::Ordering::Equal,
                _ => b.is_dir().cmp(&a.is_dir()),
            };
            group.then(order).then_with(|| a.name_lower.cmp(&b.name_lower))
        });
        self.view_dirty = false;
        self.sizes_dirty = false;
        self.last_sort = Instant::now();
    }

    fn set_sort(&mut self, key: SortKey) {
        if self.sort == key {
            self.ascending = !self.ascending;
        } else {
            self.sort = key;
            // Самые тяжёлые и самые новые обычно нужны первыми.
            self.ascending = matches!(key, SortKey::Name | SortKey::Type);
        }
        self.all_sizes |= key == SortKey::Size;
        self.view_dirty = true;
    }

    /// Ставит в очередь подсчёт папок, размер которых нужен сейчас.
    fn request_sizes(&mut self) {
        for (index, e) in self.entries.iter_mut().enumerate() {
            if e.is_dir() && !e.size_requested && (self.all_sizes || e.selected) {
                e.size_requested = true;
                let _ = self.size_jobs.send(SizeJob {
                    id: self.list_id,
                    index,
                    path: e.path.clone(),
                    cancel: self.list_cancel.clone(),
                });
            }
        }
    }

    fn select_all(&mut self) {
        for &i in &self.view {
            self.entries[i].selected = true;
        }
    }

    fn invert_selection(&mut self) {
        for &i in &self.view {
            self.entries[i].selected ^= true;
        }
    }

    /// Выбирает строку для предпросмотра.
    fn focus(&mut self, index: Option<usize>) {
        if let Some(old) = self.preview.take() {
            old.cancel.store(true, Relaxed);
        }
        self.focused = index;
        let Some(entry) = index.and_then(|i| self.entries.get(i)) else {
            return;
        };
        let state = PreviewState {
            path: entry.path.clone(),
            is_dir: entry.is_dir(),
            info: None,
            texture: None,
            stats: Arc::default(),
            counted: false,
            cancel: Cancel::default(),
        };
        self.preview_id = self.new_id();
        let _ = self.preview_jobs.send(PreviewJob {
            id: self.preview_id,
            path: state.path.clone(),
            is_dir: state.is_dir,
            cancel: state.cancel.clone(),
            stats: state.stats.clone(),
        });
        self.preview = Some(state);
    }

    /// Переводит и то, что уже показано: типы файлов и предпросмотр.
    fn set_language(&mut self, code: &str) {
        self.config.lang = code.to_owned();
        i18n::set(code);
        theme::set_fonts(&self.tx.ctx);
        self.entries.iter_mut().for_each(Entry::translate);
        self.view_dirty = true;
        self.focus(self.focused);
    }

    // ---------- Удаление ----------

    /// Отмеченные пути, а если ничего не отмечено, то строка под курсором.
    fn targets(&self) -> Vec<PathBuf> {
        let checked: Vec<PathBuf> =
            self.entries.iter().filter(|e| e.selected).map(|e| e.path.clone()).collect();
        if !checked.is_empty() {
            return checked;
        }
        let focused = self.focused.filter(|i| self.view.contains(i));
        focused.map(|i| self.entries[i].path.clone()).into_iter().collect()
    }

    /// Открывает подтверждение и в фоне составляет точный план.
    fn ask_delete(&mut self) {
        let roots = self.targets();
        if roots.is_empty() || self.job.is_some() {
            return;
        }
        self.plan_id = self.new_id();
        let confirm = Confirm {
            roots: roots.clone(),
            plan: None,
            stats: Arc::default(),
            cancel: Cancel::default(),
            options: Options { dry_run: self.dry_run, recycle: self.recycle },
            days: self.age_on.then_some(self.age_days),
            word: String::new(),
        };
        let (tx, id, cutoff) = (self.tx.clone(), self.plan_id, self.cutoff());
        let (cancel, stats) = (confirm.cancel.clone(), confirm.stats.clone());
        std::thread::spawn(move || {
            let guard = Guard::from_env();
            let blocked: Vec<String> = roots.iter().filter_map(|r| guard.check(r).err()).collect();
            let result = if blocked.is_empty() {
                Ok(DELETE_POOL.install(|| scan::build_plan(&roots, cutoff, &cancel, &stats)))
            } else {
                Err(blocked)
            };
            if !cancel.load(Relaxed) {
                tx.send(Event::Plan { id, result });
            }
        });
        self.dialog = Dialog::Confirm(Box::new(confirm));
    }

    fn start_delete(&mut self, plan: Plan, options: Options) {
        let progress = Arc::new(Progress::default());
        let cancel = Cancel::default();
        self.errors.clear();
        self.job = Some(Job {
            progress: progress.clone(),
            cancel: cancel.clone(),
            total: (plan.files + plan.dirs + plan.skipped + plan.errors).max(1),
            options,
            sample: (Instant::now(), 0),
            speed: 0.0,
        });
        // Открытый на чтение файл или папка могли бы помешать удалению.
        if !options.dry_run {
            self.focus(None);
            self.list_cancel.store(true, Relaxed);
        }
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let on_error = |e| tx.send(Event::DeleteError(e));
            let summary = DELETE_POOL.install(|| {
                delete::run(
                    plan,
                    &Guard::from_env(),
                    options,
                    &cancel,
                    &progress,
                    &config::log_path(),
                    &on_error,
                )
            });
            tx.send(Event::DeleteDone(summary));
        });
    }

    // ---------- События ----------

    fn handle_events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Event::Listing { id, result } if id == self.list_id => {
                    self.loading = false;
                    match result {
                        Ok(entries) => self.entries = entries,
                        Err(e) => self.list_error = Some(e.to_string()),
                    }
                    self.view_dirty = true;
                }
                Event::Subdirs { path, dirs } => {
                    self.tree.insert(path, Some(dirs));
                }
                Event::DirSize { id, index, bytes } if id == self.list_id => {
                    self.entries[index].size = Some(bytes);
                    self.sizes_dirty |= self.sort == SortKey::Size;
                }
                Event::Preview { id, result } if id == self.preview_id => {
                    if let Some(p) = &mut self.preview {
                        if let Ok(Info { content: Content::Image { size, rgba, .. }, .. }) = &result
                        {
                            let image = egui::ColorImage::from_rgba_unmultiplied(*size, rgba);
                            p.texture =
                                Some(ctx.load_texture("preview", image, Default::default()));
                        }
                        p.info = Some(result);
                    }
                }
                Event::FolderCounted { id } if id == self.preview_id => {
                    if let Some(p) = &mut self.preview {
                        p.counted = true;
                    }
                }
                Event::Picked(path) => self.navigate(path),
                Event::Plan { id, result } if id == self.plan_id => match result {
                    Err(blocked) => self.dialog = Dialog::Blocked(blocked),
                    Ok(plan) => {
                        if let Dialog::Confirm(c) = &mut self.dialog {
                            c.plan = Some(plan);
                        }
                    }
                },
                Event::DeleteError(error) => {
                    if self.errors.len() < MAX_ERRORS {
                        self.errors.push(error);
                    }
                }
                Event::DeleteDone(summary) => {
                    self.job = None;
                    self.show_errors |= summary.errors > 0;
                    // После пробного запуска отметки сохраняются: их можно сразу удалить.
                    if !summary.options.dry_run {
                        self.refresh();
                    }
                    self.dialog = Dialog::Done(summary);
                }
                // Ответ на устаревший запрос.
                _ => {}
            }
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        if !matches!(self.dialog, Dialog::None) {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F5)) {
            self.refresh();
        }
        // Пока набирается текст, остальные клавиши принадлежат полю ввода.
        if ctx.wants_keyboard_input() {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::A)) {
            self.select_all();
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Backspace)) {
            self.up();
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Delete)) {
            self.ask_delete();
        }
    }

    fn handle_drop(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.first().and_then(|f| f.path.clone()));
        if let Some(path) = dropped {
            // Для файла открываем папку, в которой он лежит.
            let dir = if path.is_dir() { Some(path) } else { path.parent().map(Path::to_path_buf) };
            if let Some(dir) = dir {
                self.navigate(dir);
            }
        }
    }

    fn remember_window(&mut self, ctx: &egui::Context) {
        ctx.input(|i| {
            let v = i.viewport();
            if v.minimized == Some(true) {
                return;
            }
            self.config.maximized = v.maximized == Some(true);
            if let (false, Some(rect)) = (self.config.maximized, v.inner_rect) {
                self.config.window = rect.size().into();
            }
        });
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.remember_window(ctx);
        self.handle_events(ctx);
        self.handle_keys(ctx);
        self.handle_drop(ctx);

        // Размеры приходят часто, поэтому из-за них пересортировка не чаще трёх раз в секунду.
        const RESORT: Duration = Duration::from_millis(300);
        if self.view_dirty || (self.sizes_dirty && self.last_sort.elapsed() > RESORT) {
            self.rebuild_view();
        }
        if self.job.is_none() {
            self.request_sizes();
        }
        let counting = self.preview.as_ref().is_some_and(|p| p.is_dir && !p.counted);
        let planning = matches!(&self.dialog, Dialog::Confirm(c) if c.plan.is_none());
        if self.job.is_some() || self.sizes_dirty || counting || planning {
            ctx.request_repaint_after(Duration::from_millis(100));
        }

        self.top_panel(ctx);
        self.bottom_panel(ctx);
        self.tree_panel(ctx);
        self.preview_panel(ctx);
        self.central_panel(ctx);
        self.show_dialog(ctx);
        panels::drop_overlay(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(job) = &self.job {
            job.cancel.store(true, Relaxed);
        }
        self.config.last_dir = Some(self.cwd.clone());
        // При выходе показать ошибку уже негде, а настройки не критичны.
        let _ = config::save(&self.config);
    }
}

/// Поток, который по очереди считает размеры папок из списка.
fn spawn_size_worker(tx: Tx) -> Sender<SizeJob> {
    let (sender, jobs) = unbounded::<SizeJob>();
    std::thread::spawn(move || {
        for job in jobs {
            let stats = Stats::default();
            scan::dir_stats(&job.path, &job.cancel, &stats);
            if !job.cancel.load(Relaxed) {
                let bytes = stats.bytes.load(Relaxed);
                tx.send(Event::DirSize { id: job.id, index: job.index, bytes });
            }
        }
    });
    sender
}

/// Поток предпросмотра. Если накопилось несколько запросов, выполняется только последний.
fn spawn_preview_worker(tx: Tx) -> Sender<PreviewJob> {
    let (sender, jobs) = unbounded::<PreviewJob>();
    std::thread::spawn(move || {
        while let Ok(job) = jobs.recv() {
            let job = jobs.try_iter().last().unwrap_or(job);
            if job.cancel.load(Relaxed) {
                continue;
            }
            tx.send(Event::Preview { id: job.id, result: preview::load(&job.path) });
            if job.is_dir {
                scan::dir_stats(&job.path, &job.cancel, &job.stats);
                tx.send(Event::FolderCounted { id: job.id });
            }
        }
    });
    sender
}
