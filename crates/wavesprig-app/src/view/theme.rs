use nsh_base::theme;
use nsh_core::element::AdaptiveColor;
use wavesprig_control::Tone;

// WinUI SystemFillColorSuccess 和 SystemFillColorCaution；NSH 没有对应的语义色。
pub(super) const GOOD: AdaptiveColor = AdaptiveColor::rgb(0x0f_7b_0f, 0x6c_cb_5f);
pub(super) const WARNING: AdaptiveColor = AdaptiveColor::rgb(0x9d_5d_00, 0xfc_e1_00);

pub(super) fn tone(tone: Tone) -> AdaptiveColor {
    match tone {
        Tone::Neutral => theme().muted_foreground,
        Tone::Info => theme().primary,
        Tone::Good => GOOD,
        Tone::Warning => WARNING,
        Tone::Error => theme().destructive,
    }
}
