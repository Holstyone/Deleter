//! Оформление: шрифт, цвета, иконки, форматирование чисел и дат.

use std::sync::Arc;
use std::time::SystemTime;

use eframe::egui::{
    self, pos2, vec2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin,
    Painter, Rect, Shape, Stroke, TextStyle, Visuals,
};

use crate::i18n::{self, t};
use crate::scan::Kind;

pub const ACCENT: Color32 = Color32::from_rgb(59, 130, 246);
/// Только для опасных действий и ошибок.
pub const DANGER: Color32 = Color32::from_rgb(220, 38, 38);

pub fn setup(ctx: &egui::Context, dark: bool) {
    set_fonts(ctx);
    ctx.all_styles_mut(|s| {
        s.text_styles.insert(TextStyle::Heading, FontId::proportional(19.0));
        s.text_styles.insert(TextStyle::Body, FontId::proportional(14.0));
        s.text_styles.insert(TextStyle::Button, FontId::proportional(14.0));
        s.text_styles.insert(TextStyle::Small, FontId::proportional(12.0));
        s.text_styles.insert(TextStyle::Monospace, FontId::monospace(12.5));
        s.spacing.item_spacing = vec2(8.0, 6.0);
        s.spacing.button_padding = vec2(10.0, 5.0);
        s.spacing.interact_size.y = 28.0;
        s.spacing.icon_width = 18.0;
        s.spacing.icon_width_inner = 11.0;
        s.interaction.selectable_labels = false;
    });
    ctx.set_visuals_of(egui::Theme::Dark, visuals(true));
    ctx.set_visuals_of(egui::Theme::Light, visuals(false));
    set_dark(ctx, dark);
}

/// Подключает шрифты для текущего языка.
pub fn set_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "noto".into(),
        Arc::new(FontData::from_static(include_bytes!("../../assets/NotoSans-Regular.ttf"))),
    );
    // Стандартные шрифты egui остаются запасными: в них есть значки для кнопок.
    fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "noto".into());
    fonts.families.entry(FontFamily::Monospace).or_default().push("noto".into());
    // Для китайского, японского и корейского берём шрифт, который есть в самой Windows.
    let extra = i18n::current().font.and_then(|(file, shift)| {
        let windows = std::env::var_os("SystemRoot")?;
        let bytes = std::fs::read(std::path::Path::new(&windows).join("Fonts").join(file)).ok()?;
        let tweak = egui::FontTweak { y_offset_factor: shift, ..Default::default() };
        Some(FontData::from_owned(bytes).tweak(tweak))
    });
    if let Some(font) = extra {
        fonts.font_data.insert("extra".into(), Arc::new(font));
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            fonts.families.entry(family).or_default().insert(1, "extra".into());
        }
    }
    ctx.set_fonts(fonts);
}

pub fn set_dark(ctx: &egui::Context, dark: bool) {
    ctx.set_theme(if dark { egui::Theme::Dark } else { egui::Theme::Light });
}

fn visuals(dark: bool) -> Visuals {
    let rgb = Color32::from_rgb;
    let mut v = if dark { Visuals::dark() } else { Visuals::light() };
    // Фон панелей, полей ввода, чётных строк, кнопок; рамка; текст.
    let (panel, field, stripe, button, hover, border, text) = if dark {
        (
            rgb(24, 26, 31),
            rgb(16, 18, 22),
            rgb(28, 31, 37),
            rgb(42, 46, 55),
            rgb(54, 59, 70),
            rgb(46, 50, 60),
            rgb(222, 226, 233),
        )
    } else {
        (
            rgb(249, 250, 252),
            rgb(255, 255, 255),
            rgb(242, 244, 248),
            rgb(232, 235, 241),
            rgb(220, 225, 234),
            rgb(214, 219, 228),
            rgb(31, 36, 46),
        )
    };
    v.panel_fill = panel;
    v.window_fill = panel;
    v.extreme_bg_color = field;
    v.faint_bg_color = stripe;
    v.window_stroke = Stroke::new(1.0_f32, border);
    v.window_corner_radius = CornerRadius::same(12);
    v.menu_corner_radius = CornerRadius::same(8);
    v.selection.bg_fill = ACCENT.gamma_multiply(if dark { 0.45 } else { 0.28 });
    v.selection.stroke = Stroke::new(1.0_f32, if dark { Color32::WHITE } else { text });
    v.hyperlink_color = ACCENT;
    v.error_fg_color = if dark { rgb(248, 113, 113) } else { DANGER };
    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = CornerRadius::same(6);
        w.fg_stroke = Stroke::new(1.0_f32, text);
        w.expansion = 0.0;
    }
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, border);
    v.widgets.inactive.bg_fill = button;
    v.widgets.inactive.weak_bg_fill = button;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, hover);
    v.widgets.hovered.bg_fill = hover;
    v.widgets.hovered.weak_bg_fill = hover;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT.gamma_multiply(0.6));
    v.widgets.active.bg_fill = ACCENT;
    v.widgets.active.weak_bg_fill = ACCENT;
    v
}

