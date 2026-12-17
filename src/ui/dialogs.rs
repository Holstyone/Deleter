//! Модальные окна: подтверждение, запрет, итог.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;

use eframe::egui::{
    self, vec2, Align, Grid, Id, Label, Layout, Modal, RichText, ScrollArea, TextEdit, Ui,
};

use super::{theme, App, Confirm, Dialog};
use crate::delete::Summary;
use crate::i18n::t;
use crate::scan::{strip_verbatim, Plan};

/// Начиная с этого числа файлов нужно ввести слово целиком.
const WORD_LIMIT: u64 = 1000;
const SHOWN_PATHS: usize = 20;

/// Слово, которое нужно ввести для подтверждения.
fn word() -> &'static str {
    t("DELETE")
}

enum Action {
    Stay,
    Close,
    Run,
}

impl App {
    pub(super) fn show_dialog(&mut self, ctx: &egui::Context) {
        // Диалог временно забираем, чтобы внутри можно было менять остальное состояние.
        let mut dialog = std::mem::replace(&mut self.dialog, Dialog::None);
        let mut action = Action::Stay;
        if !matches!(dialog, Dialog::None) {
            let frame = egui::Frame::popup(&ctx.style()).inner_margin(20);
            let modal = Modal::new(Id::new("dialog")).frame(frame).show(ctx, |ui| {
                ui.set_width(640.0);
                ui.spacing_mut().item_spacing.y = 8.0;
                action = match &mut dialog {
                    Dialog::None => Action::Close,
                    Dialog::Confirm(confirm) => confirm_ui(ui, confirm),
                    Dialog::Blocked(reasons) => blocked_ui(ui, reasons),
                    Dialog::Done(summary) => done_ui(ui, summary),
                    Dialog::About => about_ui(ui),
                };
            });
            if modal.should_close() {
                action = Action::Close;
            }
        }
        match (action, dialog) {
            (Action::Stay, dialog) => self.dialog = dialog,
            (Action::Run, Dialog::Confirm(c)) => {
                if let Some(plan) = c.plan {
                    self.start_delete(plan, c.options);
                }
            }
            (_, Dialog::Confirm(c)) => {
                c.cancel.store(true, Relaxed);
                // Большой план освобождаем в фоне, чтобы окно не замерло.
                std::thread::spawn(move || drop(c));
            }
            _ => {}
        }
    }
}

fn confirm_ui(ui: &mut Ui, c: &mut Confirm) -> Action {
    let (title, button) = match (c.options.dry_run, c.options.recycle) {
        (true, _) => (t("Dry run"), t("Run without deleting")),
        (false, true) => (t("Move to the Recycle Bin?"), t("Move to Recycle Bin")),
        (false, false) => (t("Delete permanently?"), t("Delete permanently")),
    };
    ui.heading(title);
    match (c.options.dry_run, c.options.recycle) {
        (true, _) => ui.weak(t("Files stay in place, you will only see the result.")),
        (false, true) => ui.weak(t("You can restore the files from the Recycle Bin.")),
        (false, false) => {
            let color = ui.visuals().error_fg_color;
            ui.colored_label(color, t("Files bypass the Recycle Bin and cannot be restored."))
        }
    };

    let Some(plan) = &c.plan else {
        let s = &c.stats;
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(format!(
                "{}: {} / {} / {}",
                t("Counting files, folders, size"),
                theme::num(s.files.load(Relaxed)),
                theme::num(s.dirs.load(Relaxed)),
                theme::size(s.bytes.load(Relaxed)),
            ));
        });
        return footer(ui, None);
    };

    Grid::new("totals").num_columns(2).spacing(vec2(16.0, 4.0)).show(ui, |ui| {
        row(ui, t("Files"), theme::num(plan.files));
        row(ui, t("Folders"), theme::num(plan.dirs));
        row(ui, t("Total size"), theme::size(plan.bytes));
        if let Some(days) = c.days {
            let kept =
                format!("{} ({} {days} {})", theme::num(plan.skipped), t("newer than"), t("d"));
            row(ui, t("Files kept"), kept);
        }
        if plan.errors > 0 {
            row(ui, t("Could not read"), theme::num(plan.errors));
        }
    });

    let total = plan.files + plan.dirs;
    let paths = first_paths(&c.roots, plan);
    ui.weak(format!("{} ({} / {}):", t("First paths"), paths.len(), theme::num(total)));
    let frame =
        egui::Frame::new().fill(ui.visuals().extreme_bg_color).corner_radius(8).inner_margin(10);
    frame.show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ScrollArea::both().max_height(220.0).auto_shrink([false, true]).show(ui, |ui| {
            for path in &paths {
                let text = RichText::new(path.display().to_string()).small();
                ui.add(Label::new(text).extend());
            }
        });
    });

    let need_word = plan.files > WORD_LIMIT && !c.options.dry_run;
    if need_word {
        let ask = t("More than 1000 files. To continue, type");
        ui.label(format!("{ask} {}:", word()));
        let edit = TextEdit::singleline(&mut c.word).margin(vec2(10.0, 6.0));
        ui.add(edit.desired_width(f32::INFINITY));
    }
    let ready = total > 0 && (!need_word || c.word.trim() == word());
    footer(ui, Some((button, ready, !c.options.dry_run)))
}

