//! Aussehen: Farben, Schrift und die wiederkehrenden Bausteine.

use eframe::egui::{epaint::*, *};
use marbles_app::words::tr;

pub const BLUE: Color32 = Color32::from_rgb(0x2F, 0x74, 0xFF);
pub const VIOLET: Color32 = Color32::from_rgb(0x8B, 0x45, 0xF0);
pub const GREEN: Color32 = Color32::from_rgb(0x2F, 0xB3, 0x5A);
pub const ORANGE: Color32 = Color32::from_rgb(0xE8, 0x7D, 0x1E);
pub const RED: Color32 = Color32::from_rgb(0xE0, 0x3E, 0x3E);

pub struct Look {
    pub logo: TextureHandle,
    /// Blau nach Violett, für Knöpfe und Balken.
    gradient: TextureHandle,
}

impl Look {
    pub fn new(ctx: &Context) -> Self {
        let mut fonts = FontDefinitions::empty();
        let data = FontData::from_static(include_bytes!("../assets/AdwaitaSans-Regular.ttf"));
        fonts.font_data.insert("sans".into(), data.into());
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            fonts.families.insert(family, vec!["sans".into()]);
        }
        ctx.set_fonts(fonts);
        for (theme, dark) in [(Theme::Light, false), (Theme::Dark, true)] {
            ctx.style_mut_of(theme, |style| {
                let gray = |light: u8, night: u8| Color32::from_gray(if dark { night } else { light });
                let v = &mut style.visuals;
                v.panel_fill = gray(255, 29);
                v.window_fill = gray(255, 36);
                v.faint_bg_color = gray(247, 36);
                v.extreme_bg_color = gray(255, 24);
                v.override_text_color = Some(gray(34, 232));
                v.weak_text_color = Some(gray(112, 158));
                v.selection.bg_fill = BLUE.gamma_multiply(0.45);
                v.selection.stroke = Stroke::new(1.5, BLUE);
                v.hyperlink_color = if dark { Color32::from_rgb(0x6F, 0xA5, 0xFF) } else { BLUE };
                v.window_corner_radius = 16.into();
                v.window_stroke = Stroke::new(1.0, gray(222, 58));
                let w = &mut v.widgets;
                w.noninteractive.bg_stroke = Stroke::new(1.0, gray(228, 54));
                for (state, light, night) in [(&mut w.inactive, 233, 58), (&mut w.hovered, 224, 68), (&mut w.active, 212, 78)] {
                    state.weak_bg_fill = gray(light, night);
                    state.bg_fill = gray(light - 12, night + 12);
                    state.corner_radius = 10.into();
                    state.bg_stroke = Stroke::NONE;
                    state.expansion = 0.0;
                }
                style.spacing.item_spacing = vec2(10.0, 8.0);
                style.spacing.button_padding = vec2(16.0, 9.0);
                style.spacing.slider_rail_height = 5.0;
                style.spacing.scroll = style::ScrollStyle::thin();
                for (kind, size) in [
                    (TextStyle::Body, 14.0),
                    (TextStyle::Button, 14.0),
                    (TextStyle::Small, 12.0),
                    (TextStyle::Heading, 28.0),
                    (TextStyle::Monospace, 14.0),
                ] {
                    style.text_styles.insert(kind, FontId::proportional(size));
                }
            });
        }
        let blend = |t: f32| Color32::from(lerp(Rgba::from(BLUE)..=Rgba::from(VIOLET), t));
        let line = ColorImage::new([64, 1], (0..64).map(|i| blend(i as f32 / 63.0)).collect());
        let logo = eframe::icon_data::from_png_bytes(include_bytes!("../assets/logo.png")).expect("eigenes Bild");
        let logo = ColorImage::from_rgba_unmultiplied([logo.width as usize, logo.height as usize], &logo.rgba);
        let smooth = TextureOptions { mipmap_mode: Some(TextureFilter::Linear), ..TextureOptions::LINEAR };
        Look {
            logo: ctx.load_texture("logo", logo, smooth),
            gradient: ctx.load_texture("verlauf", line, TextureOptions::LINEAR),
        }
    }

    pub fn logo(&self, ui: &mut Ui, size: f32) {
        ui.add(Image::new((self.logo.id(), Vec2::splat(size))).alt_text("Marbles"));
    }

    /// Eine Murmel, die beim Rollen so weit gedreht ist.
    pub fn ball(&self, ui: &Ui, center: Pos2, radius: f32, angle: f32) {
        let place = Rect::from_center_size(center, Vec2::splat(2.0 * radius));
        Image::new((self.logo.id(), place.size())).rotate(angle, Vec2::splat(0.5)).paint_at(ui, place);
    }

    /// Fläche mit dem Verlauf des Logos.
    pub fn fill(&self, painter: &Painter, rect: Rect, radius: f32, opacity: f32) {
        let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        let tint = Color32::WHITE.gamma_multiply(opacity);
        painter.add(RectShape::filled(rect, CornerRadius::same(radius as u8), tint).with_texture(self.gradient.id(), whole));
    }

    /// Der wichtigste Knopf eines Schirms.
    pub fn button(&self, ui: &mut Ui, text: &str, enabled: bool) -> Response {
        self.wide_button(ui, text, enabled, 0.0)
    }

    pub fn wide_button(&self, ui: &mut Ui, text: &str, enabled: bool, width: f32) -> Response {
        let label = WidgetText::from(strong(text, 14.0).color(Color32::WHITE));
        let galley = label.into_galley(ui, Some(TextWrapMode::Extend), f32::INFINITY, TextStyle::Button);
        let size = vec2((galley.size().x + 40.0).max(width), 36.0);
        let sense = if enabled { Sense::click() } else { Sense::hover() };
        let (rect, response) = ui.allocate_exact_size(size, sense);
        response.widget_info(|| WidgetInfo::labeled(Role::Button, enabled, text));
        let opacity = match enabled {
            false => 0.4,
            true if response.is_pointer_button_down_on() => 0.75,
            true if response.hovered() => 0.9,
            true => 1.0,
        };
        self.fill(ui.painter(), rect, 10.0, opacity);
        if response.has_focus() {
            ui.painter().rect_stroke(rect.expand(2.5), 12, Stroke::new(2.0, BLUE.gamma_multiply(0.6)), StrokeKind::Outside);
        }
        let color = Color32::WHITE.gamma_multiply(if enabled { 1.0 } else { 0.75 });
        ui.painter().galley_with_override_text_color(rect.center() - galley.size() / 2.0, galley, color);
        if enabled { response.on_hover_cursor(CursorIcon::PointingHand) } else { response }
    }
}