/// Рамка панели с одинаковыми отступами.
pub fn panel_frame(ctx: &egui::Context) -> egui::Frame {
    egui::Frame::new().fill(ctx.style().visuals.panel_fill).inner_margin(Margin::symmetric(12, 10))
}

pub fn danger_button(text: &str) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(text).color(Color32::WHITE)).fill(DANGER)
}

pub fn accent_button(text: &str) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(text).color(Color32::WHITE)).fill(ACCENT)
}

/// Рисует иконку по типу файла внутри квадрата.
pub fn paint_icon(p: &Painter, rect: Rect, kind: Kind) {
    let rgb = Color32::from_rgb;
    let at = |x: f32, y: f32| rect.lerp_inside(vec2(x, y));
    let area = |x0, y0, x1, y1| Rect::from_min_max(at(x0, y0), at(x1, y1));
    if kind == Kind::Folder {
        p.rect_filled(area(0.04, 0.16, 0.48, 0.5), 2.0, rgb(217, 154, 38));
        p.rect_filled(area(0.04, 0.28, 0.96, 0.86), 2.5, rgb(245, 188, 66));
        return;
    }
    let color = match kind {
        Kind::Image => rgb(34, 160, 107),
        Kind::Document => ACCENT,
        Kind::Archive => rgb(180, 120, 40),
        Kind::Executable => rgb(124, 92, 220),
        Kind::Media => rgb(214, 90, 150),
        Kind::Link => rgb(20, 150, 170),
        Kind::Folder | Kind::Other => rgb(120, 128, 142),
    };
    p.rect_filled(area(0.14, 0.04, 0.86, 0.96), 3.0, color);
    let white = Color32::WHITE;
    let line = Stroke::new((rect.width() * 0.08).max(1.0), white);
    let poly = |points: Vec<egui::Pos2>| Shape::convex_polygon(points, white, Stroke::NONE);
    match kind {
        Kind::Image => {
            p.circle_filled(at(0.36, 0.32), rect.width() * 0.08, white);
            p.add(poly(vec![at(0.22, 0.78), at(0.5, 0.42), at(0.78, 0.78)]));
        }
        Kind::Document => {
            for (y, x) in [(0.3, 0.72), (0.5, 0.72), (0.7, 0.56)] {
                p.line_segment([at(0.28, y), at(x, y)], line);
            }
        }
        Kind::Archive => {
            for (i, y) in [0.14, 0.28, 0.42, 0.56].into_iter().enumerate() {
                let x = if i % 2 == 0 { 0.4 } else { 0.5 };
                p.rect_filled(area(x, y, x + 0.1, y + 0.12), 0.0, white);
            }
            p.rect_filled(area(0.38, 0.7, 0.62, 0.86), 1.0, white);
        }
        Kind::Executable => {
            p.line_segment([at(0.3, 0.34), at(0.46, 0.5)], line);
            p.line_segment([at(0.46, 0.5), at(0.3, 0.66)], line);
            p.line_segment([at(0.52, 0.68), at(0.72, 0.68)], line);
        }
        Kind::Media => {
            p.add(poly(vec![at(0.36, 0.28), at(0.72, 0.5), at(0.36, 0.72)]));
        }
        Kind::Link => {
            p.line_segment([at(0.3, 0.7), at(0.68, 0.32)], line);
            p.line_segment([at(0.42, 0.3), at(0.7, 0.3)], line);
            p.line_segment([at(0.7, 0.3), at(0.7, 0.58)], line);
        }
        Kind::Folder | Kind::Other => {}
    }
}

