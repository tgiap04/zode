//! Choosing who may open a link, for one being made and for one that exists.

use std::collections::HashSet;

use gpui::{AnyElement, Entity, FocusHandle, Focusable as _, SharedString, Subscription, Task};
use i18n::{t, tr, tr_plural};
use ui::{ToggleButtonGroup, ToggleButtonGroupStyle, ToggleButtonSimple, Tooltip, prelude::*};
use ui_input::InputField;
use util::ResultExt as _;
use zode_account::{Account, PlanLevel, PlanSummary, ShareLimits};
use zode_share::{Audience, MAX_PEOPLE, MAX_TEAMS, Readers, ShareError, Team, read_typed};

use crate::service::Service;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Anyone,
    Chosen,
}

pub(crate) struct AudienceEditor {
    account: Option<Entity<Account>>,
    /// `None` until the plan says what to start from, or somebody chooses.
    choice: Option<Choice>,
    /// Chosen here by hand, which nothing that arrives later may undo.
    by_hand: bool,
    readers: Readers,
    typed: Entity<InputField>,
    /// The usernames being looked up, which have left the box meanwhile.
    looking: Option<(Vec<String>, Task<()>)>,
    problem: Option<SharedString>,
    /// Set for a link that is restricted already. Its list may be emptied, which
    /// leaves it to its owner; any other needs somebody to be for.
    may_be_empty: bool,
    asked_for_plan: bool,
    /// Who was signed in last, to notice somebody else.
    user: Option<SharedString>,
    focus_handle: FocusHandle,
    _account_subscription: Option<Subscription>,
}

impl AudienceEditor {
    /// For a link about to be made, starting from what suits the plan.
    pub(crate) fn for_new_link(
        account: Option<Entity<Account>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::new(account, None, window, cx);
        this._account_subscription = this.account.clone().map(|account| {
            cx.observe_in(&account, window, |this, _, window, cx| {
                this.follow_account(window, cx)
            })
        });
        this.follow_account(window, cx);
        this
    }

    pub(crate) fn for_link(
        account: Option<Entity<Account>>,
        audience: &Audience,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new(account, Some(audience), window, cx)
    }

    fn new(
        account: Option<Entity<Account>>,
        audience: Option<&Audience>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let typed = cx.new(|cx| InputField::new(window, cx, t("Email or @team-username")));
        let (choice, readers) = match audience {
            None => (None, Readers::default()),
            Some(Audience::Anyone) => (Some(Choice::Anyone), Readers::default()),
            Some(Audience::Only(readers)) => (Some(Choice::Chosen), readers.clone()),
        };
        Self {
            account,
            choice,
            by_hand: audience.is_some(),
            readers,
            typed,
            looking: None,
            problem: None,
            may_be_empty: matches!(audience, Some(Audience::Only(_))),
            asked_for_plan: false,
            user: None,
            focus_handle: cx.focus_handle(),
            _account_subscription: None,
        }
    }