/// Кнопки внизу: «Отмена» и главное действие `(текст, доступно, опасно)`.
fn footer(ui: &mut Ui, main: Option<(&str, bool, bool)>) -> Action {
    let mut action = Action::Stay;
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if let Some((text, ready, danger)) = main {
                let button =
                    if danger { theme::danger_button(text) } else { theme::accent_button(text) };
                if ui.add_enabled(ready, button).clicked() {
                    action = Action::Run;
                }
            }
            if ui.button(t("Cancel")).clicked() {
                action = Action::Close;
            }
        });
    });
    action
}

/// Сначала то, что выбрал пользователь, затем содержимое папок.
fn first_paths(roots: &[PathBuf], plan: &Plan) -> Vec<PathBuf> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let dirs = plan.roots.iter().flat_map(|r| r.dirs.iter().map(|d| d.path.as_path()));
    let files = plan.roots.iter().flat_map(|r| r.files.iter().map(|f| f.path.as_path()));
    // Папка, которая останется на месте из-за фильтра, в план не входит, но её выбрали.
    roots
        .iter()
        .map(PathBuf::as_path)
        .chain(files)
        .chain(dirs)
        .map(|p: &Path| strip_verbatim(p))
        .filter(|p| seen.insert(p.clone()))
        .take(SHOWN_PATHS)
        .collect()
}

fn blocked_ui(ui: &mut Ui, reasons: &[String]) -> Action {
    ui.heading(t("Deletion blocked"));
    ui.label(t("The selection contains protected paths. Deselect them and try again."));
    ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
        for reason in reasons.iter().take(SHOWN_PATHS) {
            ui.add(Label::new(RichText::new(reason).color(ui.visuals().error_fg_color)).wrap());
        }
    });
    close_button(ui)
}

fn done_ui(ui: &mut Ui, s: &Summary) -> Action {
    let title = match (s.cancelled, s.options.dry_run) {
        (true, _) => t("Stopped"),
        (false, true) => t("Dry run finished"),
        (false, false) => t("Done"),
    };
    ui.heading(title);
    if s.options.dry_run {
        ui.weak(t("Nothing was deleted. The result would be:"));
    }
    let seconds = s.elapsed.as_secs_f64();
    Grid::new("summary").num_columns(2).spacing(vec2(16.0, 4.0)).show(ui, |ui| {
        row(ui, t("Files deleted"), theme::num(s.files));
        row(ui, t("Folders deleted"), theme::num(s.dirs));
        row(ui, t("Skipped"), theme::num(s.skipped));
        row(ui, t("Errors"), theme::num(s.errors));
        // Из Корзины место освободится только после её очистки.
        let freed = if s.options.recycle { t("Moved to Recycle Bin") } else { t("Space freed") };
        row(ui, freed, theme::size(s.bytes));
        row(ui, t("Time"), format!("{seconds:.2} {}", t("s")));
        if s.files > 0 && seconds > 0.0 && !s.options.dry_run {
            let speed = (s.files as f64 / seconds) as u64;
            row(ui, t("Speed"), theme::rate(speed));
        }
    });
    if s.errors > 0 {
        ui.weak(t("See the error log at the bottom of the window."));
    }
    close_button(ui)
}

fn about_ui(ui: &mut Ui) -> Action {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(56.0, 56.0), egui::Sense::hover());
        theme::paint_logo(ui.painter(), rect);
        ui.vertical(|ui| {
            ui.heading("Deleter");
            ui.weak(t("Fast file and folder deletion for Windows"));
        });
    });
    ui.add_space(4.0);
    Grid::new("about").num_columns(2).spacing(vec2(16.0, 6.0)).show(ui, |ui| {
        row(ui, t("Version"), env!("CARGO_PKG_VERSION").to_owned());
        row(ui, t("Developer"), env!("CARGO_PKG_AUTHORS").to_owned());
        row(ui, t("License"), env!("CARGO_PKG_LICENSE").to_owned());
        ui.weak(t("Source code"));
        let url = env!("CARGO_PKG_REPOSITORY");
        ui.hyperlink_to(url.trim_start_matches("https://"), url);
        ui.end_row();
    });
    ui.add(Label::new(t("Free for everyone to use, share and modify.")).wrap());
    close_button(ui)
}

fn close_button(ui: &mut Ui) -> Action {
    let mut action = Action::Stay;
    ui.add_space(4.0);
    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
        if ui.add(theme::accent_button(t("Close"))).clicked() {
            action = Action::Close;
        }
    });
    action
}

fn row(ui: &mut Ui, label: &str, value: String) {
    ui.weak(label);
    ui.strong(value);
    ui.end_row();
}