pub fn text(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).size(size)
}
pub fn strong(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).size(size).variation(b"wght", 600.0)
}
pub fn bold(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).size(size).variation(b"wght", 700.0)
}

/// Text, dessen Buchstaben von Blau nach Violett laufen.
pub fn colorful(ui: &mut Ui, text: &str, size: f32) -> Response {
    let mut job = eframe::egui::text::LayoutJob::default();
    let last = text.chars().count().saturating_sub(1).max(1) as f32;
    for (i, c) in text.chars().enumerate() {
        let color = Color32::from(lerp(Rgba::from(BLUE)..=Rgba::from(VIOLET), i as f32 / last));
        let mut format = TextFormat::simple(FontId::proportional(size), color);
        format.coords = eframe::egui::epaint::text::VariationCoords::new([(b"wght", 700.0)]);
        job.append(&c.to_string(), 0.0, format);
    }
    ui.add(Label::new(job).extend())
}

pub fn card<R>(ui: &mut Ui, content: impl FnOnce(&mut Ui) -> R) -> R {
    let v = ui.visuals();
    let frame = Frame::new().fill(v.faint_bg_color).stroke(v.widgets.noninteractive.bg_stroke).corner_radius(16).inner_margin(20);
    let inner = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        content(ui)
    });
    ui.add_space(8.0);
    inner.inner
}

/// Eingabefeld für eine Zeile, der Text steht immer in der Mitte. Ist er zu lang, wächst es.
pub fn input(ui: &mut Ui, name: &str, edit: TextEdit<'_>) -> Response {
    area(ui, name, edit.align(Align2::LEFT_CENTER).min_size(vec2(0.0, 40.0)))
}