    fn follow_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(account) = self.account.clone() else {
            return;
        };
        let user = account.read(cx).status().user().map(|user| user.id.clone());
        let signed_in = user.is_some();
        if let Some(user) = user {
            let user = SharedString::from(user.to_string());
            if self.user.as_ref().is_some_and(|last| *last != user) {
                self.forget_account(window, cx);
            }
            self.user = Some(user);
        }
        if signed_in && !self.by_hand {
            if let Some(plan) = account.read(cx).plan() {
                // A plan read later may restrict the link, and never opens what
                // was shown as restricted: the server refuses it instead.
                if self.choice != Some(Choice::Chosen) {
                    let team = own_team(plan);
                    self.choice = Some(if team.is_some() {
                        Choice::Chosen
                    } else {
                        Choice::Anyone
                    });
                    self.readers.teams.extend(team);
                }
            } else if !self.asked_for_plan {
                self.asked_for_plan = true;
                account.update(cx, |account, cx| account.refresh_plan(cx));
            }
        }
        self.leave_hidden_box(window, cx);
        cx.notify();
    }

    /// Somebody else signed in. The team was the other person's; people who were
    /// chosen stay, and so does having chosen by hand, even with nobody left: the
    /// link is never opened to anyone behind them.
    fn forget_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((handles, _)) = self.looking.take() {
            self.put_back(&handles, window, cx);
        }
        self.readers.teams.clear();
        self.problem = None;
        self.asked_for_plan = false;
        let chosen = self.choice == Some(Choice::Chosen)
            && (self.by_hand
                || !self.readers.is_empty()
                || !self.typed.read(cx).text(cx).trim().is_empty());
        if !chosen {
            self.choice = None;
            self.by_hand = false;
        }
    }

    /// Opened to anyone from somewhere else while this was being edited.
    pub(crate) fn was_opened(&mut self, cx: &mut Context<Self>) {
        self.may_be_empty = false;
        cx.notify();
    }

    /// Keys typed into a box that is no longer drawn reach nothing, Return and
    /// Escape included.
    fn leave_hidden_box(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.choice != Some(Choice::Chosen)
            && self.typed.focus_handle(cx).contains_focused(window, cx)
        {
            window.focus(&self.focus_handle, cx);
        }
    }

    /// The plan is on its way, and with it what to start from.
    pub(crate) fn is_waiting(&self, cx: &App) -> bool {
        self.choice.is_none()
            && self.account.as_ref().is_some_and(|account| {
                let account = account.read(cx);
                account.status().is_signed_in()
                    && account.plan().is_none()
                    && account.is_reading_plan()
            })
    }

    /// The box to type in, while there is one.
    pub(crate) fn typed_box(&self) -> Option<&Entity<InputField>> {
        (self.choice == Some(Choice::Chosen)).then_some(&self.typed)
    }

    /// Return belongs to the box as long as something is typed in it.
    pub(crate) fn wants_return(&self, window: &Window, cx: &App) -> bool {
        self.typed_box().is_some_and(|typed| {
            typed.focus_handle(cx).contains_focused(window, cx)
                && (self.looking.is_some() || !typed.read(cx).text(cx).trim().is_empty())
        })
    }

    /// In words, for where it can no longer be changed.
    pub(crate) fn summary(&self) -> SharedString {
        match self.choice {
            Some(Choice::Chosen) => summary_of(&Audience::Only(self.readers.clone())),
            Some(Choice::Anyone) | None => summary_of(&Audience::Anyone),
        }
    }

    /// The answer, after taking in what is still in the box. `None` when there
    /// is none yet, and why is said in the editor.
    pub(crate) fn settle(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Audience> {
        cx.notify();
        // Acted on, so no longer only a suggestion.
        self.by_hand |= self.choice.is_some();
        match self.choice {
            None => {
                if !self.is_waiting(cx) {
                    self.problem = Some(t("Choose who can open the link first.").into());
                }
                None
            }
            Some(Choice::Anyone) => Some(Audience::Anyone),
            Some(Choice::Chosen) => {
                let settled = self.add_typed(window, cx);
                if settled && self.readers.is_empty() && !self.may_be_empty {
                    self.problem = Some(t("Add at least one person or team.").into());
                } else if settled {
                    return Some(Audience::Only(self.readers.clone()));
                }
                // Back to where it is put right.
                window.focus(&self.typed.focus_handle(cx), cx);
                None
            }
        }
    }

    /// Takes what is in the box. False while any of it is not settled: wrong,
    /// too much, or a team still being looked up.
    pub(crate) fn add_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.looking.is_some() {
            return false;
        }
        cx.notify();
        self.problem = None;
        let typed = read_typed(&self.typed.read(cx).text(cx));
        if typed.emails.is_empty() && typed.handles.is_empty() && typed.rest.is_empty() {
            return true;
        }
        let known: HashSet<&String> = self.readers.emails.iter().collect();
        let emails: Vec<String> = typed
            .emails
            .into_iter()
            .filter(|email| !known.contains(email))
            .collect();
        let handles: Vec<String> = typed
            .handles
            .into_iter()
            .filter(|handle| {
                !self
                    .readers
                    .teams
                    .iter()
                    .any(|team| team.handle.as_ref() == Some(handle))
            })
            .collect();
        if self.readers.emails.len() + emails.len() > MAX_PEOPLE
            || self.readers.teams.len() + handles.len() > MAX_TEAMS
        {
            self.problem = Some(
                tr!(
                    "A link can be for {people} people and {teams} teams at most.",
                    people = MAX_PEOPLE,
                    teams = MAX_TEAMS
                )
                .into(),
            );
            return false;
        }
        self.by_hand = true;
        self.readers.emails.extend(emails);
        self.fill_box(&typed.rest, window, cx);
        let settled = typed.rest.is_empty() && handles.is_empty();
        if !typed.rest.is_empty() {
            self.problem = Some(
                t("What is left in the box is not an email or a @username. Correct it, then add it again.").into(),
            );
        }
        if !handles.is_empty() {
            self.look_up(handles, window, cx);
        }
        settled
    }

    /// Asks which teams these are, so that a name is seen before the link is
    /// theirs to open. The box is free to be typed in meanwhile.
    fn look_up(&mut self, handles: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        let account = self
            .account
            .clone()
            .filter(|account| account.read(cx).status().is_signed_in());
        let Some(account) = account else {
            self.problem = Some(t("Sign in to Zode to add a team.").into());
            self.put_back(&handles, window, cx);
            return;
        };
        let wanted = handles.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let mut found = Vec::new();
            let mut missing = Vec::new();
            let mut problem = None;
            let service = Service::connect(&account, cx).await;
            for handle in handles {
                let looked_up = match &service {
                    Ok(service) => {
                        let (service, handle) = (service.clone(), handle.clone());
                        cx.background_spawn(async move {
                            zode_share::find_team(
                                &service.http_client,
                                &service.api_url,
                                &service.access_token,
                                &handle,
                            )
                            .await
                        })
                        .await
                    }
                    Err(error) => Err(error.clone()),
                };
                match looked_up {
                    Ok(Some(team)) => {
                        found.push(team);
                        continue;
                    }
                    Ok(None) => {
                        problem = Some(tr!(
                            "There is no active team with the username @{handle}.",
                            handle = handle.as_str()
                        ));
                    }
                    // The error's own words are about making a link.
                    Err(ShareError::Unauthorized) => {
                        problem = Some(t("Your session was refused. Sign in again.").to_string())
                    }
                    Err(error) => problem = Some(error.message().shown().to_string()),
                }
                missing.push(handle);
            }
            this.update_in(cx, |this, window, cx| {
                this.looking = None;
                for team in found {
                    if !this.readers.teams.iter().any(|known| known.id == team.id) {
                        this.readers.teams.push(team);
                    }
                }
                if let Some(problem) = problem {
                    this.problem = Some(problem.into());
                    this.put_back(&missing, window, cx);
                }
                cx.notify();
            })
            .log_err();
        });
        self.looking = Some((wanted, task));
    }

    /// Returns usernames to the box, before what has been typed since.
    fn put_back(&self, handles: &[String], window: &mut Window, cx: &mut Context<Self>) {
        let mut words: Vec<String> = handles.iter().map(|handle| format!("@{handle}")).collect();
        let since = self.typed.read(cx).text(cx);
        if !since.trim().is_empty() {
            words.push(since);
        }
        self.fill_box(&words.join(" "), window, cx);
    }

    fn fill_box(&self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.typed.update(cx, |typed, cx| {
            typed.set_text(text, window, cx);
            typed.editor().move_selection_to_end(window, cx);
        });
    }

    fn choose(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        self.by_hand = true;
        self.choice = Some(choice);
        self.problem = None;
        if choice == Choice::Chosen {
            window.focus(&self.typed.focus_handle(cx), cx);
        }
        self.leave_hidden_box(window, cx);
        cx.notify();
    }

    fn remove(&mut self, take_out: impl FnOnce(&mut Readers), cx: &mut Context<Self>) {
        self.by_hand = true;
        self.problem = None;
        take_out(&mut self.readers);
        cx.notify();
    }

    fn limits(&self, cx: &App) -> Option<ShareLimits> {
        self.account.as_ref()?.read(cx).plan()?.limits.share
    }

    fn render_reader(
        &self,
        index: usize,
        label: SharedString,
        take_out: impl Fn(&mut Readers) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        h_flex()
            .max_w_full()
            .gap_1()
            .pl_2()
            .pr_0p5()
            .rounded_sm()
            .border_1()
            .border_color(cx.theme().colors().border)
            .child(
                div()
                    .min_w_0()
                    .child(Label::new(label).size(LabelSize::Small).truncate()),
            )
            .child(
                div()
                    .flex_none()
                    .debug_selector(|| format!("audience-remove-{index}"))
                    .child(
                        IconButton::new(("audience-remove", index), IconName::Close)
                            .icon_size(IconSize::XSmall)
                            .icon_color(Color::Muted)
                            .tooltip(Tooltip::text(t("Remove")))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.remove(|readers| take_out(readers), cx)
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_chosen(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut chips = Vec::new();
        for team in &self.readers.teams {
            let id = team.id.clone();
            let take_out = move |readers: &mut Readers| readers.teams.retain(|team| team.id != id);
            chips.push(self.render_reader(chips.len(), team_label(team), take_out, cx));
        }
        for email in &self.readers.emails {
            let gone = email.clone();
            let take_out = move |readers: &mut Readers| readers.emails.retain(|one| *one != gone);
            chips.push(self.render_reader(chips.len(), email.clone().into(), take_out, cx));
        }
        let note = if self.looking.is_some() {
            t("Looking up the team\u{2026}")
        } else if chips.is_empty() && self.may_be_empty {
            t("Nobody is on the list, so only you can open the link.")
        } else {
            t("They sign in with the address you add. Several can be pasted at once.")
        };
        v_flex()
            .gap_1()
            .when(!chips.is_empty(), |element| {
                element.child(
                    h_flex()
                        .id("audience-readers")
                        .max_h(rems(7.))
                        .overflow_y_scroll()
                        .flex_wrap()
                        .gap_1()
                        .children(chips),
                )
            })
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .debug_selector(|| "audience-box".into())
                            .child(self.typed.clone()),
                    )
                    .child(
                        div().debug_selector(|| "audience-add".into()).child(
                            Button::new("audience-add", t("Add"))
                                .label_size(LabelSize::Small)
                                .style(ButtonStyle::Outlined)
                                .loading(self.looking.is_some())
                                .disabled(self.looking.is_some())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.add_typed(window, cx);
                                })),
                        ),
                    ),
            )
            .child(small(note.into(), Color::Muted))
            .children(
                plan_note(self.limits(cx).as_ref(), &self.readers)
                    .map(|note| small(note, Color::Warning)),
            )
    }
}

