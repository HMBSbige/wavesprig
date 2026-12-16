use std::collections::BTreeSet;

use wavesprig_core::App;

use crate::snapshot::{Session, SessionState};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Candidates {
    Any,
    /// 候选只减不增；空集表示观察与前提矛盾，按未知处理。
    Among {
        apps: BTreeSet<App>,
        unidentified: bool,
    },
}

impl Candidates {
    pub fn sole(&self) -> Option<&App> {
        match self {
            Self::Among {
                apps,
                unidentified: false,
            } if apps.len() == 1 => apps.first(),
            _ => None,
        }
    }

    pub fn is_contradicted(&self) -> bool {
        matches!(self, Self::Among { apps, unidentified: false } if apps.is_empty())
    }

    pub fn contains(&self, app: &App) -> bool {
        match self {
            Self::Any => true,
            Self::Among { apps, .. } => apps.contains(app),
        }
    }

    pub(crate) fn count(&self) -> Option<usize> {
        match self {
            Self::Any => None,
            Self::Among { apps, unidentified } => Some(apps.len() + usize::from(*unidentified)),
        }
    }

    fn restrict<'a>(&mut self, presences: impl Iterator<Item = &'a Presence> + Clone) -> bool {
        let unidentified_left = presences.clone().any(|p| p.unidentified);
        match self {
            Self::Any => {
                *self = Self::Among {
                    apps: presences.flat_map(|p| p.apps.iter().cloned()).collect(),
                    unidentified: unidentified_left,
                };
                true
            }
            Self::Among { apps, unidentified } => {
                let before = (apps.len(), *unidentified);
                apps.retain(|app| presences.clone().any(|p| p.apps.contains(app)));
                *unidentified &= unidentified_left;
                before != (apps.len(), *unidentified)
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct Presence {
    apps: BTreeSet<App>,
    unidentified: bool,
}

impl Presence {
    pub(crate) fn of(sessions: &[Session], include: impl Fn(SessionState) -> bool) -> Self {
        let mut presence = Self::default();
        for session in sessions.iter().filter(|s| include(s.state)) {
            match &session.app {
                Some(app) => _ = presence.apps.insert(app.clone()),
                None => presence.unidentified = true,
            }
        }
        presence
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attribution {
    pub(crate) candidates: Candidates,
    pub(crate) guess: Option<App>,
    pub(crate) confirmed: Option<App>,
    pub(crate) started: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status<'a> {
    Confirmed { app: &'a App, by: ConfirmedBy },
    Guessed(&'a App),
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmedBy {
    User,
    Exclusion,
    Start,
}

impl Attribution {
    pub(crate) const fn new() -> Self {
        Self {
            candidates: Candidates::Any,
            guess: None,
            confirmed: None,
            started: false,
        }
    }

    pub fn candidates(&self) -> &Candidates {
        &self.candidates
    }

    pub fn guess(&self) -> Option<&App> {
        self.guess.as_ref()
    }

    pub fn user_confirmed(&self) -> Option<&App> {
        self.confirmed.as_ref()
    }

    pub fn status(&self) -> Status<'_> {
        if let Some(app) = &self.confirmed {
            Status::Confirmed {
                app,
                by: ConfirmedBy::User,
            }
        } else if let Some(app) = self.candidates.sole() {
            Status::Confirmed {
                app,
                by: if self.started {
                    ConfirmedBy::Start
                } else {
                    ConfirmedBy::Exclusion
                },
            }
        } else if let Some(app) = &self.guess {
            Status::Guessed(app)
        } else {
            Status::Unknown
        }
    }

    // 同一组快照取并集，再与当前候选取交集。
    pub(crate) fn restrict<'a>(
        &mut self,
        presences: impl Iterator<Item = &'a Presence> + Clone,
    ) -> bool {
        let changed = self.candidates.restrict(presences);
        if self
            .guess
            .as_ref()
            .is_some_and(|g| !self.candidates.contains(g))
        {
            self.guess = None;
        }
        changed
    }

    // 推测不能排除竞争来源；候选矛盾时，只有用户确认能限制归属。
    pub(crate) fn may_belong_to(&self, owner: Option<&App>) -> bool {
        if let Some(confirmed) = &self.confirmed {
            return owner == Some(confirmed);
        }
        match &self.candidates {
            Candidates::Among { apps, unidentified } if !self.candidates.is_contradicted() => {
                owner.map_or(*unidentified, |app| apps.contains(app))
            }
            _ => true,
        }
    }

    pub(crate) fn start_with(&mut self, app: App) -> bool {
        if !self.candidates.contains(&app) || self.candidates.sole() == Some(&app) {
            return false;
        }
        self.candidates = Candidates::Among {
            apps: BTreeSet::from([app]),
            unidentified: false,
        };
        self.started = true;
        self.guess = None;
        true
    }
}

#[cfg(test)]
mod tests {
    use wavesprig_core::AppName;

    use super::*;

    fn app(name: &str) -> App {
        App::Process(AppName::new(name).unwrap())
    }

    #[test]
    fn start_evidence_narrows_but_never_revives_an_excluded_app() {
        let (a, b) = (app("a.exe"), app("b.exe"));
        let mut attribution = Attribution::new();
        assert!(attribution.start_with(a.clone()));
        assert!(!attribution.start_with(b.clone()));
        assert_eq!(attribution.candidates().sole(), Some(&a));

        let mut excluded = Attribution::new();
        excluded.candidates = Candidates::Among {
            apps: BTreeSet::from([a.clone()]),
            unidentified: false,
        };
        assert!(!excluded.start_with(a.clone()));
        assert_eq!(
            excluded.status(),
            Status::Confirmed {
                app: &a,
                by: ConfirmedBy::Exclusion
            }
        );
        let mut mixed = Attribution::new();
        mixed.candidates = Candidates::Among {
            apps: BTreeSet::from([a.clone(), b.clone()]),
            unidentified: true,
        };
        mixed.guess = Some(b);
        assert!(mixed.start_with(a.clone()));
        assert_eq!(mixed.candidates().sole(), Some(&a));
        assert_eq!(mixed.guess(), None);
    }

    #[test]
    fn only_a_user_confirmation_or_the_candidates_rule_out_an_owner() {
        let (a, b) = (app("a.exe"), app("b.exe"));
        let mut attribution = Attribution::new();
        assert!(attribution.may_belong_to(Some(&a)) && attribution.may_belong_to(None));
        attribution.candidates = Candidates::Among {
            apps: BTreeSet::from([a.clone()]),
            unidentified: true,
        };
        attribution.guess = Some(a.clone());
        assert!(attribution.may_belong_to(Some(&a)) && attribution.may_belong_to(None));
        assert!(!attribution.may_belong_to(Some(&b)));
        attribution.candidates = Candidates::Among {
            apps: BTreeSet::new(),
            unidentified: false,
        };
        assert!(attribution.may_belong_to(Some(&b)) && attribution.may_belong_to(None));
        attribution.confirmed = Some(b.clone());
        assert!(attribution.may_belong_to(Some(&b)));
        assert!(!attribution.may_belong_to(Some(&a)) && !attribution.may_belong_to(None));
    }
}