/// Eingabefeld mit sichtbarem Rand. Der feste Name hält den Cursor im Feld, auch wenn
/// darüber etwas erscheint oder verschwindet.
pub fn area(ui: &mut Ui, name: &str, edit: TextEdit<'_>) -> Response {
    let v = ui.visuals();
    let frame = Frame::new().fill(v.extreme_bg_color).stroke(v.widgets.noninteractive.bg_stroke).corner_radius(10).inner_margin(Margin::symmetric(12, 10));
    let response = ui.add(edit.id(Id::unique(name)).frame(frame));
    if response.has_focus() {
        ui.painter().rect_stroke(response.rect, 10, Stroke::new(1.5, BLUE), StrokeKind::Inside);
    }
    response
}

pub fn notice(ui: &mut Ui, text: &str, color: Color32) {
    Frame::new().fill(color.gamma_multiply(0.13)).corner_radius(10).inner_margin(12).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.label(bold("!", 14.0).color(color));
            ui.label(text);
        });
    });
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    Overview,
    Down,
    Up,
    People,
    Hammer,
    Loop,
    Clock,
}

/// Selbst gezeichnete Zeichen, damit sie auf jedem Rechner gleich aussehen.
pub fn icon(painter: &Painter, center: Pos2, icon: Icon, color: Color32) {
    let line = Stroke::new(1.6, color);
    let at = |x: f32, y: f32| center + vec2(x, y);
    let lines = |points: &[Pos2]| {
        painter.add(PathShape::line(points.to_vec(), line));
    };
    match icon {
        Icon::Overview => {
            for (x, y) in [(-3.6, -3.6), (3.6, -3.6), (-3.6, 3.6), (3.6, 3.6)] {
                painter.circle_stroke(at(x, y), 2.7, line);
            }
        }
        Icon::Down | Icon::Up => {
            let s = if icon == Icon::Down { 1.0 } else { -1.0 };
            lines(&[at(0.0, -6.0 * s), at(0.0, 6.0 * s)]);
            lines(&[at(-4.5, 1.5 * s), at(0.0, 6.0 * s), at(4.5, 1.5 * s)]);
        }
        Icon::People => {
            painter.circle_stroke(at(0.0, -3.2), 3.0, line);
            let arc = (0..=12).map(|i| {
                let a = std::f32::consts::PI * i as f32 / 12.0;
                at(-6.0 * a.cos(), 6.5 - 5.0 * a.sin())
            });
            lines(&arc.collect::<Vec<_>>());
        }
        Icon::Hammer => {
            lines(&[at(-6.5, 6.5), at(1.5, -1.5)]);
            painter.line_segment([at(-1.6, -6.0), at(6.0, 1.6)], Stroke::new(4.2, color));
        }
        Icon::Loop => {
            painter.circle_stroke(center, 5.0, line);
            lines(&[at(2.5, -1.5), at(5.0, 1.0), at(7.5, -1.5)]);
        }
        Icon::Clock => {
            painter.circle_stroke(center, 6.2, line);
            lines(&[at(0.0, -3.6), at(0.0, 0.4), at(2.8, 2.0)]);
        }
    }
}

