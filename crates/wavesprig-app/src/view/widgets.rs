use eframe::egui::{
    self, Button, Color32, ColorImage, ComboBox, Context, FontId, Id, Image, IntoAtoms, Rect,
    Response, RichText, Role, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, Vec2,
    WidgetInfo, pos2, text::LayoutJob, text::TextWrapping, vec2,
};

use wavesprig_control::Snapshot;

use super::theme::Palette;
use crate::locale::{Locale, t};

pub(super) fn button(ui: &mut Ui, label: &str, primary: bool, enabled: bool) -> Response {
    add_button(ui, None, label, primary, enabled)
}

pub(super) fn admin_button(
    ui: &mut Ui,
    l: &Locale,
    label: &str,
    primary: bool,
    enabled: bool,
) -> Response {
    let shield = shield(ui.ctx())
        .map(|texture| Image::from_texture(&texture).fit_to_exact_size(Vec2::splat(SHIELD_SIZE)));
    add_button(ui, shield, label, primary, enabled).on_hover_text(t!(l, "needs-admin"))
}

fn add_button(
    ui: &mut Ui,
    icon: Option<Image<'_>>,
    label: &str,
    primary: bool,
    enabled: bool,
) -> Response {
    let p = Palette::of(ui);
    let mut text = RichText::new(label);
    if primary {
        text = text.color(p.on_accent);
    }
    let mut button = match icon {
        Some(icon) => Button::new((icon, text)),
        None => Button::new(text),
    };
    if primary {
        button = button.fill(p.accent);
    }
    ui.add_enabled(enabled, button)
}

// 卡片边框色太浅，未选中的复选框单独加深。
pub(super) fn checkbox<'a>(
    ui: &mut Ui,
    checked: &'a mut bool,
    atoms: impl IntoAtoms<'a>,
) -> Response {
    let p = Palette::of(ui);
    ui.scope(|ui| {
        let widgets = &mut ui.visuals_mut().widgets;
        let border = Stroke::new(1.0, p.neutral);
        widgets.noninteractive.bg_stroke = border;
        widgets.noninteractive.bg_fill = widgets.inactive.bg_fill;
        widgets.inactive.bg_stroke = border;
        widgets.hovered.bg_stroke = Stroke::new(1.0, p.accent);
        ui.checkbox(checked, atoms)
    })
    .inner
}

const SHIELD_SIZE: f32 = 16.0;

// 按物理像素缓存系统盾牌，跨屏缩放时重新取图。
fn shield(ctx: &Context) -> Option<TextureHandle> {
    let id = Id::unique("uac-shield");
    let size = (SHIELD_SIZE * ctx.pixels_per_point()).round() as u16;
    if let Some((cached, texture)) = ctx.data(|d| d.get_temp::<(u16, Option<TextureHandle>)>(id))
        && cached == size
    {
        return texture;
    }
    let texture = wavesprig_control::shield_icon(size).ok().map(|icon| {
        let image = ColorImage::from_rgba_unmultiplied(
            [icon.width as usize, icon.height as usize],
            &icon.pixels,
        );
        ctx.load_texture("uac-shield", image, TextureOptions::default())
    });
    ctx.data_mut(|d| d.insert_temp(id, (size, texture.clone())));
    texture
}

pub(super) fn badge_frame(ui: &Ui, color: Color32) -> egui::Frame {
    egui::Frame::NONE
        .fill(Palette::of(ui).tint(color))
        .corner_radius(4)
}

pub(super) fn badge(ui: &mut Ui, text: &str, color: Color32) {
    badge_frame(ui, color)
        .inner_margin(egui::Margin::symmetric(6, 1))
        .show(ui, |ui| {
            ui.label(RichText::new(text).small().color(color));
        });
}

pub(super) fn fields(id: &str) -> egui::Grid {
    egui::Grid::new(id)
        .num_columns(2)
        .spacing(vec2(16.0, FIELD_SPACING))
        .min_row_height(0.0)
        .max_col_width(f32::MAX)
}

