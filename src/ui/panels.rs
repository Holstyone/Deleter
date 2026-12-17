//! Панели главного окна.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

use eframe::egui::{
    self, vec2, Align, Align2, Button, CentralPanel, Checkbox, CursorIcon, Key, Label, Layout,
    ProgressBar, Rect, RichText, ScrollArea, Sense, SidePanel, TextEdit, TextStyle, TopBottomPanel,
    Ui,
};
use egui_extras::{Column, TableBuilder};

use super::{theme, App, Dialog, Job, SortKey};
use crate::config;
use crate::i18n::{self, t};
use crate::preview::Content;
use crate::scan::Kind;

const ROW: f32 = 28.0;

impl App {
    pub(super) fn top_panel(&mut self, ctx: &egui::Context) {
        TopBottomPanel::top("top").frame(theme::panel_frame(ctx)).show(ctx, |ui| {
            ui.horizontal(|ui| {
                let back = ui
                    .add_enabled(!self.history.is_empty(), Button::new(format!("⬅ {}", t("Back"))));
                if back.clicked() {
                    self.back();
                }
                let up = ui.add_enabled(
                    self.cwd.parent().is_some(),
                    Button::new(format!("⬆ {}", t("Up"))),
                );
                if up.on_hover_text("Backspace").clicked() {
                    self.up();
                }
                if ui.button(format!("⟲ {}", t("Refresh"))).on_hover_text("F5").clicked() {
                    self.refresh();
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    self.settings_menu(ui);
                    if ui.button(t("Choose folder…")).clicked() {
                        self.pick_folder();
                    }
                    let edit = TextEdit::singleline(&mut self.address)
                        .hint_text(t("Folder path"))
                        .margin(vec2(10.0, 6.0))
                        .desired_width(f32::INFINITY);
                    let address = ui.add(edit);
                    if address.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        self.go_to_address();
                    }
                });
            });
        });
    }

    fn settings_menu(&mut self, ui: &mut Ui) {
        let menu = ui.menu_button("⚙", |ui| {
            ui.weak(t("Language"));
            egui::Grid::new("languages").num_columns(2).spacing(vec2(16.0, 2.0)).show(ui, |ui| {
                let current = i18n::current().code;
                for (i, lang) in i18n::LANGS.iter().enumerate() {
                    // Иероглифов в основном шрифте нет, они появляются вместе с языком.
                    let native = lang.font.is_none() || lang.code == current;
                    let name = if native { lang.name } else { lang.english };
                    if ui.radio(lang.code == current, name).clicked() {
                        self.set_language(lang.code);
                    }
                    if i % 2 == 1 {
                        ui.end_row();
                    }
                }
            });
            ui.separator();
            ui.weak(t("Theme"));
            ui.horizontal(|ui| {
                for (dark, name) in [(true, t("Dark")), (false, t("Light"))] {
                    if ui.radio_value(&mut self.config.dark, dark, name).changed() {
                        theme::set_dark(ui.ctx(), dark);
                    }
                }
            });
            ui.separator();
            if ui.button(t("About Deleter")).clicked() {
                self.dialog = Dialog::About;
            }
        });
        menu.response.on_hover_text(t("Settings"));
    }

    // ---------- Дерево папок ----------

    pub(super) fn tree_panel(&mut self, ctx: &egui::Context) {
        /// Строка развёрнутого дерева.
        struct Row<'a> {
            path: &'a Path,
            depth: usize,
            open: bool,
            loading: bool,
            leaf: bool,
        }
        fn collect<'a>(app: &'a App, path: &'a Path, depth: usize, out: &mut Vec<Row<'a>>) {
            let open = app.expanded.contains(path);
            let children = app.tree.get(path);
            out.push(Row {
                path,
                depth,
                open,
                loading: open && matches!(children, Some(None)),
                leaf: matches!(children, Some(Some(c)) if c.is_empty()),
            });
            if let (true, Some(Some(children))) = (open, children) {
                for child in children {
                    collect(app, child, depth + 1, out);
                }
            }
        }

        let mut go: Option<PathBuf> = None;
        let mut toggle: Option<PathBuf> = None;
        let mut revealed = false;
        SidePanel::left("tree")
            .frame(theme::panel_frame(ctx))
            .default_width(230.0)
            .width_range(160.0..=420.0)
            .show(ctx, |ui| {
                let mut rows = Vec::new();
                for drive in &self.drives {
                    collect(self, drive, 0, &mut rows);
                }
                ui.spacing_mut().item_spacing.y = 0.0;
                let mut area = ScrollArea::both().auto_shrink(false);
                let current = rows.iter().position(|r| r.path == self.cwd);
                if let (true, Some(i)) = (self.reveal_cwd, current) {
                    let middle = ui.available_height() / 2.0;
                    area = area
                        .vertical_scroll_offset((i as f32 * 26.0 - middle).max(0.0))
                        .horizontal_scroll_offset((rows[i].depth as f32 - 3.0).max(0.0) * 14.0);
                    revealed = true;
                }
                area.show_rows(ui, 26.0, rows.len(), |ui, range| {
                    for row in &rows[range] {
                        let name = row
                            .path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| {
                                let letter = row.path.display().to_string();
                                format!("{} {}", t("Drive"), letter.trim_end_matches('\\'))
                            });
                        let text = if row.loading { format!("{name} …") } else { name.clone() };
                        let font = TextStyle::Body.resolve(ui.style());
                        let text_color = ui.visuals().text_color();
                        let text = ui.painter().layout_no_wrap(text, font, text_color);
                        // Глубокие строки шире панели: для них есть горизонтальная прокрутка.
                        let indent = 10.0 + row.depth as f32 * 14.0;
                        let width = (indent + 42.0 + text.size().x).max(ui.available_width());
                        let (rect, response) =
                            ui.allocate_exact_size(vec2(width, 26.0), Sense::click());
                        response.widget_info(|| {
                            egui::WidgetInfo::selected(
                                egui::WidgetType::SelectableLabel,
                                true,
                                row.path == self.cwd,
                                &name,
                            )
                        });
                        let visuals = ui.visuals();
                        if row.path == self.cwd {
                            ui.painter().rect_filled(rect, 6.0, visuals.selection.bg_fill);
                        } else if response.hovered() {
                            let fill = visuals.widgets.inactive.bg_fill;
                            ui.painter().rect_filled(rect, 6.0, fill);
                        }
                        let x = rect.left() + indent;
                        let y = rect.center().y;
                        if !row.leaf {
                            let color = text_color.gamma_multiply(0.6);
                            theme::paint_arrow(ui.painter(), egui::pos2(x, y), row.open, color);
                        }
                        let icon =
                            Rect::from_center_size(egui::pos2(x + 18.0, y), vec2(16.0, 16.0));
                        theme::paint_icon(ui.painter(), icon, Kind::Folder);
                        let at = egui::pos2(x + 32.0, y - text.size().y / 2.0);
                        ui.painter().galley(at, text, text_color);
                        let response = response.on_hover_cursor(CursorIcon::PointingHand);
                        if response.clicked() {
                            let on_arrow =
                                response.interact_pointer_pos().is_some_and(|p| p.x < x + 9.0);
                            let target = row.path.to_path_buf();
                            if on_arrow || response.double_clicked() {
                                toggle = Some(target);
                            } else {
                                go = Some(target);
                            }
                        }
                    }
                });
            });
        self.reveal_cwd &= !revealed;
        if let Some(path) = toggle {
            if !self.expanded.remove(&path) {
                self.expanded.insert(path.clone());
                self.load_subdirs(path);
            }
        }
        if let Some(path) = go {
            self.navigate(path);
            self.reveal_cwd = false; // строка и так перед глазами
        }
    }

    // ---------- Предпросмотр ----------

    pub(super) fn preview_panel(&mut self, ctx: &egui::Context) {
        SidePanel::right("preview")
            .frame(theme::panel_frame(ctx))
            .default_width(280.0)
            .width_range(220.0..=560.0)
            .show(ctx, |ui| {
                let Some(p) = &self.preview else {
                    ui.centered_and_justified(|ui| ui.weak(t("Select a file or folder")));
                    return;
                };
                let name = p.path.file_name().unwrap_or(p.path.as_os_str()).to_string_lossy();
                ui.add(Label::new(RichText::new(name).heading()).truncate());
                if ui.button(t("Show in Explorer")).clicked() {
                    show_in_explorer(&p.path);
                }
                ui.separator();

                let field = |ui: &mut Ui, label: &str, value: String| {
                    ui.weak(label);
                    ui.add(Label::new(value).wrap().selectable(true));
                    ui.end_row();
                };
                let grid = egui::Grid::new("info").num_columns(2).spacing(vec2(12.0, 4.0));
                grid.show(ui, |ui| {
                    if p.is_dir {
                        let mark = if p.counted { "" } else { " …" };
                        let s = &p.stats;
                        field(ui, t("Files"), theme::num(s.files.load(Relaxed)) + mark);
                        field(ui, t("Folders"), theme::num(s.dirs.load(Relaxed)) + mark);
                        field(ui, t("Size"), theme::size(s.bytes.load(Relaxed)) + mark);
                        let errors = s.errors.load(Relaxed);
                        if errors > 0 {
                            field(ui, t("No access"), theme::num(errors));
                        }
                    }
                    if let Some(Ok(info)) = &p.info {
                        if !p.is_dir {
                            field(ui, t("Size"), theme::size(info.size));
                        }
                        field(ui, t("Created"), theme::date(info.created));
                        field(ui, t("Modified"), theme::date(info.modified));
                        field(ui, t("Attributes"), info.attributes.clone());
                        if let Content::Image { original: [w, h], .. } = info.content {
                            field(ui, t("Pixels"), format!("{w} × {h}"));
                        }
                    }
                });
                match &p.info {
                    None => {
                        ui.spinner();
                    }
                    Some(Err(e)) => {
                        ui.colored_label(ui.visuals().error_fg_color, e.to_string());
                    }
                    Some(Ok(info)) => match &info.content {
                        Content::None => {}
                        Content::Note(text) => {
                            ui.add_space(8.0);
                            ui.weak(*text);
                        }
                        Content::Image { .. } => {
                            ui.add_space(8.0);
                            if let Some(texture) = &p.texture {
                                let image = egui::Image::new(texture)
                                    .corner_radius(8)
                                    .max_size(ui.available_size())
                                    .fit_to_original_size(1.0);
                                ui.add(image.shrink_to_fit());
                            }
                        }
                        Content::Text(text) => {
                            ui.add_space(8.0);
                            let frame = egui::Frame::new()
                                .fill(ui.visuals().extreme_bg_color)
                                .corner_radius(8)
                                .inner_margin(10);
                            frame.show(ui, |ui| {
                                ScrollArea::both().auto_shrink(false).show(ui, |ui| {
                                    let text = RichText::new(text).monospace();
                                    ui.add(Label::new(text).extend().selectable(true));
                                });
                            });
                        }
                    },
                }
            });
    }

    // ---------- Список файлов ----------

    pub(super) fn central_panel(&mut self, ctx: &egui::Context) {
        CentralPanel::default().frame(theme::panel_frame(ctx)).show(ctx, |ui| {
            self.filter_bar(ui);
            ui.add_space(4.0);
            if let Some(error) = &self.list_error {
                ui.centered_and_justified(|ui| {
                    let text = format!("{}\n{error}", t("Could not open the folder."));
                    ui.colored_label(ui.visuals().error_fg_color, text);
                });
            } else if self.loading {
                ui.centered_and_justified(|ui| ui.spinner());
            } else if self.view.is_empty() {
                let text = if self.entries.is_empty() {
                    t("The folder is empty")
                } else {
                    t("Nothing found")
                };
                ui.centered_and_justified(|ui| ui.weak(text));
            } else {
                self.table(ui);
            }
        });
    }

    fn filter_bar(&mut self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            let search = TextEdit::singleline(&mut self.query)
                .hint_text(t("Search or mask: *.tmp"))
                .margin(vec2(10.0, 5.0))
                .desired_width(190.0);
            self.view_dirty |= ui.add(search).changed();

            self.view_dirty |= ui
                .checkbox(&mut self.age_on, t("Older than"))
                .on_hover_text(t(
                    "Newer files stay in place, including those inside selected folders",
                ))
                .changed();
            let days = egui::DragValue::new(&mut self.age_days)
                .range(1..=36_500)
                .suffix(format!(" {}", t("d")));
            self.view_dirty |= ui.add_enabled(self.age_on, days).changed();

            if ui.button(t("Select all")).on_hover_text("Ctrl+A").clicked() {
                self.select_all();
            }
            if ui.button(t("Invert")).clicked() {
                self.invert_selection();
            }
            let heavy =
                ui.selectable_label(self.sort == SortKey::Size && !self.ascending, t("Largest"));
            if heavy.on_hover_text(t("Calculate folder sizes and put the largest first")).clicked()
            {
                self.sort = SortKey::Size;
                self.ascending = false;
                self.all_sizes = true;
                self.view_dirty = true;
            }
        });
    }

    fn table(&mut self, ui: &mut Ui) {
        let mut sort = None;
        let mut focus = None;
        let mut open = None;
        let (key, ascending) = (self.sort, self.ascending);
        let (entries, view, focused) = (&mut self.entries, &self.view, self.focused);

        TableBuilder::new(ui)
            .striped(true)
            .sense(Sense::click())
            .auto_shrink(false)
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::exact(28.0))
            .column(Column::remainder().at_least(140.0).clip(true))
            .column(Column::initial(130.0).at_least(70.0).clip(true).resizable(true))
            .column(Column::initial(90.0).at_least(70.0).clip(true).resizable(true))
            .column(Column::initial(130.0).at_least(80.0).clip(true))
            .header(ROW, |mut header| {
                header.col(|_| {});
                for (title, column) in [
                    (t("Name"), SortKey::Name),
                    (t("Type"), SortKey::Type),
                    (t("Size"), SortKey::Size),
                    (t("Modified"), SortKey::Modified),
                ] {
                    header.col(|ui| {
                        let mark = match (key == column, ascending) {
                            (false, _) => "",
                            (true, true) => " ⏶",
                            (true, false) => " ⏷",
                        };
                        let text = RichText::new(format!("{title}{mark}")).strong();
                        if ui.add(Button::new(text).frame(false)).clicked() {
                            sort = Some(column);
                        }
                    });
                }
            })
            .body(|body| {
                body.rows(ROW, view.len(), |mut row| {
                    let index = view[row.index()];
                    let e = &mut entries[index];
                    row.set_selected(e.selected || focused == Some(index));
                    row.col(|ui| {
                        ui.add_space(4.0);
                        ui.add(Checkbox::without_text(&mut e.selected));
                    });
                    row.col(|ui| {
                        let (rect, _) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
                        theme::paint_icon(ui.painter(), rect, e.kind);
                        ui.add(Label::new(&e.name).truncate());
                    });
                    row.col(|ui| {
                        ui.add(Label::new(RichText::new(&e.type_name).weak()).truncate());
                    });
                    row.col(|ui| {
                        match e.size {
                            Some(bytes) => ui.label(theme::size(bytes)),
                            None if e.size_requested => ui.weak("…"),
                            None => ui.weak("—"),
                        };
                    });
                    row.col(|ui| {
                        ui.label(theme::date(e.modified));
                    });
                    let response = row.response();
                    if response.double_clicked() && matches!(e.kind, Kind::Folder | Kind::Link) {
                        open = Some(e.path.clone());
                    } else if response.clicked() {
                        if response.ctx.input(|i| i.modifiers.command) {
                            e.selected = !e.selected;
                        }
                        focus = Some(index);
                    }
                });
            });

        if let Some(key) = sort {
            self.set_sort(key);
        }
        if focus.is_some() && focus != self.focused {
            self.focus(focus);
        }
        if let Some(path) = open {
            self.navigate(path);
        }
    }

    // ---------- Нижняя панель ----------

    pub(super) fn bottom_panel(&mut self, ctx: &egui::Context) {
        TopBottomPanel::bottom("bottom").frame(theme::panel_frame(ctx)).show(ctx, |ui| {
            if self.show_errors {
                self.error_log(ui);
                ui.separator();
            }
            if let Some(job) = &mut self.job {
                job_progress(ui, job);
                ui.add_space(4.0);
            }
            ui.horizontal(|ui| {
                ui.label(self.selection_summary());
                let title = format!("{}: {}", t("Errors"), theme::num(self.errors.len() as u64));
                ui.toggle_value(&mut self.show_errors, title);

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some(job) = &self.job {
                        let stopping = job.cancel.load(Relaxed);
                        let text = if stopping { t("Stopping…") } else { t("Cancel") };
                        if ui.add_enabled(!stopping, Button::new(text)).clicked() {
                            job.cancel.store(true, Relaxed);
                        }
                        return;
                    }
                    let any = self.focused.is_some() || self.entries.iter().any(|e| e.selected);
                    let button = theme::danger_button(t("Delete selected"));
                    if ui.add_enabled(any, button).on_hover_text("Delete").clicked() {
                        self.ask_delete();
                    }
                    ui.checkbox(&mut self.recycle, t("Use Recycle Bin"))
                        .on_hover_text(t("Slower, but files can be restored"));
                    ui.checkbox(&mut self.dry_run, t("Dry run"))
                        .on_hover_text(t("Show what would be deleted without touching anything"));
                });
            });
        });
    }

    /// Сводка по отмеченным строкам, а если их нет, по строке под курсором.
    fn selection_summary(&self) -> String {
        let (mut count, mut bytes, mut unknown) = (0, 0, false);
        for e in self.entries.iter().filter(|e| e.selected) {
            count += 1;
            bytes += e.size.unwrap_or(0);
            unknown |= e.size.is_none();
        }
        if count == 0 {
            return match self.focused.and_then(|i| self.entries.get(i)) {
                Some(e) => {
                    format!("{}: {}", t("Current"), shorten(&e.name))
                }
                None => format!("{}: {}", t("Items"), theme::num(self.view.len() as u64)),
            };
        }
        let mark = if unknown { " …" } else { "" };
        format!("{}: {} · {}{mark}", t("Selected"), theme::num(count), theme::size(bytes))
    }

    fn error_log(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.strong(t("Error log"));
            if ui.button(t("Show errors.log")).clicked() {
                show_in_explorer(&config::log_path());
            }
            if ui.button(t("Hide")).clicked() {
                self.show_errors = false;
            }
        });
        if self.errors.is_empty() {
            ui.weak(t("No errors"));
            return;
        }
        let height = ui.text_style_height(&TextStyle::Small);
        let area = ScrollArea::vertical().max_height(130.0).auto_shrink([false, true]);
        area.show_rows(ui, height, self.errors.len(), |ui, range| {
            for e in &self.errors[range] {
                let text = if e.path.as_os_str().is_empty() {
                    e.message.clone()
                } else {
                    format!("{}: {}", e.path.display(), e.message)
                };
                let text = RichText::new(text).small().color(ui.visuals().error_fg_color);
                ui.add(Label::new(text).truncate());
            }
        });
    }
}

