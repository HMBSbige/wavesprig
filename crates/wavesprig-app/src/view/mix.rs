use nsh_base::{CheckboxElement, SliderElement, SliderValue, slider, theme};
use nsh_core::prelude::*;
use wavesprig_control::{
    CEILING_DB_RANGE, Command, EndpointId, FOLD_GAIN_DB_RANGE, LATENCY_MS_RANGE,
    LFE_FOLD_DEFAULT_DB, OUTPUT_GAIN_DB_RANGE, OutputLayout, RouteEdit, RouteSettings,
    VolumeFollow,
};

use super::{
    Panel, Workspace,
    theme::{NEUTRAL, STRONG, WARNING, accent},
    widgets::{Kind, button, check, col, field_row, hint, notice, radio_group, row, wrap},
};
use crate::locale::t;

#[derive(Clone, Copy)]
enum MixControl {
    Center,
    Surround,
    Lfe,
    Output,
    Ceiling,
    Latency,
}

impl MixControl {
    fn slider(self) -> SliderElement {
        let range = match self {
            Self::Center | Self::Surround | Self::Lfe => FOLD_GAIN_DB_RANGE,
            Self::Output => OUTPUT_GAIN_DB_RANGE,
            Self::Ceiling => CEILING_DB_RANGE,
            Self::Latency => {
                return slider()
                    .min(f64::from(*LATENCY_MS_RANGE.start()))
                    .max(f64::from(*LATENCY_MS_RANGE.end()));
            }
        };
        slider()
            .min(f64::from(*range.start()))
            .max(f64::from(*range.end()))
            .step(0.1)
    }

    fn value(self, route: RouteSettings) -> f64 {
        match self {
            Self::Center => f64::from(route.center_gain_db),
            Self::Surround => f64::from(route.surround_gain_db),
            Self::Lfe => f64::from(route.lfe_gain_db.unwrap_or(LFE_FOLD_DEFAULT_DB)),
            Self::Output => f64::from(route.output_gain_db),
            Self::Ceiling => f64::from(route.limiter.ceiling_db),
            Self::Latency => f64::from(route.latency_ms),
        }
    }

    fn edit(self, value: f64) -> RouteEdit {
        let db = decibels(value);
        match self {
            Self::Center => RouteEdit::Center(db),
            Self::Surround => RouteEdit::Surround(db),
            Self::Lfe => RouteEdit::Lfe(Some(db)),
            Self::Output => RouteEdit::Output(db),
            Self::Ceiling => RouteEdit::Ceiling(db),
            Self::Latency => RouteEdit::Latency(value.round() as u32),
        }
    }

    fn field(
        self,
        id: &str,
        label: impl IntoElement,
        name: String,
        value: impl Fn() -> f64 + Copy + 'static,
        enabled: impl Fn() -> bool + Copy + 'static,
        change: impl Fn(f64) + Copy + 'static,
    ) -> View {
        let readout = computed(move || self.readout(value()));
        let theme = theme();
        let muted = theme.muted_foreground;
        let color = move || if enabled() { accent() } else { NEUTRAL };
        let bar = self
            .slider()
            .test_id(id)
            .value(move || Some(SliderValue::Single(value())))
            .disabled(move || !enabled())
            .disabled_style(|s| s.opacity(0.5))
            .accessibility_label(move || {
                Some(SharedString::from(format!("{name}: {}", readout.get())))
            })
            .on_change(move |next: &SliderValue| {
                if let SliderValue::Single(next) = *next
                    && next.is_finite()
                    && enabled()
                {
                    change(next);
                }
            })
            .flex_1()
            .min_w(px(80.0))
            .track_style(|s| s.w_full().h(px(32.)).px_3().justify_center())
            .indicator_style(|s| s.h(px(4.)).rounded_full().bg(STRONG))
            .range_style(move |s| s.rounded_full().bg(color))
            .thumb_class("border-4 hover:border-3 data-dragging:border-5 focus-visible:outline-2")
            .thumb_style(|s| {
                s.size(px(20.))
                    .rounded_full()
                    .bg(color)
                    .border_color(theme.popover)
                    .ring(px(1.))
                    .ring_color(theme.input)
                    .outline_color(theme.ring)
                    .outline_offset(px(2.))
            });
        let controls = row().child(bar).child(
            text(move || readout.get())
                .w(px(72.0))
                .flex_none()
                .text_right()
                .style_when(move || !enabled(), |s| s.text_color(muted)),
        );
        field_row(label, controls).items_center()
    }