pub(super) const FIELD_SPACING: f32 = 10.0;

// 标题与右侧多行内容的首行对齐。
pub(super) fn field_title(ui: &mut Ui, title: impl Into<String>) {
    let p = Palette::of(ui);
    ui.vertical(|ui| ui.label(RichText::new(title).color(p.weak)));
}

pub(super) fn field(ui: &mut Ui, title: String, value: impl Into<egui::WidgetText>) -> Response {
    field_title(ui, title);
    let response = ui.label(value);
    ui.end_row();
    response
}

pub(super) fn choice<T: Copy + PartialEq>(
    ui: &mut Ui,
    title: String,
    combo: ComboBox,
    selected: &mut T,
    options: impl IntoIterator<Item = T>,
    name: impl Fn(T) -> String,
) {
    let label = ui.label(title);
    combo
        .selected_text(name(*selected))
        .show_ui(ui, |ui| {
            for value in options {
                ui.selectable_value(selected, value, name(value));
            }
        })
        .response
        .labelled_by(label.id);
    ui.end_row();
}

pub(super) fn section_card(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui)) {
    super::theme::card(ui, |ui| {
        section(ui, title);
        add(ui);
    });
}

pub(super) fn section(ui: &mut Ui, title: &str) {
    ui.label(RichText::new(title).strong().size(16.0));
}

pub(super) fn note(ui: &mut Ui, text: &str) {
    let p = Palette::of(ui);
    ui.label(RichText::new(text).color(p.weak));
}

pub(super) fn elided(
    painter: &egui::Painter,
    text: &str,
    font: FontId,
    color: Color32,
    width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = TextWrapping::truncate_at_width(width);
    painter.layout_job(job)
}

pub(super) fn nav_row(
    ui: &mut Ui,
    selected: bool,
    height: f32,
    label: &str,
    paint: impl FnOnce(&egui::Painter, Rect, &Palette),
) -> Response {
    let p = Palette::of(ui);
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::ListBoxOption, true, selected, label));
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let fill = if selected {
            Some(p.tint(p.accent))
        } else if response.hovered() {
            Some(p.tint(p.neutral))
        } else {
            None
        };
        if let Some(fill) = fill {
            painter.rect_filled(rect, 6, fill);
        }
        if selected {
            let bar =
                Rect::from_min_size(pos2(rect.left(), rect.center().y - 9.0), vec2(3.0, 18.0));
            painter.rect_filled(bar, 2, p.accent);
        }
        if response.has_focus() {
            painter.rect_stroke(
                rect.shrink(1.0),
                6,
                Stroke::new(2.0, p.accent),
                StrokeKind::Inside,
            );
        }
        paint(painter, rect.shrink2(vec2(14.0, 8.0)), &p);
    }
    response
}

pub(super) fn tab(ui: &mut Ui, selected: bool, label: &str) -> Response {
    let p = Palette::of(ui);
    let font = FontId::proportional(15.0);
    let color = if selected { p.strong } else { p.weak };
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, color);
    let size = vec2(galley.size().x + 20.0, 34.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::Tab, true, selected, label));
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if response.hovered() && !selected {
            painter.rect_filled(rect, 5, p.tint(p.neutral));
        }
        let pos = pos2(rect.center().x - galley.size().x / 2.0, rect.top() + 6.0);
        painter.galley(pos, galley, color);
        if selected {
            let bar = Rect::from_center_size(
                pos2(rect.center().x, rect.bottom() - 2.0),
                vec2(size.x - 24.0, 3.0),
            );
            painter.rect_filled(bar, 2, p.accent);
        }
        if response.has_focus() {
            painter.rect_stroke(rect, 5, Stroke::new(2.0, p.accent), StrokeKind::Inside);
        }
    }
    response
}

