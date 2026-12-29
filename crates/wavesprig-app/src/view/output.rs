use nsh_base::theme;
use nsh_core::{AccessibilityValue, prelude::*};
use wavesprig_control::OutputLayout;

use super::{
    Panel, Workspace,
    theme::{GOOD, WARNING},
    widgets::{col, hint, row},
};
use crate::locale::t;

const SILENT_LEVEL: f32 = 1e-6;
const METER_FLOOR_DB: f32 = -60.0;

impl Workspace {
    pub(super) fn input_level(self, peak: Memo<f32>) -> View {
        let l = self.locale();
        let label = computed(move || t!(l, "stream-level", level = level_text(peak.get())));
        col()
            .flex_1()
            .min_w(px(92.))
            .max_w(px(220.))
            .gap_1()
            .child(hint(move || label.get()).text_size(px(12.)))
            .child(
                level_bar(peak, None)
                    .test_id("stream-input-level")
                    .role(AccessibilityRole::Progressbar)
                    .label(move || label.get())
                    .accessibility_value(move || Some(meter_value(peak.get()))),
            )
    }

    pub(super) fn output(self) -> View {
        let l = self.locale();
        let layout = computed(move || self.live.with(|l| l.layout));
        let theme = theme();
        row()
            .w_full()
            .gap_3()
            .px_3()
            .py_2()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.card)
            .child(hint(t!(l, "output-levels")).flex_none().whitespace_nowrap())
            .child(dynamic(move || self.channels(layout.get())))
            .child(
                self.panel_button("output-mix", t!(l, "mix-settings"), Panel::Mix)
                    .flex_none(),
            )
    }

    fn channels(self, layout: OutputLayout) -> View {
        let l = self.locale();
        let mut labels = vec![t!(l, "channel-left"), t!(l, "channel-right")];
        if layout != OutputLayout::Stereo {
            labels.extend([t!(l, "channel-center"), t!(l, "channel-lfe")]);
            if layout == OutputLayout::Surround71 {
                labels.extend([t!(l, "channel-back-left"), t!(l, "channel-back-right")]);
            }
            labels.extend([t!(l, "channel-side-left"), t!(l, "channel-side-right")]);
        }
        view()
            .grid()
            .grid_cols(if layout == OutputLayout::Stereo {
                1_u16
            } else {
                2
            })
            .gap_x_4()
            .gap_y(px(2.))
            .flex_1()
            .min_w_0()
            .text_size(px(13.))
            .text_color(theme().muted_foreground)
            .children(labels.into_iter().enumerate().map(|(index, name)| {
                let level = computed(move || {
                    self.live
                        .with(|live| live.levels.get(index).copied().unwrap_or_default())
                });
                let peak = computed(move || level.get().peak);
                let rms = computed(move || level.get().rms);
                let value = computed(move || level_text(peak.get()));
                let label = name.clone();
                let l = self.locale();
                row()
                    .test_id(&format!("output-channel-{index}"))
                    .role(AccessibilityRole::Progressbar)
                    .label(move || {
                        t!(
                            l,
                            "meter-peak",
                            channel = label.as_str(),
                            level = value.get()
                        )
                    })
                    .accessibility_value(move || Some(meter_value(peak.get())))
                    .min_w_0()
                    .child(text(name).w(px(32.)).flex_none())
                    .child(level_bar(rms, Some(peak)).h(px(8.)).flex_1().min_w_0())
                    .child(
                        text(move || value.get())
                            .w(px(70.))
                            .flex_none()
                            .text_right()
                            .whitespace_nowrap(),
                    )
            }))
    }
}

fn level_bar(level: Memo<f32>, peak: Option<Memo<f32>>) -> View {
    let mut bar = view()
        .relative()
        .w_full()
        .h(px(6.))
        .rounded_full()
        .bg(theme().muted_foreground.opacity(0.1))
        .child(
            view()
                .h_full()
                .rounded_full()
                .bg(move || level_color(level.get()))
                .w(move || relative(level_fraction(level.get()))),
        );
    if let Some(peak) = peak {
        bar = bar.child(
            view()
                .absolute()
                .top(px(-2.))
                .bottom(px(-2.))
                .w(px(2.))
                .left(move || relative(level_fraction(peak.get())))
                .ml(px(-1.))
                .bg(move || level_color(peak.get()))
                .opacity(move || {
                    let peak = peak.get();
                    if peak.is_finite() && peak > SILENT_LEVEL {
                        1_f32
                    } else {
                        0.
                    }
                }),
        );
    }
    bar
}

fn meter_value(level: f32) -> AccessibilityValue {
    AccessibilityValue {
        min: Some(0.),
        max: Some(1.),
        now: Some(if level.is_finite() {
            level.clamp(0., 1.)
        } else {
            0.
        }),
        text: Some(level_text(level).into()),
        ..Default::default()
    }
}

fn level_color(amplitude: f32) -> AdaptiveColor {
    match decibels(amplitude) {
        db if db > -0.1 => theme().destructive,
        db if db > -6.0 => WARNING,
        _ => GOOD,
    }
}

fn decibels(level: f32) -> f32 {
    let level = if level.is_finite() {
        level.max(SILENT_LEVEL)
    } else {
        SILENT_LEVEL
    };
    20.0 * level.log10()
}

fn level_fraction(level: f32) -> f32 {
    ((decibels(level) - METER_FLOOR_DB) / -METER_FLOOR_DB).clamp(0.0, 1.0)
}

fn level_text(level: f32) -> String {
    if level.is_finite() && level > SILENT_LEVEL {
        // 避免接近满幅时舍入成 −0.0。
        let rounded = (decibels(level) * 10.0).round() / 10.0 + 0.0;
        format!("{rounded:.1} dB")
    } else {
        "−∞ dB".to_owned()
    }
}
