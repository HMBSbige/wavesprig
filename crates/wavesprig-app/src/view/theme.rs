use nsh_base::{Theme, theme};
use nsh_core::{element::FONT_SANS, prelude::*};
use wavesprig_control::Tone;

const fn pair(light: u32, dark: u32) -> AdaptiveColor {
    AdaptiveColor {
        light: rgba(light).to_hsla(),
        dark: rgba(dark).to_hsla(),
    }
}

// WinUI 的半透明画刷叠在页面、卡片和弹窗上，不能预先与某一种底色混合。
pub(super) const LAYER: AdaptiveColor = pair(0xff_ff_ff_80, 0x3a_3a_3a_4c);
pub(super) const CONTROL: AdaptiveColor = pair(0xff_ff_ff_b3, 0xff_ff_ff_0f);
pub(super) const CONTROL_HOVER: AdaptiveColor = pair(0xf9_f9_f9_80, 0xff_ff_ff_15);
pub(super) const CONTROL_PRESSED: AdaptiveColor = pair(0xf9_f9_f9_4d, 0xff_ff_ff_08);
pub(super) const CONTROL_TOP: AdaptiveColor = pair(0x00_00_00_0f, 0xff_ff_ff_18);
pub(super) const CONTROL_BOTTOM: AdaptiveColor = pair(0x00_00_00_29, 0xff_ff_ff_12);
pub(super) const STRONG: AdaptiveColor = pair(0x00_00_00_72, 0xff_ff_ff_8b);
pub(super) const DISABLED_ACCENT: AdaptiveColor = pair(0x00_00_00_37, 0xff_ff_ff_28);
pub(super) const ON_DISABLED_ACCENT: AdaptiveColor = pair(0xff_ff_ff_ff, 0xff_ff_ff_87);
pub(super) const NEUTRAL: AdaptiveColor = AdaptiveColor::rgb(0x8a_8a_8a, 0x9d_9d_9d);
pub(super) const GOOD: AdaptiveColor = AdaptiveColor::rgb(0x0f_7b_0f, 0x6c_cb_5f);
pub(super) const WARNING: AdaptiveColor = AdaptiveColor::rgb(0x9d_5d_00, 0xfc_e1_00);

pub fn theme_tokens() -> Tokens {
    let mut tokens = Theme::default().into_tokens();
    tokens.set_font(FONT_SANS, "Segoe UI Variable Text");
    let text = pair(0x00_00_00_e4, 0xff_ff_ff_ff);
    for (name, color) in [
        ("background", AdaptiveColor::rgb(0xf3_f3_f3, 0x20_20_20)),
        ("foreground", text),
        ("muted-foreground", pair(0x00_00_00_9e, 0xff_ff_ff_c5)),
        ("card", pair(0xff_ff_ff_b3, 0xff_ff_ff_0d)),
        ("popover", AdaptiveColor::rgb(0xff_ff_ff, 0x2c_2c_2c)),
        ("accent", pair(0x00_00_00_09, 0xff_ff_ff_0f)),
        ("border", pair(0x00_00_00_0f, 0xff_ff_ff_15)),
        ("input", pair(0x00_00_00_0f, 0xff_ff_ff_12)),
        ("ring", text),
        ("destructive", AdaptiveColor::rgb(0xc4_2b_1c, 0xff_99_a4)),
    ] {
        tokens.set_color(name, color);
    }
    tokens
}

// NSH 的 accent 是悬停底色；Windows 强调色会在窗口打开期间变化。
pub(super) fn accent() -> AdaptiveColor {
    accent_color().unwrap_or_else(|| theme().primary)
}

pub(super) fn on_accent() -> AdaptiveColor {
    accent().map(|c| c.readable_text())
}

pub(super) fn tone(tone: Tone) -> AdaptiveColor {
    match tone {
        Tone::Neutral => theme().muted_foreground,
        Tone::Info => accent(),
        Tone::Good => GOOD,
        Tone::Warning => WARNING,
        Tone::Error => theme().destructive,
    }
}