    fn readout(self, value: f64) -> String {
        match self {
            Self::Latency => format!("{value:.0} ms"),
            _ => format!("{value:.1} dB"),
        }
    }
}

fn decibels(value: f64) -> f32 {
    ((value * 10.0).round() / 10.0) as f32
}

fn mix_toggle(
    id: &str,
    label: String,
    checked: impl Fn() -> bool + Copy + 'static,
    change: impl Fn(bool) + Copy + 'static,
) -> CheckboxElement {
    check(id, label, checked, change)
        .flex_row_reverse()
        .justify_between()
        .w_full()
}

impl Workspace {
    pub(super) fn settings_actions(self) -> View {
        let l = self.locale();
        wrap()
            .child(
                button("mix-save", t!(l, "save"), Kind::Primary)
                    .disabled(move || !self.state.with(|state| state.settings.can_save()))
                    .on_press(move || {
                        let state = self.state.get_untracked();
                        if state.settings.can_save() {
                            self.send(Command::SaveSettings(state.settings.disk_revision));
                        }
                    }),
            )
            .child(
                self.command(
                    "mix-revert",
                    t!(l, "discard"),
                    Kind::Normal,
                    Command::RevertSettings,
                )
                .disabled(move || !self.state.with(|state| state.settings.dirty)),
            )
    }

    pub(super) fn settings_alert(self) -> Option<View> {
        let l = self.locale();
        let state = self.state.get();
        let settings = &state.settings;
        if let Some(problem) = &settings.problem {
            let alert = notice(theme().destructive).child(text(l.settings_problem(problem)));
            return Some(alert.when(problem.requires_reset(), |alert| {
                alert
                    .child(hint(t!(l, "settings-reset-hint")))
                    .child(wrap().child(
                        button("settings-reset", t!(l, "settings-reset"), Kind::Danger).on_press(
                            move || {
                                let state = self.state.get_untracked();
                                if state
                                    .settings
                                    .problem
                                    .as_ref()
                                    .is_some_and(wavesprig_control::SettingsProblem::requires_reset)
                                {
                                    self.send(Command::ResetSettings(state.settings.disk_revision));
                                }
                            },
                        ),
                    ))
            }));
        }
        settings
            .changed_on_disk
            .then(|| notice(WARNING).child(text(t!(l, "settings-changed-on-disk"))))
    }

