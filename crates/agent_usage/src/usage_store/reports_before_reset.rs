//! What running Claude sessions tell of a limit after a reset lifted it: a
//! session repeats what it last heard until its next answer, and taking that
//! for news would offer a second reset for a limit that no longer stands.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use agent_toolkit::accounts::Provider;
use chrono::{DateTime, Utc};

use super::{AgentUsageStore, provider_index};
use crate::{
    Outcome, UsageWindow, WindowKind,
    claude_resets::Kind,
    live_claude::{self, SAME_RESET},
    usage_reset_prompt::Confirmed,
    usage_sign_in::SignIn,
};

/// A window as it was told.
#[derive(Clone, Copy)]
struct Told {
    kind: WindowKind,
    used: (u8, bool),
    resets_at: DateTime<Utc>,
}

impl Told {
    fn of(window: &UsageWindow) -> Option<Self> {
        (window.label.is_none()).then_some(())?;
        Some(Self {
            kind: window.kind,
            used: window.used(),
            resets_at: window.resets_at?,
        })
    }

    fn is_same(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.used == other.used
            && (self.resets_at - other.resets_at).abs() <= SAME_RESET
    }
}

/// A window that a reset may have lifted, as it was before that.
pub(super) struct BeforeReset {
    shown: Told,
    /// The server has given other numbers since, so what is shown is from after
    /// the reset even where it is the same.
    is_answered: bool,
    /// What each session last said of it. A session is taken out once it says
    /// something else, which it can only have heard since.
    said: HashMap<PathBuf, Told>,
    heard_since: HashSet<PathBuf>,
}

impl BeforeReset {
    /// Whether `told` is no more than `session` knew before the reset. One not
    /// heard before is taken to have known what was shown.
    fn repeats(&mut self, session: &Path, told: &Told) -> bool {
        if told.kind != self.shown.kind || self.heard_since.contains(session) {
            return false;
        }
        if self.said.get(session).unwrap_or(&self.shown).is_same(told) {
            return true;
        }
        self.said.remove(session);
        self.heard_since.insert(session.to_path_buf());
        false
    }
}

/// Everything here is of use until its window would have reset by itself.
#[derive(Default)]
pub(super) struct ReportsBeforeReset {
    /// The last word of each session, by a folder of its own.
    said: HashMap<PathBuf, Vec<Told>>,
    /// Beside whose reset it was.
    lifted: Vec<(String, BeforeReset)>,
}

impl ReportsBeforeReset {
    pub(super) fn note(&mut self, session: &Path, reported: &[UsageWindow], now: DateTime<Utc>) {
        self.said.retain(|_, told| {
            told.retain(|told| told.resets_at > now);
            !told.is_empty()
        });
        let told: Vec<_> = reported.iter().filter_map(Told::of).collect();
        if !told.is_empty() {
            self.said.insert(session.to_path_buf(), told);
        }
    }

    /// `reported` by `session` without what it repeats from before a reset of
    /// `sign_in`. A weekly window keeps its reset time over one, so what it says
    /// anew is told by the number too.
    pub(super) fn without_lifted(
        &mut self,
        session: &Path,
        mut reported: Vec<UsageWindow>,
        sign_in: Option<&SignIn>,
    ) -> Vec<UsageWindow> {
        let Some(person) = sign_in.and_then(SignIn::person) else {
            return reported;
        };
        reported.retain(|window| {
            let Some(told) = Told::of(window) else {
                return true;
            };
            !self
                .lifted
                .iter_mut()
                .filter(|(whose, _)| whose == person)
                .any(|(_, before)| before.repeats(session, &told))
        });
        reported
    }

    /// Whether `window` is still what was shown before a reset of `person`.
    fn is_from_before(&self, window: &UsageWindow, person: &str) -> bool {
        Told::of(window).is_some_and(|told| {
            self.lifted.iter().any(|(whose, before)| {
                whose == person && !before.is_answered && before.shown.is_same(&told)
            })
        })
    }

    /// Takes note of what the server answered about `person`.
    fn note_answer(&mut self, windows: &[UsageWindow], person: &str) {
        for (whose, before) in &mut self.lifted {
            before.is_answered |= whose == person
                && !windows
                    .iter()
                    .filter_map(Told::of)
                    .any(|told| before.shown.is_same(&told));
        }
    }
}