/// Значок окна: белый крест на синем квадрате.
pub fn window_icon() -> egui::IconData {
    const N: i32 = 64;
    let mut rgba = Vec::with_capacity((N * N * 4) as usize);
    for y in 0..N {
        for x in 0..N {
            // Скругление: расстояние до прямоугольника, сжатого на радиус.
            let (dx, dy) = ((x - x.clamp(14, N - 15)) as f32, (y - y.clamp(14, N - 15)) as f32);
            let inside = dx.hypot(dy) <= 14.0;
            let cross = ((x - y).abs() <= 5 || (x + y - N + 1).abs() <= 5)
                && (18..N - 18).contains(&x)
                && (18..N - 18).contains(&y);
            let c = if cross { Color32::WHITE } else { ACCENT };
            rgba.extend([c.r(), c.g(), c.b(), if inside { 255 } else { 0 }]);
        }
    }
    egui::IconData { rgba, width: N as u32, height: N as u32 }
}

/// Логотип для окна «О программе»: тот же рисунок, что и значок окна.
pub fn paint_logo(p: &Painter, rect: Rect) {
    let at = |x: f32, y: f32| rect.lerp_inside(vec2(x, y));
    let line = Stroke::new(rect.width() * 0.13, Color32::WHITE);
    p.rect_filled(rect, rect.width() * 0.22, ACCENT);
    p.line_segment([at(0.32, 0.32), at(0.68, 0.68)], line);
    p.line_segment([at(0.68, 0.32), at(0.32, 0.68)], line);
}

/// Треугольник раскрытия в дереве папок.
pub fn paint_arrow(p: &Painter, center: egui::Pos2, open: bool, color: Color32) {
    let c = center;
    let points = if open {
        vec![pos2(c.x - 4.0, c.y - 2.0), pos2(c.x + 4.0, c.y - 2.0), pos2(c.x, c.y + 3.0)]
    } else {
        vec![pos2(c.x - 2.0, c.y - 4.0), pos2(c.x + 3.0, c.y), pos2(c.x - 2.0, c.y + 4.0)]
    };
    p.add(Shape::convex_polygon(points, color, Stroke::NONE));
}

/// `1536` → `1.5 КБ`.
pub fn size(bytes: u64) -> String {
    let text = humansize::format_size(bytes, humansize::WINDOWS.decimal_places(1));
    if !i18n::cyrillic_units() {
        return text.replace('k', "K");
    }
    text.replace('B', "Б")
        .replace(['k', 'K'], "К")
        .replace('M', "М")
        .replace('G', "Г")
        .replace('T', "Т")
}

/// `1234567` → `1 234 567`.
pub fn num(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push('\u{a0}');
        }
        out.push(c);
    }
    out
}

/// Скорость удаления.
pub fn rate(files: u64) -> String {
    format!("{} {}", num(files), t("files/s"))
}

pub fn date(time: Option<SystemTime>) -> String {
    time.map_or_else(
        || "—".into(),
        |t| chrono::DateTime::<chrono::Local>::from(t).format("%d.%m.%Y %H:%M").to_string(),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn formats_numbers() {
        assert_eq!(super::num(0), "0");
        assert_eq!(super::num(1_234_567), "1\u{a0}234\u{a0}567");
        assert_eq!(super::size(1536), "1.5 KB");
        assert_eq!(super::size(5 << 30), "5 GB");
        assert_eq!(super::size(12), "12 B");
    }
}