    pub(super) fn mix(self, endpoint: EndpointId) -> View {
        let l = self.locale();
        let route = computed(move || self.mix_route(endpoint));
        let edit = move |edit| self.mix_edit(endpoint, edit);
        let stereo = move || route.get().output_layout == OutputLayout::Stereo;
        let alert = computed(move || {
            self.state.with(|state| {
                (
                    state.settings.problem.clone(),
                    state.settings.changed_on_disk,
                )
            })
        });
        let layouts = radio_group(
            "mix-layout",
            move || route.get().output_layout,
            [
                OutputLayout::Stereo,
                OutputLayout::Surround51,
                OutputLayout::Surround71,
            ]
            .map(|layout| (layout, l.messages.output_layout(layout))),
            move |layout| edit(RouteEdit::Layout(layout)),
        );
        let follows = radio_group(
            "mix-follow",
            move || route.get().volume_follow,
            [
                (VolumeFollow::Ignore, t!(l, "follow-ignore")),
                (VolumeFollow::Mute, t!(l, "follow-mute")),
                (VolumeFollow::MuteAndVolume, t!(l, "follow-mute-and-volume")),
            ],
            move |follow| edit(RouteEdit::Follow(follow)),
        );
        let lfe = move || route.get().lfe_gain_db.is_some();
        let limiter = move || route.get().limiter.enabled;
        let control = |id: &'static str, label: String, control: MixControl| {
            let name = label.clone();
            let enabled = move || match control {
                MixControl::Center | MixControl::Surround => stereo(),
                MixControl::Lfe => stereo() && lfe(),
                MixControl::Ceiling => limiter(),
                _ => true,
            };
            let label = match control {
                MixControl::Lfe => mix_toggle("mix-lfe-enabled", label, lfe, move |on| {
                    edit(RouteEdit::Lfe(on.then_some(LFE_FOLD_DEFAULT_DB)));
                })
                .disabled(move || !stereo())
                .into_element(),
                MixControl::Ceiling => {
                    mix_toggle("mix-limiter-enabled", label, limiter, move |on| {
                        edit(RouteEdit::Limiter(on));
                    })
                    .into_element()
                }
                _ => text(label)
                    .style_when(
                        move || !enabled(),
                        |s| s.text_color(theme().muted_foreground),
                    )
                    .into_element(),
            };
            control.field(
                id,
                label,
                name,
                move || control.value(route.get()),
                enabled,
                move |value| edit(control.edit(value)),
            )
        };
        let fold_note = t!(l, "fold-note");
        col()
            .gap_3()
            .child(hint(t!(l, "mix-note")))
            .child(dynamic(move || {
                let _ = alert.get();
                untracked(|| self.settings_alert())
            }))
            .child(field_row(text(t!(l, "output-layout")), layouts).items_center())
            .child(control(
                "mix-center",
                t!(l, "center-fold"),
                MixControl::Center,
            ))
            .child(control(
                "mix-surround",
                t!(l, "surround-fold"),
                MixControl::Surround,
            ))
            .child(control("mix-lfe", t!(l, "lfe-fold"), MixControl::Lfe))
            .child(when(move || !stereo(), move || hint(fold_note.clone())))
            .child(control(
                "mix-output",
                t!(l, "output-gain"),
                MixControl::Output,
            ))
            .child(control(
                "mix-ceiling",
                t!(l, "ceiling"),
                MixControl::Ceiling,
            ))
            .child(control(
                "mix-latency",
                t!(l, "latency"),
                MixControl::Latency,
            ))
            .child(field_row(text(t!(l, "endpoint-volume")), follows).items_center())
    }

    pub(super) fn mix_actions(self, endpoint: EndpointId) -> View {
        let l = self.locale();
        let dirty = computed(move || self.state.with(|state| state.settings.dirty));
        let actions = self.settings_actions().child(
            button("mix-defaults", t!(l, "restore-defaults"), Kind::Quiet)
                .disabled(move || {
                    self.state
                        .with(|state| state.settings.route(endpoint) == RouteSettings::default())
                })
                .on_press(move || {
                    self.mix_edit(endpoint, RouteEdit::Reset);
                }),
        );
        row()
            .justify_between()
            .flex_none()
            .mx_6()
            .mt_3()
            .pt_3()
            .border_t_1()
            .border_color(theme().border)
            .child(actions)
            .child(hint(move || {
                if dirty.get() {
                    t!(l, "unsaved")
                } else {
                    t!(l, "saved")
                }
            }))
    }

    fn mix_route(self, endpoint: EndpointId) -> RouteSettings {
        let mut route = self.state.with(|state| state.settings.route(endpoint));
        self.pending.with(|pending| {
            for (_, command) in pending {
                if let Command::EditRoute {
                    endpoint: target,
                    edit,
                } = command
                    && *target == endpoint
                {
                    edit.apply(&mut route);
                }
            }
        });
        route
    }

    fn mix_edit(self, endpoint: EndpointId, edit: RouteEdit) {
        if self.panel.get_untracked() != Some(Panel::Mix)
            || self.selected.get_untracked() != Some(endpoint)
            || !self
                .state
                .with_untracked(|state| state.endpoint(endpoint).is_some())
        {
            return;
        }
        self.send(Command::EditRoute { endpoint, edit });
    }
}
