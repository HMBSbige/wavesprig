mod banner;
mod device;
mod mix;
mod monitor;
mod obs;
mod output;
mod overview;
mod panel;
mod recording;
mod recovery;
mod scope;
mod sidebar;
mod theme;
mod update;
mod widgets;

use std::{rc::Rc, sync::Arc};

use nsh_base::theme;
use nsh_core::prelude::*;
use wavesprig_control::{
    CloseState, Command, ControlState, EndpointId, Live, Monitor, MonitorError, Snapshot,
};

use crate::locale::{Language, Locale, t};
use panel::Panel;
use widgets::{col, heading, hint, radio_group, section, wrap};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Device,
    Obs,
    Recovery,
    Settings,
}

#[derive(Clone, Copy)]
pub(crate) struct Workspace {
    pub(super) state: Signal<Arc<ControlState>>,
    live: Signal<Arc<Live>>,
    send: Stored<Box<dyn Fn(u64, Command)>>,
    locale: Signal<Rc<Locale>>,
    selected: Signal<Option<EndpointId>>,
    page: Signal<Page>,
    panel: Signal<Option<Panel>>,
    last_command: Stored<u64>,
    pending: Signal<Vec<(u64, Command)>>,
    record_mix: Signal<bool>,
    record_raw: Signal<bool>,
    pub(super) error: Signal<Option<String>>,
}

impl Workspace {
    pub(crate) fn new(
        snapshot: Snapshot,
        system: Language,
        send: impl Fn(u64, Command) + 'static,
    ) -> Self {
        let state = snapshot.state;
        Self {
            selected: signal(initial_device(&state)),
            last_command: stored(state.applied_command),
            pending: signal_with(Vec::new(), SignalEquals::Never),
            locale: signal_with(
                Rc::new(Locale::new(language(&state), system)),
                SignalEquals::Never,
            ),
            state: signal_with(state, SignalEquals::Never),
            live: signal_with(snapshot.live, SignalEquals::Never),
            send: stored(Box::new(send)),
            page: signal(Page::Device),
            panel: signal(None),
            record_mix: signal(true),
            record_raw: signal(false),
            error: signal(None),
        }
    }

    pub(crate) fn locale(self) -> Rc<Locale> {
        self.locale.get()
    }

    pub(crate) fn send(self, command: Command) {
        let sequence = self.last_command.with(|sequence| {
            *sequence += 1;
            *sequence
        });
        // 编辑属于工作区，不随面板、语言或设备切换丢失；回执到达后只认控制器快照。
        if matches!(
            command,
            Command::EditRoute { .. }
                | Command::SetCaptureMode(_)
                | Command::SetAcceptGuesses(_)
                | Command::SelectApp { .. }
                | Command::SelectStream { .. }
                | Command::SetAutoUpdateCheck(_)
                | Command::SetLanguage(_)
        ) {
            self.pending
                .update(|edits| edits.push((sequence, command.clone())));
        }
        self.send.with(|send| send(sequence, command));
    }

    fn latest<T>(self, value: impl Fn(&Command) -> Option<T>) -> Option<T> {
        self.pending
            .with(|edits| edits.iter().rev().find_map(|(_, command)| value(command)))
    }

    pub(crate) fn sync(self, snapshot: Snapshot) {
        let Snapshot { state, live } = snapshot;
        batch(|| {
            if !self.live.with_untracked(|prev| Arc::ptr_eq(prev, &live)) {
                self.live.set(live);
            }
            if self.state.with_untracked(|prev| Arc::ptr_eq(prev, &state)) {
                return;
            }
            if self.pending.with_untracked(|edits| {
                edits
                    .first()
                    .is_some_and(|(sequence, _)| *sequence <= state.applied_command)
            }) {
                self.pending.update(|edits| {
                    edits.retain(|(sequence, _)| *sequence > state.applied_command);
                });
            }
            let locale = self.locale.get_untracked();
            let choice = language(&state);
            if locale.choice() != choice {
                self.locale.set(Rc::new(locale.with_choice(choice)));
            }
            let selected = self.selected.get_untracked();
            if selected.and_then(|id| state.endpoint(id)).is_none() {
                let next = initial_device(&state);
                if selected != next {
                    self.selected.set(next);
                    if self.page.get_untracked() == Page::Device {
                        self.close_panel();
                    }
                }
            }
            self.state.set(state);
        });
    }

    fn navigate(self, page: Page) {
        self.page.set(page);
        self.close_panel();
    }

    fn localized<E: IntoElements>(self, render: impl Fn(&Locale) -> E + 'static) -> AnyElement {
        dynamic(move || {
            let locale = self.locale();
            untracked(|| render(&locale))
        })
    }