impl Render for AudienceEditor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let choices = [
            (Choice::Anyone, t("Anyone with the link")),
            (Choice::Chosen, t("Only people and teams I choose")),
        ]
        .map(|(choice, label)| {
            ToggleButtonSimple::new(
                label,
                cx.listener(move |this, _, window, cx| this.choose(choice, window, cx)),
            )
        });
        let selected = match self.choice {
            Some(Choice::Anyone) => 0,
            Some(Choice::Chosen) => 1,
            // Past the end: neither.
            None => 2,
        };
        v_flex()
            .track_focus(&self.focus_handle)
            .gap_1()
            .child(Label::new(t("Who can open it")).size(LabelSize::Small))
            .child(
                div().debug_selector(|| "audience-choice".into()).child(
                    ToggleButtonGroup::single_row("audience-choice", choices)
                        .style(ToggleButtonGroupStyle::Outlined)
                        .selected_index(selected),
                ),
            )
            .when(self.is_waiting(cx), |element| {
                element.child(small(t("Reading your plan\u{2026}").into(), Color::Muted))
            })
            .when(self.choice == Some(Choice::Chosen), |element| {
                element.child(self.render_chosen(cx))
            })
            .children(self.problem.clone().map(|problem| {
                div()
                    .debug_selector(|| "audience-problem".into())
                    .child(small(problem, Color::Error))
            }))
    }
}

