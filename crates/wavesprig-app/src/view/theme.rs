use eframe::egui::{
    self, Color32, Context, CornerRadius, FontId, Stroke, TextStyle, Theme, Ui, Visuals,
};
use wavesprig_control::Tone;

use super::fonts;

#[derive(Clone, Copy, Debug)]
pub(super) struct Palette {
    pub accent: Color32,
    pub on_accent: Color32,
    pub good: Color32,
    pub warning: Color32,
    pub error: Color32,
    pub neutral: Color32,
    pub sidebar: Color32,
    pub background: Color32,
    pub card: Color32,
    pub border: Color32,
    pub weak: Color32,
    pub strong: Color32,
}

const LIGHT: Palette = Palette {
    accent: Color32::from_rgb(0x00, 0x5f, 0xb8),
    on_accent: Color32::WHITE,
    good: Color32::from_rgb(0x0f, 0x7b, 0x0f),
    warning: Color32::from_rgb(0x9d, 0x5d, 0x00),
    error: Color32::from_rgb(0xc4, 0x2b, 0x1c),
    neutral: Color32::from_gray(0x70),
    sidebar: Color32::from_gray(0xee),
    background: Color32::from_gray(0xf7),
    card: Color32::WHITE,
    border: Color32::from_gray(0xe0),
    weak: Color32::from_gray(0x5f),
    strong: Color32::from_gray(0x1a),
};

const DARK: Palette = Palette {
    accent: Color32::from_rgb(0x60, 0xcd, 0xff),
    on_accent: Color32::from_rgb(0x00, 0x1a, 0x2b),
    good: Color32::from_rgb(0x6c, 0xcb, 0x5f),
    warning: Color32::from_rgb(0xfc, 0xe1, 0x00),
    error: Color32::from_rgb(0xff, 0x99, 0xa4),
    neutral: Color32::from_gray(0x9a),
    sidebar: Color32::from_gray(0x1c),
    background: Color32::from_gray(0x24),
    card: Color32::from_gray(0x2d),
    border: Color32::from_gray(0x3d),
    weak: Color32::from_gray(0xb4),
    strong: Color32::from_gray(0xf5),
};

impl Palette {
    pub(super) fn of(ui: &Ui) -> Self {
        if ui.visuals().dark_mode { DARK } else { LIGHT }
    }

    pub(super) fn tone(&self, tone: Tone) -> Color32 {
        match tone {
            Tone::Neutral => self.neutral,
            Tone::Good => self.good,
            Tone::Info => self.accent,
            Tone::Warning => self.warning,
            Tone::Error => self.error,
        }
    }

    pub(super) fn tint(&self, color: Color32) -> Color32 {
        let base = self.card;
        let mix = |a: u8, b: u8| ((u16::from(a) * 30 + u16::from(b) * 226) / 256) as u8;
        Color32::from_rgb(
            mix(color.r(), base.r()),
            mix(color.g(), base.g()),
            mix(color.b(), base.b()),
        )
    }
}

const CARD_RADIUS: u8 = 8;
pub(super) const SIDEBAR_WIDTH: f32 = 272.0;

pub fn install(ctx: &Context) {
    fonts::install(ctx);
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Small, FontId::proportional(12.0)),
            (TextStyle::Body, FontId::proportional(14.0)),
            (TextStyle::Button, FontId::proportional(14.0)),
            (TextStyle::Heading, FontId::proportional(22.0)),
            (TextStyle::Monospace, FontId::monospace(13.0)),
        ]
        .into();
        let spacing = &mut style.spacing;
        spacing.item_spacing = egui::vec2(8.0, 8.0);
        spacing.button_padding = egui::vec2(12.0, 5.0);
        spacing.interact_size.y = 28.0;
        spacing.slider_width = 220.0;
        spacing.combo_width = 160.0;
    });
    for (theme, palette) in [(Theme::Light, LIGHT), (Theme::Dark, DARK)] {
        ctx.style_mut_of(theme, |style| visuals(&mut style.visuals, palette));
    }
}

fn visuals(v: &mut Visuals, p: Palette) {
    let radius = CornerRadius::same(5);
    v.panel_fill = p.background;
    v.window_fill = p.card;
    v.window_stroke = Stroke::new(1.0, p.border);
    v.window_corner_radius = CornerRadius::same(CARD_RADIUS);
    v.selection.bg_fill = p.accent.gamma_multiply(0.35);
    v.selection.stroke = Stroke::new(1.0, p.accent);
    v.hyperlink_color = p.accent;
    v.warn_fg_color = p.warning;
    v.error_fg_color = p.error;
    v.faint_bg_color = p.tint(p.neutral);
    v.extreme_bg_color = if v.dark_mode {
        Color32::from_gray(0x1e)
    } else {
        Color32::WHITE
    };
    for widget in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        widget.corner_radius = radius;
    }
    v.widgets.noninteractive.fg_stroke.color = p.strong;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    v.widgets.inactive.fg_stroke.color = p.strong;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, p.border);
    v.widgets.hovered.fg_stroke.color = p.strong;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, p.accent.gamma_multiply(0.6));
    v.widgets.active.bg_stroke = Stroke::new(1.0, p.accent);
}

pub(super) fn card_frame(ui: &Ui) -> egui::Frame {
    let p = Palette::of(ui);
    egui::Frame::NONE
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CARD_RADIUS)
        .inner_margin(16)
}

pub(super) fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    card_frame(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add(ui);
    });
}