pub(super) fn preferences_error(ui: &mut Ui, snapshot: &Snapshot, l: &Locale) {
    if let Some(error) = &snapshot.preferences_error {
        let error = l.messages.port_error(error);
        let text = t!(l, "preferences-save-failed", error = error);
        ui.label(RichText::new(text).color(Palette::of(ui).error));
    }
}

pub(super) fn size_text(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 1024.0 {
        format!("{:.2} GB", mb / 1024.0)
    } else {
        format!("{mb:.1} MB")
    }
}

fn decibels(level: f32) -> f32 {
    20.0 * level.max(1e-6).log10()
}

fn db_text(db: f32) -> String {
    let rounded = (db * 10.0).round() / 10.0;
    // -0.0 + 0.0 得到 +0.0。
    format!("{:.1} dB", rounded + 0.0)
}

fn level_text(level: f32) -> String {
    if level > 1e-6 {
        db_text(decibels(level))
    } else {
        "−∞ dB".to_owned()
    }
}

/// 接近满幅时变色，提示削波风险。
fn level_color(p: &Palette, level: f32) -> Color32 {
    match decibels(level) {
        db if db > -0.1 => p.error,
        db if db > -6.0 => p.warning,
        _ => p.good,
    }
}

/// 电平在 `bar` 上的横坐标，刻度为 -60…0 dBFS。
fn level_x(bar: Rect, level: f32) -> f32 {
    bar.left() + bar.width() * ((decibels(level) + 60.0) / 60.0).clamp(0.0, 1.0)
}

fn paint_level(ui: &Ui, bar: Rect, level: f32, color: Color32) {
    let p = Palette::of(ui);
    ui.painter().rect_filled(bar, 3, p.tint(p.neutral));
    let x = level_x(bar, level);
    if x > bar.left() {
        ui.painter().rect_filled(bar.with_max_x(x), 3, color);
    }
}

/// 一个输出声道：RMS 填充，竖线标峰值。
pub(super) fn meter(ui: &mut Ui, l: &Locale, label: &str, peak: f32, rms: f32) {
    let p = Palette::of(ui);
    ui.horizontal(|ui| {
        ui.add_sized(
            vec2(36.0, 18.0),
            egui::Label::new(RichText::new(label).small().color(p.weak)),
        );
        let width = (ui.available_width() - 80.0).max(120.0);
        let (bar, response) = ui.allocate_exact_size(vec2(width, 12.0), Sense::hover());
        let text = level_text(peak);
        let name = t!(l, "meter-peak", channel = label, level = text.as_str());
        response.widget_info(|| WidgetInfo::labeled(Role::Meter, true, &name));
        paint_level(ui, bar, rms, p.good);
        if peak > 1e-6 {
            ui.painter().vline(
                level_x(bar, peak),
                (bar.top() - 2.0)..=(bar.bottom() + 2.0),
                Stroke::new(2.0, level_color(&p, peak)),
            );
        }
        ui.label(RichText::new(text).small().monospace().color(p.weak));
    });
}

pub(super) const LEVEL_WIDTH: f32 = 44.0;

/// 流列表中的峰值电平。
pub(super) fn stream_level(ui: &mut Ui, l: &Locale, peak: f32) {
    let p = Palette::of(ui);
    let (rect, response) = ui.allocate_exact_size(vec2(LEVEL_WIDTH, 18.0), Sense::hover());
    let name = t!(l, "stream-level", level = level_text(peak));
    response.widget_info(|| WidgetInfo::labeled(Role::Meter, true, &name));
    if ui.is_rect_visible(rect) {
        let bar = Rect::from_center_size(rect.center(), vec2(LEVEL_WIDTH, 6.0));
        paint_level(ui, bar, peak, level_color(&p, peak));
    }
}

#[test]
fn decibels_never_show_negative_zero() {
    assert_eq!(db_text(-0.04), "0.0 dB");
    assert_eq!(db_text(-0.06), "-0.1 dB");
}