fn small(text: SharedString, color: Color) -> Label {
    Label::new(text).size(LabelSize::XSmall).color(color)
}

/// The team a new link starts out for. A plan below Team may still name one
/// that has ended, and a server that does not say whether links can be for
/// teams cannot make them so.
fn own_team(plan: &PlanSummary) -> Option<Team> {
    let covered = matches!(plan.shown_level(), PlanLevel::Team | PlanLevel::Business)
        && plan.limits.share.and_then(|share| share.teams) == Some(true);
    let team = plan.team.as_ref().filter(|_| covered)?;
    Some(Team {
        id: team.id.to_string(),
        handle: team.handle.as_ref().map(ToString::to_string),
        name: Some(team.name.to_string()),
    })
}

fn team_label(team: &Team) -> SharedString {
    match (&team.name, &team.handle) {
        (Some(name), Some(handle)) => format!("{name} (@{handle})").into(),
        (Some(name), None) => name.clone().into(),
        (None, _) => t("A deleted team").into(),
    }
}

/// Who can open a link besides its owner, in a few words.
pub(crate) fn summary_of(audience: &Audience) -> SharedString {
    let readers = match audience {
        Audience::Anyone => return t("Anyone with the link").into(),
        Audience::Only(readers) if readers.is_empty() => return t("Only you").into(),
        Audience::Only(readers) => readers,
    };
    let mut parts = Vec::new();
    if !readers.emails.is_empty() {
        parts.push(tr_plural!(
            readers.emails.len(),
            "{count} person",
            "{count} people"
        ));
    }
    if !readers.teams.is_empty() {
        parts.push(tr_plural!(
            readers.teams.len(),
            "{count} team",
            "{count} teams"
        ));
    }
    parts.join(", ").into()
}