/// Verlauf des Guthabens. Zwischen zwei Zahlungen ändert sich nichts, daher Stufen.
pub fn curve(ui: &mut Ui, points: &[(i64, u64)], now: i64, format: impl Fn(u64) -> String, ago: impl Fn(i64) -> String) {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 150.0), Sense::hover());
    let plot = Rect::from_min_max(rect.min + vec2(0.0, 6.0), rect.max - vec2(48.0, 20.0));
    let (first, now) = (points[0].0, now.max(points[points.len() - 1].0).max(points[0].0 + 1));
    let highest = points.iter().map(|p| p.1).max().unwrap_or(1).max(1) as f64 / crate::core::COIN as f64;
    // Runder Schritt für zwei bis vier Linien.
    let power = 10f64.powf((highest / 2.0).log10().floor());
    let step = [1.0, 2.0, 2.5, 5.0].map(|f| f * power).into_iter().rev().find(|s| highest / s >= 2.0).unwrap_or(power);
    let top = (highest / step).ceil() * step;
    let x = |time: i64| plot.left() + plot.width() * ((time - first) as f64 / (now - first) as f64) as f32;
    let y = |units: u64| plot.bottom() - plot.height() * (units as f64 / crate::core::COIN as f64 / top) as f32;
    let painter = ui.painter();
    let (weak, grid) = (ui.visuals().weak_text_color(), ui.visuals().widgets.noninteractive.bg_stroke);
    // Volle Beträge ohne Nachkommastellen, in jeder Sprache.
    let label_end = format(0).split_off(1);
    for i in 0..=(top / step).round() as u32 {
        let value = step * f64::from(i);
        let line = plot.bottom() - plot.height() * (value / top) as f32;
        painter.hline(plot.x_range(), line, grid);
        let label = format((value * crate::core::COIN as f64) as u64);
        let label = label.strip_suffix(&label_end).unwrap_or(&label).to_string();
        painter.text(pos2(plot.right() + 8.0, line), Align2::LEFT_CENTER, label, FontId::proportional(11.5), weak);
    }
    painter.text(pos2(plot.left(), rect.bottom()), Align2::LEFT_BOTTOM, ago(first), FontId::proportional(11.5), weak);
    painter.text(pos2(plot.right(), rect.bottom()), Align2::RIGHT_BOTTOM, tr("jetzt"), FontId::proportional(11.5), weak);
    let mut line = vec![];
    let mut area = Mesh::default();
    let tint = |at: f32| BLUE.gamma_multiply(0.03 + 0.24 * ((plot.bottom() - at) / plot.height()));
    for (i, (time, units)) in points.iter().enumerate() {
        let (from, to, high) = (x(*time), x(points.get(i + 1).map_or(now, |p| p.0)), y(*units));
        line.extend([pos2(from, high), pos2(to, high)]);
        if to > from {
            let start = area.vertices.len() as u32;
            for p in [pos2(from, high), pos2(to, high), pos2(to, plot.bottom()), pos2(from, plot.bottom())] {
                area.colored_vertex(p, tint(p.y));
            }
            area.add_triangle(start, start + 1, start + 2);
            area.add_triangle(start, start + 2, start + 3);
        }
    }
    line.dedup();
    painter.add(Shape::mesh(area));
    painter.add(PathShape::line(line, Stroke::new(2.0, BLUE)));
    let Some(pointer) = response.hover_pos().filter(|p| plot.x_range().contains(p.x)) else { return };
    let time = first + (f64::from((pointer.x - plot.left()) / plot.width()) * (now - first) as f64) as i64;
    if let Some((_, units)) = points.iter().rev().find(|p| p.0 <= time) {
        painter.vline(pointer.x, plot.y_range(), Stroke::new(1.0, weak));
        painter.circle(pos2(pointer.x, y(*units)), 4.5, BLUE, Stroke::new(2.0, ui.visuals().faint_bg_color));
        response.on_hover_ui_at_pointer(|ui| {
            ui.label(strong(format(*units), 14.0));
            ui.label(text(ago(time), 12.0).weak());
        });
    }
}

/// Bild mit weißem Rand, wie ihn Lesegeräte brauchen.
pub fn qr(ctx: &Context, address: &str) -> Option<TextureHandle> {
    let code = qrcode::QrCode::with_error_correction_level(address, qrcode::EcLevel::M).ok()?;
    let pixels = code.to_colors().iter().map(|c| c.select(Color32::BLACK, Color32::WHITE)).collect();
    Some(ctx.load_texture("qr", ColorImage::new([code.width(); 2], pixels), TextureOptions::NEAREST))
}

/// Eine Adresse in gleich langen Zeilen, zwei oder bei der langen Form vier, damit sie ohne Umbruch an falscher Stelle passt.
pub fn two_lines(address: &str) -> String {
    let lines = if address.len() > 100 { 4 } else { 2 };
    let all: Vec<_> = address.as_bytes().chunks(address.len().div_ceil(lines).max(1)).map(String::from_utf8_lossy).collect();
    all.join("\n")
}