impl AgentUsageStore {
    /// Whether `window`, as it is on screen, is from before a reset of
    /// `sign_in`, and no session has said the same since.
    fn is_from_before_reset(&self, window: &UsageWindow, sign_in: Option<&SignIn>) -> bool {
        !self.claude_ages.from_report(window)
            && sign_in
                .and_then(SignIn::person)
                .is_some_and(|person| self.reports_before_reset.is_from_before(window, person))
    }

    /// Takes what is news in a report of a session of `sign_in` into `windows`.
    /// One from before a reset gives way to it even where more was used then.
    pub(super) fn merge_reported(
        &self,
        windows: &mut Vec<UsageWindow>,
        reported: &[UsageWindow],
        sign_in: Option<&SignIn>,
    ) -> Vec<WindowKind> {
        windows.retain(|shown| {
            let gives_way = reported.iter().filter_map(Told::of).any(|told| {
                Told::of(shown).is_some_and(|shown| {
                    told.kind == shown.kind
                        && !told.is_same(&shown)
                        && told.resets_at >= shown.resets_at - SAME_RESET
                })
            });
            !(gives_way && self.is_from_before_reset(shown, sign_in))
        });
        live_claude::merge(windows, reported)
    }

    /// The windows on screen that `outcome`, a read of the server for `sign_in`,
    /// is to be settled against: a good one knows more of a reset than those
    /// from before it. Of `during_read`, the kinds a session changed meanwhile,
    /// those the server still says the old number of are taken out.
    pub(super) fn windows_beside(
        &mut self,
        outcome: &Outcome,
        during_read: &mut Vec<WindowKind>,
        sign_in: Option<&SignIn>,
    ) -> Vec<UsageWindow> {
        let mut windows = self.sources[provider_index(Provider::Claude)]
            .windows
            .clone();
        if let Outcome::Windows(reading) = outcome {
            windows.retain(|window| !self.is_from_before_reset(window, sign_in));
            if let Some(person) = sign_in.and_then(SignIn::person) {
                // A tab's number is rounded down: 99 % beside the server's 100 %
                // is no word of a lifted limit, and would end an open reset.
                during_read.retain(|kind| {
                    !reading.windows.iter().any(|window| {
                        window.kind == *kind
                            && self.reports_before_reset.is_from_before(window, person)
                    })
                });
                self.reports_before_reset
                    .note_answer(&reading.windows, person);
            }
        }
        windows
    }

    /// The windows on screen that the reset `confirmed` names would lift.
    pub(super) fn windows_lifted_by(&self, confirmed: &Confirmed) -> Vec<BeforeReset> {
        let lifted: &[WindowKind] = match confirmed.chosen().map(|offer| offer.kind) {
            Some(Kind::Session) => &[WindowKind::Session],
            Some(Kind::Weekly | Kind::Fable) => &[WindowKind::Weekly],
            Some(Kind::Full) => &[WindowKind::Session, WindowKind::Weekly],
            None => &[],
        };
        self.sources[provider_index(Provider::Claude)]
            .windows
            .iter()
            .filter(|window| lifted.contains(&window.kind))
            .filter_map(Told::of)
            .map(|shown| BeforeReset {
                shown,
                is_answered: false,
                said: HashMap::new(),
                heard_since: HashSet::new(),
            })
            .collect()
    }

    /// Takes no repeated word from a session about `windows`, which a reset of
    /// `sign_in` lifted or may have, and leaves what it said to the next read.
    pub(super) fn refuse_reports_of(
        &mut self,
        windows: Vec<BeforeReset>,
        sign_in: &SignIn,
        now: DateTime<Utc>,
    ) {
        let Some(person) = sign_in.person().filter(|_| !windows.is_empty()) else {
            return;
        };
        let ReportsBeforeReset { said, lifted: held } = &mut self.reports_before_reset;
        held.retain(|(whose, before)| {
            before.shown.resets_at > now
                && !(whose == person
                    && windows
                        .iter()
                        .any(|window| window.shown.kind == before.shown.kind))
        });
        held.extend(windows.into_iter().map(|mut window| {
            // As of now, for what came while the reset was on its way may be
            // from before it.
            window.said = said
                .iter()
                .filter_map(|(session, told)| {
                    let told = told.iter().find(|told| told.kind == window.shown.kind)?;
                    Some((session.clone(), *told))
                })
                .collect();
            (person.to_string(), window)
        }));
        let index = provider_index(Provider::Claude);
        if self.signed_in[index].as_ref() == Some(sign_in) {
            self.sources[index].reported_at = None;
            self.claude_reported_in_flight.clear();
            self.claude_ages.clear();
        }
    }
}