/// What the plan would answer, before it is asked. Words only, as for every
/// other choice.
fn plan_note(limits: Option<&ShareLimits>, readers: &Readers) -> Option<SharedString> {
    let limits = limits?;
    if limits.people == Some(false) {
        Some(t("Choosing who can open a link needs Pro.").into())
    } else if limits.teams == Some(false) && !readers.teams.is_empty() {
        Some(t("Sharing with a team needs the Team plan.").into())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zode_account::ShareLinkUsage;

    fn team(name: Option<&str>, handle: Option<&str>) -> Team {
        Team {
            id: "t1".into(),
            name: name.map(Into::into),
            handle: handle.map(Into::into),
        }
    }

    fn readers(emails: usize, teams: usize) -> Readers {
        Readers {
            emails: (0..emails).map(|index| format!("{index}@x.vn")).collect(),
            teams: vec![team(Some("Core"), Some("core")); teams],
        }
    }

    #[test]
    fn nobody_is_never_called_anybody() {
        assert_eq!(summary_of(&Audience::Anyone), "Anyone with the link");
        for (emails, teams, words) in [
            (0, 0, "Only you"),
            (1, 0, "1 person"),
            (3, 1, "3 people, 1 team"),
            (0, 2, "2 teams"),
        ] {
            assert_eq!(summary_of(&Audience::Only(readers(emails, teams))), words);
        }
    }

    #[test]
    fn a_team_is_named_with_what_tells_it_from_another() {
        assert_eq!(
            team_label(&team(Some("Core"), Some("core"))),
            "Core (@core)"
        );
        assert_eq!(team_label(&team(Some("Core"), None)), "Core");
        assert_eq!(team_label(&team(None, None)), "A deleted team");
    }

    #[test]
    fn only_what_the_plan_says_it_lacks_is_noted() {
        let limits = |people, teams| ShareLimits {
            active_links: ShareLinkUsage { used: 0, max: None },
            max_expiry_days: None,
            max_bytes: None,
            password: true,
            people,
            teams,
        };
        let note = |people, teams, of: &Readers| plan_note(Some(&limits(people, teams)), of);
        assert_eq!(plan_note(None, &readers(1, 1)), None);
        assert_eq!(note(None, None, &readers(1, 1)), None);
        assert_eq!(note(Some(true), Some(false), &readers(1, 0)), None);
        assert!(
            note(Some(true), Some(false), &readers(1, 1)).is_some_and(|note| note.contains("Team"))
        );
        assert!(
            note(Some(false), Some(false), &readers(0, 0)).is_some_and(|note| note.contains("Pro"))
        );
    }
}