    fn settings(self) -> View {
        let choices = std::iter::once(None)
            .chain(Language::ALL.map(Some))
            .map(move |choice| {
                (choice, move || {
                    choice.map_or_else(
                        || t!(self.locale(), "language-system"),
                        |lang| lang.native_name().to_owned(),
                    )
                })
            });
        col()
            .gap_5()
            .child(
                section(move || t!(self.locale(), "language")).child(radio_group(
                    "language",
                    move || {
                        self.latest(|command| match command {
                            Command::SetLanguage(tag) => {
                                Some(tag.as_deref().and_then(Language::from_tag))
                            }
                            _ => None,
                        })
                        .unwrap_or_else(|| self.locale().choice())
                    },
                    choices,
                    move |choice| {
                        self.send(Command::SetLanguage(
                            choice.map(|lang| lang.tag().to_owned()),
                        ));
                    },
                )),
            )
            .child(
                section(move || t!(self.locale(), "local-capture")).child(
                    wrap()
                        .child(self.panel_button(
                            "settings-scope",
                            move || t!(self.locale(), "capture-scope"),
                            Panel::Scope,
                        ))
                        .child(self.panel_button(
                            "settings-recording",
                            move || t!(self.locale(), "recorder"),
                            Panel::Recording,
                        )),
                ),
            )
            .child(self.localized(move |_| self.updates()))
    }

    fn body(self, page: Page, selected: Option<EndpointId>) -> Scroll {
        fn title(label: impl IntoReactive<SharedString>) -> AnyElement {
            text(label)
                .text_size(px(22.))
                .line_height(px(30.))
                .font_weight(FontWeight::SEMIBOLD)
                .into_element()
        }
        let l = self.locale();
        let (header, content) = match page {
            Page::Device => match selected {
                Some(id) => (self.device_header(id).into_element(), self.device(id)),
                None => (
                    title(move || {
                        if self.state.with(|s| s.loading) {
                            t!(self.locale(), "playback-devices")
                        } else {
                            t!(self.locale(), "no-endpoints")
                        }
                    }),
                    view().child(hint(move || {
                        if self.state.with(|s| s.loading) {
                            t!(self.locale(), "loading-endpoints")
                        } else {
                            t!(self.locale(), "empty-hint")
                        }
                    })),
                ),
            },
            Page::Obs => (title(t!(l, "nav-obs")), self.obs()),
            Page::Recovery => (title(t!(l, "nav-recovery")), self.recovery()),
            Page::Settings => (
                title(move || t!(self.locale(), "nav-settings")),
                self.settings(),
            ),
        };
        scroll()
            .key(format!("{page:?}-{selected:?}"))
            .flex_1()
            .min_h_0()
            .child(
                col()
                    .p_6()
                    .gap_4()
                    .child(header)
                    .child(self.localized(move |_| self.banners()))
                    .child(content),
            )
    }

    fn shell(self) -> View {
        let current = computed(move || match self.page.get() {
            Page::Device => (Page::Device, self.selected.get()),
            page => (page, None),
        });
        view()
            .flex_row()
            .size_full()
            .child(self.localized(move |l| self.sidebar(l)))
            .child(
                view()
                    .flex_1()
                    .min_w_0()
                    .child(dynamic(move || {
                        let (page, selected) = current.get();
                        // 语言切换时保留设置页控件及键盘焦点，其他页按新语言构造。
                        if page == Page::Settings {
                            untracked(|| self.body(page, selected)).into_element()
                        } else {
                            self.localized(move |_| self.body(page, selected))
                        }
                    }))
                    .child(
                        when(
                            move || self.state.with(|s| s.is_recording()),
                            move || self.localized(move |_| self.recording_status()),
                        )
                        .otherwise(move || {
                            dynamic(move || {
                                current
                                    .get()
                                    .1
                                    .map(|id| self.localized(move |_| self.recorder(id)))
                            })
                        }),
                    ),
            )
            .child(dynamic(move || {
                self.panel
                    .get()
                    .map(|panel| self.localized(move |_| self.overlay(panel)))
            }))
    }

    pub(crate) fn view(self) -> View {
        on_key("f5", move |_| self.send(Command::Refresh));
        let closing = computed(move || {
            self.state
                .with(|s| matches!(s.close, CloseState::Quit | CloseState::Restart))
        });
        let theme = theme();
        view()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .font_family("Segoe UI Variable Text")
            .text_size(px(14.))
            .line_height(px(20.))
            .child(dynamic(move || {
                if let Some(message) = self.error.get() {
                    return col().p_6().child(heading("WaveSprig")).child(text(message));
                }
                if closing.get() {
                    return col()
                        .p_6()
                        .child(heading("WaveSprig"))
                        .child(text(t!(self.locale(), "closing")));
                }
                untracked(|| self.shell())
            }))
    }
}

fn language(state: &ControlState) -> Option<Language> {
    state.language.as_deref().and_then(Language::from_tag)
}

fn monitor(state: &ControlState, id: EndpointId) -> Option<&Monitor> {
    state
        .monitor
        .as_ref()
        .filter(|m| m.endpoint == id && !matches!(m.error, Some(MonitorError::Start(_))))
}

fn initial_device(snapshot: &ControlState) -> Option<EndpointId> {
    snapshot
        .monitor
        .as_ref()
        .and_then(|m| snapshot.endpoint(m.endpoint))
        .or_else(|| {
            snapshot
                .endpoints
                .iter()
                .find(|e| e.deployment.entry_present())
        })
        .or_else(|| snapshot.endpoints.first())
        .map(|e| e.id)
}