fn job_progress(ui: &mut Ui, job: &mut Job) {
    let done = job.progress.done();
    let files = job.progress.files.load(Relaxed);
    let elapsed = job.sample.0.elapsed().as_secs_f64();
    if elapsed >= 0.4 {
        job.speed = (files - job.sample.1) as f64 / elapsed;
        job.sample = (Instant::now(), files);
    }
    let action = if job.options.dry_run { t("Dry run") } else { t("Deleting") };
    ui.horizontal(|ui| {
        ui.label(format!("{action}: {} / {}", theme::num(done), theme::num(job.total)));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(theme::rate(job.speed as u64));
        });
    });
    let bar = ProgressBar::new(done as f32 / job.total as f32).fill(theme::ACCENT);
    ui.add(bar.desired_height(8.0).corner_radius(4));
}

/// Подсказка, пока папку держат над окном.
pub(super) fn drop_overlay(ctx: &egui::Context) {
    if ctx.input(|i| i.raw.hovered_files.is_empty()) {
        return;
    }
    let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::new("drop"));
    let painter = ctx.layer_painter(layer);
    let rect = ctx.content_rect();
    painter.rect_filled(rect, 0.0, theme::ACCENT.gamma_multiply(0.75));
    painter.text(
        rect.center(),
        Align2::CENTER_CENTER,
        t("Drop to open the folder"),
        egui::FontId::proportional(26.0),
        egui::Color32::WHITE,
    );
}

fn show_in_explorer(path: &Path) {
    // Проводник разбирает кавычки сам, поэтому строку передаём как есть.
    let _ = Command::new("explorer.exe").raw_arg(format!("/select,\"{}\"", path.display())).spawn();
}

/// Длинное имя не должно вытеснять кнопки.
pub(super) fn shorten(name: &str) -> String {
    if name.chars().count() <= 30 {
        return name.to_owned();
    }
    name.chars().take(29).chain(['…']).collect()
}
