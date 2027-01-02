//! The window listing the links the account has shared, where they are renamed
//! and deleted, and where who can open one is changed. A full link cannot be shown: only the copy its owner made has
//! the key.

use std::collections::HashSet;

use gpui::{
    AnyElement, App, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, ListAlignment,
    ListSizingBehavior, ListState, PromptButton, PromptLevel, SharedString, Subscription, Task,
    WeakEntity, list,
};
use i18n::{mark, t, tr, tr_plural, translate};
use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, UtcOffset};
use ui::{Callout, Tooltip, prelude::*};
use ui_input::InputField;
use ui_input::manager_parts::{empty, glyph, muted, row};
use util::ResultExt as _;
use util::size::format_file_size;
use workspace::notifications::NotificationId;
use workspace::{DismissDecision, ModalView, Workspace};
use zode_account::{Account, AccountStatus, SignInFailed};
use zode_account_ui::SignInModal;
use zode_share::{Audience, AudienceChange, ShareError, ShareSummary, clean_name};

use crate::audience_editor::{AudienceEditor, summary_of};
use crate::service::Service;
use crate::{links_notice, shared_links_url};

pub struct SharedLinksModal {
    account: Option<Entity<Account>>,
    workspace: WeakEntity<Workspace>,
    signed_in: bool,
    /// `None` until they have been read.
    links: Option<Vec<ShareSummary>>,
    loading: Option<Task<()>>,
    problem: Option<Problem>,
    renaming: Option<Renaming>,
    /// Shown instead of the list.
    choosing: Option<Choosing>,
    deleting: HashSet<String>,
    list: ListState,
    sign_in: Option<(Entity<SignInModal>, Subscription)>,
    /// The sign-in being waited for was asked for here, so leaving ends it.
    started_sign_in: bool,
    focus_handle: FocusHandle,
    _account_subscriptions: Vec<Subscription>,
}

/// What did not work, until something is asked for again.
struct Problem {
    title: &'static str,
    detail: SharedString,
    session_refused: bool,
    /// Where the plans are, when the plan is what refused.
    plans_url: Option<String>,
}

/// The link whose name is being typed.
struct Renaming {
    id: String,
    name: Entity<InputField>,
    saving: bool,
}

/// The link whose readers are being chosen.
struct Choosing {
    id: String,
    /// Who could open it when the editor was filled, which the change is told
    /// from.
    before: Audience,
    editor: Entity<AudienceEditor>,
    saving: bool,
}

impl EventEmitter<DismissEvent> for SharedLinksModal {}

impl ModalView for SharedLinksModal {
    fn on_before_dismiss(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> DismissDecision {
        if self.sign_in.take().is_some()
            && self.started_sign_in
            && let Some(account) = &self.account
        {
            account.update(cx, |account, cx| account.cancel_sign_in(cx));
        }
        DismissDecision::Dismiss(true)
    }
}

impl Focusable for SharedLinksModal {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// How a link stands at `now`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Standing {
    Active,
    Expired,
}

impl Standing {
    fn of(link: &ShareSummary, now: OffsetDateTime) -> Self {
        match link.expires_at.as_deref().and_then(moment) {
            Some(end) if end <= now => Self::Expired,
            _ => Self::Active,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Active => t("Active"),
            Self::Expired => t("Expired"),
        }
    }
}

fn moment(text: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(text, &Rfc3339).ok()
}

/// The day of `text` where this machine is, or a dash when it is no date.
fn day(text: &str) -> String {
    let Some(moment) = moment(text) else {
        return "\u{2014}".into();
    };
    let here = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
    // The plain conversion panics on a date at the very end of the calendar.
    let moment = moment.checked_to_offset(here).unwrap_or(moment);
    time_format::format_date_medium(moment, moment, false)
}

/// What was shared, in words.
fn kind_of(link: &ShareSummary) -> &'static str {
    if link.kind == "query" {
        t("Query result")
    } else {
        t("Shared content")
    }
}

fn title_of(link: &ShareSummary) -> SharedString {
    match &link.name {
        Some(name) => name.clone().into(),
        None => kind_of(link).into(),
    }
}

/// The line under the title.
fn facts_of(link: &ShareSummary) -> SharedString {
    let mut facts = Vec::new();
    if link.name.is_some() {
        facts.push(kind_of(link).to_string());
    }
    facts.push(tr!("created {date}", date = day(&link.created_at)));
    facts.push(match &link.expires_at {
        Some(end) => tr!("expires {date}", date = day(end)),
        None => t("does not expire").to_string(),
    });
    facts.push(format_file_size(link.size, false));
    facts.extend(
        link.audience
            .as_ref()
            .map(|audience| summary_of(audience).to_string()),
    );
    facts.push(tr_plural!(link.views, "{count} view", "{count} views"));
    facts.join(" \u{b7} ").into()
}

impl SharedLinksModal {
    /// Opens the window over `workspace`, or reads the links again when it is
    /// open already.
    pub fn open(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
        if let Some(open) = workspace.active_modal::<Self>(cx) {
            open.update(cx, |this, cx| this.load(window, cx));
            return;
        }
        let handle = cx.weak_entity();
        workspace.toggle_modal(window, cx, move |window, cx| Self::new(handle, window, cx));
    }

    fn new(workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let account = Account::global(cx);
        let account_subscriptions = account
            .as_ref()
            .map(|account| {
                vec![
                    cx.observe_in(account, window, |this, account, window, cx| {
                        // The code to approve has just arrived: keys go to it now.
                        if let Some((sign_in, _)) = &this.sign_in
                            && this.waiting_for_approval(cx)
                        {
                            window.focus(&sign_in.focus_handle(cx), cx);
                        }
                        let signed_in = account.read(cx).status().is_signed_in();
                        if signed_in != this.signed_in {
                            this.signed_in = signed_in;
                            this.start_over(window, cx);
                        }
                        cx.notify();
                    }),
                    cx.subscribe_in(
                        account,
                        window,
                        |this, _, event: &SignInFailed, window, cx| {
                            this.started_sign_in = false;
                            if this.sign_in.take().is_some() {
                                this.problem = Some(Problem {
                                    title: mark("Could not sign in"),
                                    detail: event.0.message().shown().to_string().into(),
                                    session_refused: false,
                                    plans_url: None,
                                });
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }
                        },
                    ),
                ]
            })
            .unwrap_or_default();
        let mut this = Self {
            signed_in: account
                .as_ref()
                .is_some_and(|account| account.read(cx).status().is_signed_in()),
            account,
            workspace,
            links: None,
            loading: None,
            problem: None,
            renaming: None,
            choosing: None,
            deleting: HashSet::new(),
            list: ListState::new(0, ListAlignment::Top, px(400.)),
            sign_in: None,
            started_sign_in: false,
            focus_handle: cx.focus_handle(),
            _account_subscriptions: account_subscriptions,
        };
        this.load(window, cx);
        this
    }

    /// What is listed belongs to whoever was signed in.
    fn start_over(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_renaming(window, cx);
        self.stop_choosing(window, cx);
        self.links = None;
        self.loading = None;
        self.problem = None;
        self.deleting.clear();
        self.list.reset(0);
        if self.signed_in {
            self.started_sign_in = false;
        }
        self.load(window, cx);
    }

    fn waiting_for_approval(&self, cx: &App) -> bool {
        self.account.as_ref().is_some_and(|account| {
            matches!(
                account.read(cx).status(),
                AccountStatus::WaitingForApproval { .. }
            )
        })
    }

    /// Shows the code to approve inside this window, so that the links are
    /// listed once it has been.
    fn sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(account) = self.account.clone() else {
            return;
        };
        self.problem = None;
        if account.read(cx).status().is_signed_in() {
            // The server refused a session this machine still holds.
            account
                .update(cx, |account, cx| account.sign_out(cx))
                .detach();
        }
        if !self.waiting_for_approval(cx) {
            account.update(cx, |account, cx| account.sign_in(cx));
            self.started_sign_in = true;
        }
        let sign_in = cx.new(|cx| SignInModal::new(account, cx));
        let closed = cx.subscribe_in(&sign_in, window, |this, _, _: &DismissEvent, window, cx| {
            this.sign_in = None;
            window.focus(&this.focus_handle, cx);
            cx.notify();
        });
        self.sign_in = Some((sign_in, closed));
        cx.notify();
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        let Some(account) = self.account.clone().filter(|_| self.signed_in) else {
            return;
        };
        self.problem = None;
        self.loading = Some(cx.spawn_in(window, async move |this, cx| {
            let listed = async {
                let service = Service::connect(&account, cx).await?;
                cx.background_spawn(async move {
                    zode_share::list(
                        &service.http_client,
                        &service.api_url,
                        &service.access_token,
                    )
                    .await
                })
                .await
            }
            .await;
            this.update_in(cx, |this, window, cx| {
                this.loading = None;
                match listed {
                    Ok(links) => this.show(links, window, cx),
                    // A change that failed meanwhile matters more than a list
                    // that is still on screen.
                    Err(_) if this.problem.is_some() && this.links.is_some() => {}
                    Err(error) => this.fail(mark("Your links could not be read"), &error),
                }
                cx.notify();
            })
            .log_err();
        }));
    }

    fn show(&mut self, links: Vec<ShareSummary>, window: &mut Window, cx: &mut Context<Self>) {
        // A name being typed for a link that is gone has nowhere to go.
        if let Some(renaming) = &self.renaming
            && !links.iter().any(|link| link.id == renaming.id)
        {
            self.stop_renaming(window, cx);
        }
        if let Some(choosing) = &mut self.choosing {
            match links.iter().find(|link| link.id == choosing.id) {
                None => self.stop_choosing(window, cx),
                // Opened to anyone elsewhere: the whole list has to be sent
                // for the link to be restricted again.
                Some(link) if link.audience == Some(Audience::Anyone) => {
                    choosing.before = Audience::Anyone;
                    choosing
                        .editor
                        .update(cx, |editor, cx| editor.was_opened(cx));
                }
                Some(_) => {}
            }
        }
        let scrolled_to = self.list.logical_scroll_top();
        self.list.reset(links.len());
        self.list.scroll_to(scrolled_to);
        self.links = Some(links);
        self.measure_renamed_row(cx);
    }

    /// The row whose name is being typed is another height than the rest, and
    /// has to stay in the tree when scrolled away, or its keys are lost.
    fn measure_renamed_row(&self, cx: &App) {
        self.list.remeasure();
        if let Some(renaming) = &self.renaming
            && let Some(links) = &self.links
            && let Some(index) = links.iter().position(|link| link.id == renaming.id)
        {
            self.list
                .splice_focusable(index..index + 1, [Some(renaming.name.focus_handle(cx))]);
        }
    }

    /// What did not work last, in English.
    pub fn problem(&self) -> Option<&'static str> {
        self.problem.as_ref().map(|problem| problem.title)
    }

    fn fail(&mut self, title: &'static str, error: &ShareError) {
        let session_refused = *error == ShareError::Unauthorized;
        self.problem = Some(Problem {
            title,
            detail: if session_refused {
                // The error's own words are about making a link.
                t("Your session was refused. Sign in again.").into()
            } else {
                error.message().shown().to_string().into()
            },
            session_refused,
            plans_url: match error {
                ShareError::PlanLimit(limit) => Some(limit.upgrade_url.clone()),
                _ => None,
            },
        });
    }

    fn link_mut(&mut self, id: &str) -> Option<&mut ShareSummary> {
        self.links.as_mut()?.iter_mut().find(|link| link.id == id)
    }

    /// Puts an answered change into the list. A list asked for before the
    /// change was made may not have it, so that one is asked for again.
    fn change(
        &mut self,
        id: &str,
        change: impl FnOnce(&mut ShareSummary),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(link) = self.link_mut(id) {
            change(link);
        }
        if self.loading.is_some() {
            self.load(window, cx);
        }
    }

    /// Takes a deleted link out of the list, which is read again for the same
    /// reason as in [`Self::change`].
    fn drop_link(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(mut links) = self.links.take() {
            links.retain(|link| link.id != id);
            self.show(links, window, cx);
        }
        if self.loading.is_some() {
            self.load(window, cx);
        }
    }

    fn start_renaming(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming.as_ref().is_some_and(|open| open.saving) {
            return;
        }
        let Some(link) = self.link_mut(id) else {
            return;
        };
        let current = link.name.clone().unwrap_or_default();
        let name = cx.new(|cx| InputField::new(window, cx, t("Name")));
        name.update(cx, |name, cx| {
            name.set_text(&current, window, cx);
            name.editor().move_selection_to_end(window, cx);
        });
        window.focus(&name.focus_handle(cx), cx);
        self.renaming = Some(Renaming {
            id: id.to_string(),
            name,
            saving: false,
        });
        self.measure_renamed_row(cx);
        cx.notify();
    }

    fn stop_renaming(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming.take().is_some() {
            // The box that had the keys is gone.
            window.focus(&self.focus_handle, cx);
            self.problem = None;
            self.list.remeasure();
            cx.notify();
        }
    }

    fn save_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(account) = self.account.clone() else {
            return;
        };
        let Some(renaming) = self.renaming.as_mut().filter(|open| !open.saving) else {
            return;
        };
        let id = renaming.id.clone();
        let typed = renaming.name.read(cx).text(cx);
        let wanted = clean_name(&typed);
        if self
            .link_mut(&id)
            .is_none_or(|link| clean_name(link.name.as_deref().unwrap_or_default()) == wanted)
        {
            self.stop_renaming(window, cx);
            return;
        }
        if let Some(renaming) = &mut self.renaming {
            renaming.saving = true;
        }
        self.problem = None;
        window.focus(&self.focus_handle, cx);
        cx.spawn_in(window, async move |this, cx| {
            let renamed = async {
                let service = Service::connect(&account, cx).await?;
                let id = id.clone();
                cx.background_spawn(async move {
                    zode_share::rename(
                        &service.http_client,
                        &service.api_url,
                        &service.access_token,
                        &id,
                        &typed,
                    )
                    .await
                })
                .await
            }
            .await;
            this.update_in(cx, |this, window, cx| {
                // Signed out or gone from the list meanwhile.
                let waiting = this.renaming.as_ref().is_some_and(|open| open.id == id);
                match renamed {
                    Ok(name) => {
                        if waiting {
                            this.stop_renaming(window, cx);
                        }
                        this.change(&id, |link| link.name = name, window, cx);
                    }
                    Err(error) if waiting => {
                        this.fail(mark("The name was not saved"), &error);
                        if let Some(renaming) = &mut this.renaming {
                            renaming.saving = false;
                            window.focus(&renaming.name.focus_handle(cx), cx);
                        }
                    }
                    Err(_) => {}
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn start_choosing(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming.as_ref().is_some_and(|open| open.saving) {
            return;
        }
        let Some(before) = self.link_mut(id).and_then(|link| link.audience.clone()) else {
            return;
        };
        self.stop_renaming(window, cx);
        self.problem = None;
        let account = self.account.clone();
        let editor = cx.new(|cx| AudienceEditor::for_link(account, &before, window, cx));
        match editor.read(cx).typed_box().cloned() {
            Some(typed) => window.focus(&typed.focus_handle(cx), cx),
            None => window.focus(&self.focus_handle, cx),
        }
        self.choosing = Some(Choosing {
            id: id.to_string(),
            before,
            editor,
            saving: false,
        });
        cx.notify();
    }

    fn stop_choosing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.choosing.take().is_some() {
            window.focus(&self.focus_handle, cx);
            self.problem = None;
            self.list.remeasure();
            cx.notify();
        }
    }

    /// Return, for whichever of the two is open.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(choosing) = &self.choosing else {
            self.save_name(window, cx);
            return;
        };
        if choosing.editor.read(cx).wants_return(window, cx) {
            choosing.editor.update(cx, |editor, cx| {
                editor.add_typed(window, cx);
            });
        } else {
            self.save_audience(window, cx);
        }
    }

    fn save_audience(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(choosing) = self.choosing.as_ref().filter(|open| !open.saving) else {
            return;
        };
        let Some(after) = choosing
            .editor
            .update(cx, |editor, cx| editor.settle(window, cx))
        else {
            return;
        };
        let Some(change) = AudienceChange::between(&choosing.before, &after) else {
            self.stop_choosing(window, cx);
            return;
        };
        if after != Audience::Anyone {
            self.send_audience(change, window, cx);
            return;
        }
        let id = choosing.id.clone();
        let answer = window.prompt(
            PromptLevel::Warning,
            t("Let anyone with the link open it?"),
            Some(t("The list of people and teams is erased.")),
            &[
                PromptButton::cancel(t("Cancel")),
                PromptButton::new(t("Let Anyone Open It")),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await.ok() == Some(1) {
                // Fails when the window was closed under the question.
                this.update_in(cx, |this, window, cx| {
                    if this.choosing.as_ref().is_some_and(|open| open.id == id) {
                        this.send_audience(change, window, cx);
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    fn send_audience(
        &mut self,
        change: AudienceChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(account) = self.account.clone() else {
            return;
        };
        let Some(choosing) = self.choosing.as_mut().filter(|open| !open.saving) else {
            return;
        };
        choosing.saving = true;
        let id = choosing.id.clone();
        self.problem = None;
        let workspace = self.workspace.clone();
        window.focus(&self.focus_handle, cx);
        cx.spawn_in(window, async move |this, cx| {
            let changed = async {
                let service = Service::connect(&account, cx).await?;
                let id = id.clone();
                cx.background_spawn(async move {
                    zode_share::change_audience(
                        &service.http_client,
                        &service.api_url,
                        &service.access_token,
                        &id,
                        &change,
                    )
                    .await
                })
                .await
            }
            .await;
            let told = this.update_in(cx, |this, window, cx| {
                // Signed out or gone from the list meanwhile.
                let waiting = this.choosing.as_ref().is_some_and(|open| open.id == id);
                if matches!(changed, Err(ShareError::MayHaveChanged(_))) {
                    // Who can open it is not known until the list is read again,
                    // and the next change has to start from that.
                    if waiting {
                        this.stop_choosing(window, cx);
                    }
                    if let Some(link) = this.link_mut(&id) {
                        link.audience = None;
                    }
                    this.load(window, cx);
                }
                match &changed {
                    Ok(audience) => {
                        let audience = audience.clone();
                        if waiting {
                            this.stop_choosing(window, cx);
                        }
                        this.change(&id, |link| link.audience = Some(audience), window, cx);
                    }
                    Err(error) if waiting => {
                        this.fail(
                            if matches!(error, ShareError::MayHaveChanged(_)) {
                                mark("Who can open the link may have changed")
                            } else {
                                mark("Who can open the link was not changed")
                            },
                            error,
                        );
                        if let Some(choosing) = &mut this.choosing {
                            choosing.saving = false;
                        }
                    }
                    Err(_) => {}
                }
                cx.notify();
                waiting
            });
            if changed.is_ok() || told.unwrap_or(false) {
                return;
            }
            struct ShareAudienceNotChanged;
            let notice = links_notice(
                NotificationId::unique::<ShareAudienceNotChanged>(),
                if matches!(changed, Err(ShareError::MayHaveChanged(_))) {
                    t("Who can open a share link may have changed. Check it in Manage Shared Links.")
                } else {
                    t("Who can open a share link was not changed. Try again in Manage Shared Links.")
                },
                workspace.clone(),
            );
            workspace
                .update(cx, |workspace, cx| workspace.show_toast(notice, cx))
                .log_err();
        })
        .detach();
        cx.notify();
    }

    fn ask_to_delete(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(link) = self.link_mut(id) else {
            return;
        };
        let question = tr!(
            "Delete \"{name}\", created {date}?",
            name = title_of(link),
            date = day(&link.created_at)
        );
        let answer = window.prompt(
            PromptLevel::Warning,
            &question,
            Some(t(
                "Its content is deleted too, and anyone who has the link can no longer open it. This cannot be undone.",
            )),
            // Cancel first, so that Return does not end the link.
            &[
                PromptButton::cancel(t("Cancel")),
                PromptButton::new(t("Delete")),
            ],
            cx,
        );
        let id = id.to_string();
        cx.spawn_in(window, async move |this, cx| {
            if answer.await.ok() == Some(1) {
                // Fails when the window was closed under the question.
                this.update_in(cx, |this, window, cx| this.delete(id, window, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// Runs on its own: closing the window does not take a deletion back, and
    /// one that fails after that is still told.
    fn delete(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(account) = self.account.clone() else {
            return;
        };
        if self.link_mut(&id).is_none() || !self.deleting.insert(id.clone()) {
            return;
        }
        self.problem = None;
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let deleted = async {
                let service = Service::connect(&account, cx).await?;
                let id = id.clone();
                cx.background_spawn(async move {
                    zode_share::delete(
                        &service.http_client,
                        &service.api_url,
                        &service.access_token,
                        &id,
                    )
                    .await
                })
                .await
            }
            .await;
            if deleted.is_ok() {
                account.update(cx, |account, cx| account.refresh_plan(cx));
            }
            // Not listed any more once the window is closed or somebody signed out.
            let listed = this
                .update_in(cx, |this, window, cx| {
                    let listed = this.deleting.remove(&id);
                    if listed {
                        match &deleted {
                            Ok(()) => this.drop_link(&id, window, cx),
                            Err(error) => this.fail(mark("The link was not deleted"), error),
                        }
                        cx.notify();
                    }
                    listed
                })
                .unwrap_or(false);
            if listed || deleted.is_ok() {
                return;
            }
            struct ShareLinkNotDeleted;
            let notice = links_notice(
                NotificationId::unique::<ShareLinkNotDeleted>(),
                t("A share link could not be deleted. Try again in Manage Shared Links."),
                workspace.clone(),
            );
            workspace
                .update(cx, |workspace, cx| workspace.show_toast(notice, cx))
                .log_err();
        })
        .detach();
        cx.notify();
    }

    fn render_link(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(link) = self.links.as_ref().and_then(|links| links.get(index)) else {
            return div().into_any_element();
        };
        let id = link.id.clone();
        let standing = Standing::of(link, OffsetDateTime::now_utc());
        let active = standing == Standing::Active;
        let renaming = self.renaming.as_ref().filter(|renaming| renaming.id == id);

        let title = match renaming {
            Some(renaming) if !renaming.saving => div()
                .debug_selector(|| "shared-link-name".into())
                .child(renaming.name.clone())
                .into_any_element(),
            _ => div()
                .debug_selector(|| format!("shared-link-title-{id}"))
                .child(Label::new(title_of(link)).truncate())
                .into_any_element(),
        };
        let actions = if let Some(renaming) = renaming {
            let saving = renaming.saving;
            h_flex()
                .gap_1()
                .child(
                    Button::new("cancel-name", t("Cancel"))
                        .label_size(LabelSize::Small)
                        .disabled(saving)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.stop_renaming(window, cx)),
                        ),
                )
                .child(
                    Button::new("save-name", t("Save"))
                        .label_size(LabelSize::Small)
                        .style(ButtonStyle::Filled)
                        .loading(saving)
                        .disabled(saving)
                        .on_click(cx.listener(|this, _, window, cx| this.save_name(window, cx))),
                )
                .into_any_element()
        } else {
            let deleting = self.deleting.contains(&id);
            let (rename, delete, readers) = (id.clone(), id.clone(), id.clone());
            let choosable = active && link.audience.is_some();
            h_flex()
                .gap_1()
                .child(
                    div().pr_1().child(
                        Label::new(standing.label())
                            .size(LabelSize::XSmall)
                            .color(if active { Color::Success } else { Color::Muted }),
                    ),
                )
                .when(choosable, |element| {
                    element.child(
                        div().debug_selector(|| format!("audience-{id}")).child(
                            IconButton::new(
                                SharedString::from(format!("audience-{id}")),
                                IconName::Person,
                            )
                            .icon_size(IconSize::Small)
                            .icon_color(Color::Muted)
                            .disabled(deleting)
                            .tooltip(Tooltip::text(t("Who can open it")))
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.start_choosing(&readers, window, cx)
                                },
                            )),
                        ),
                    )
                })
                .when(active, |element| {
                    element.child(
                        div().debug_selector(|| format!("rename-{id}")).child(
                            IconButton::new(
                                SharedString::from(format!("rename-{id}")),
                                IconName::Pencil,
                            )
                            .icon_size(IconSize::Small)
                            .icon_color(Color::Muted)
                            .disabled(deleting)
                            .tooltip(Tooltip::text(t("Rename")))
                            .on_click(cx.listener(
                                move |this, _, window, cx| this.start_renaming(&rename, window, cx),
                            )),
                        ),
                    )
                })
                .child(
                    div().debug_selector(|| format!("delete-{id}")).child(
                        IconButton::new(
                            SharedString::from(format!("delete-{id}")),
                            IconName::Trash,
                        )
                        .icon_size(IconSize::Small)
                        .icon_color(Color::Muted)
                        .loading(deleting)
                        .disabled(deleting)
                        .tooltip(Tooltip::text(t("Delete")))
                        .on_click(cx.listener(
                            move |this, _, window, cx| this.ask_to_delete(&delete, window, cx),
                        )),
                    ),
                )
                .into_any_element()
        };
        div()
            .debug_selector(|| format!("shared-link-{id}"))
            .w_full()
            .when(index > 0, |element| {
                element
                    .border_t_1()
                    .border_color(cx.theme().colors().border_variant)
            })
            .child(row(
                glyph(IconName::Link),
                title,
                Some(facts_of(link)),
                actions,
            ))
            .into_any_element()
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        h_flex()
            .flex_none()
            .items_start()
            .gap_2()
            .pl_4()
            // Clear of the close button the modal layer draws, and level with it.
            .pr_10()
            .pt_1p5()
            .pb_3()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .pt_1p5()
                    .child(Headline::new(t("Shared Links")).size(HeadlineSize::Small))
                    .child(muted(t(
                        "The links you made from Zode, on any computer. A full link cannot be shown again: only the copy you made has its key.",
                    ))),
            )
            .child(
                div()
                    .flex_none()
                    .debug_selector(|| "shared-links-refresh".into())
                    .child(
                        IconButton::new("shared-links-refresh", IconName::RotateCw)
                            .icon_size(IconSize::Small)
                            .icon_color(Color::Muted)
                            .disabled(self.loading.is_some() || !self.signed_in)
                            .tooltip(Tooltip::text(t("Refresh")))
                            .on_click(cx.listener(|this, _, window, cx| this.load(window, cx))),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .debug_selector(|| "shared-links-web".into())
                    .child(
                        IconButton::new("shared-links-web", IconName::ArrowUpRight)
                            .icon_size(IconSize::Small)
                            .icon_color(Color::Muted)
                            .tooltip(Tooltip::text(t("Open on the Web")))
                            .on_click(|_, _window, cx| cx.open_url(&shared_links_url())),
                    ),
            )
    }

    fn sign_in_button(
        &self,
        label: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        h_flex().child(
            div()
                .debug_selector(|| "shared-links-sign-in".into())
                .child(
                    Button::new("shared-links-sign-in", label)
                        .style(ButtonStyle::Filled)
                        .on_click(cx.listener(|this, _, window, cx| this.sign_in(window, cx))),
                ),
        )
    }

    fn render_problem(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let problem = self.problem.as_ref()?;
        Some(
            v_flex()
                .flex_none()
                .gap_2()
                .px_4()
                .py_3()
                .debug_selector(|| "shared-links-problem".into())
                .child(
                    Callout::new()
                        .severity(Severity::Error)
                        .icon(IconName::Warning)
                        .title(translate(problem.title))
                        .description(problem.detail.clone()),
                )
                .children(problem.plans_url.clone().map(|url| {
                    h_flex().child(
                        div().debug_selector(|| "shared-links-plans".into()).child(
                            Button::new("shared-links-plans", t("See Plans"))
                                .label_size(LabelSize::Small)
                                .style(ButtonStyle::Outlined)
                                .on_click(move |_, _window, cx| cx.open_url(&url)),
                        ),
                    )
                }))
                .when(problem.session_refused, |element| {
                    element.child(self.sign_in_button(t("Sign In Again"), cx))
                }),
        )
    }

    fn render_choosing(
        &self,
        choosing: &Choosing,
        links: &[ShareSummary],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let saving = choosing.saving;
        let title = links
            .iter()
            .find(|link| link.id == choosing.id)
            .map(title_of);
        v_flex()
            .debug_selector(|| "shared-link-audience".into())
            .p_4()
            .gap_3()
            .children(title.map(|title| Label::new(title).truncate()))
            .map(|element| {
                // The editor cannot be shut, so it gives way to what it holds.
                if saving {
                    element.child(muted(choosing.editor.read(cx).summary()))
                } else {
                    element.child(choosing.editor.clone())
                }
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_1()
                    .child(
                        Button::new("cancel-audience", t("Cancel"))
                            .label_size(LabelSize::Small)
                            .disabled(saving)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.stop_choosing(window, cx)),
                            ),
                    )
                    .child(
                        div().debug_selector(|| "save-audience".into()).child(
                            Button::new("save-audience", t("Save"))
                                .label_size(LabelSize::Small)
                                .style(ButtonStyle::Filled)
                                .loading(saving)
                                .disabled(saving)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_audience(window, cx)
                                })),
                        ),
                    ),
            )
            .into_any_element()
    }

    fn render_body(&self, cx: &mut Context<Self>) -> AnyElement {
        if !self.signed_in {
            return v_flex()
                .p_4()
                .gap_3()
                .items_center()
                .child(empty(
                    IconName::Link,
                    t("You are signed out"),
                    t("Sign in to Zode to see the links you have shared."),
                    cx,
                ))
                .child(self.sign_in_button(t("Sign In"), cx))
                .into_any_element();
        }
        let Some(links) = &self.links else {
            return div()
                .p_4()
                .when(self.loading.is_some(), |element| {
                    element.child(muted(t("Loading\u{2026}")))
                })
                .into_any_element();
        };
        if let Some(choosing) = &self.choosing {
            return self.render_choosing(choosing, links, cx);
        }
        if links.is_empty() {
            return div()
                .p_4()
                .child(empty(
                    IconName::Link,
                    t("No Shared Links"),
                    t("Share a query result as a link, and it is listed here."),
                    cx,
                ))
                .into_any_element();
        }
        let now = OffsetDateTime::now_utc();
        let ending = links
            .iter()
            .any(|link| link.plan_lapsed && Standing::of(link, now) == Standing::Active);
        v_flex()
            .min_h_0()
            .when(ending, |element| {
                element.child(div().flex_none().px_4().pt_3().child(
                    Callout::new().severity(Severity::Warning).title(t(
                        "Your plan no longer covers some of these links, so they end on the date shown.",
                    )),
                ))
            })
            .child(
                list(
                    self.list.clone(),
                    cx.processor(|this, index, _window, cx| this.render_link(index, cx)),
                )
                .with_sizing_behavior(ListSizingBehavior::Infer)
                .w_full()
                .min_h_0(),
            )
            .into_any_element()
    }
}

impl Render for SharedLinksModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Only once there is a code to show: asking for one may fail.
        if let Some((sign_in, _)) = &self.sign_in
            && self.waiting_for_approval(cx)
        {
            return div().child(sign_in.clone());
        }
        let viewport = window.viewport_size();
        let rem = window.rem_size();
        let window_itself = v_flex()
            .key_context("SharedLinksModal")
            .debug_selector(|| "shared-links".into())
            .track_focus(&self.focus_handle)
            .elevation_3(cx)
            .occlude()
            .overflow_hidden()
            .w((viewport.width * 0.9).min(rems(44.).to_pixels(rem)))
            .max_h((viewport.height * 0.7).min(rems(36.).to_pixels(rem)))
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| this.confirm(window, cx)))
            .on_action(cx.listener(|this, _: &menu::Cancel, window, cx| {
                if this.choosing.as_ref().is_some_and(|open| !open.saving) {
                    this.stop_choosing(window, cx);
                } else if this.renaming.as_ref().is_some_and(|open| !open.saving) {
                    this.stop_renaming(window, cx);
                } else {
                    cx.emit(DismissEvent);
                }
            }))
            .child(self.render_header(cx))
            .children(self.render_problem(cx))
            .child(self.render_body(cx));
        div().child(window_itself)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(expires_at: Option<&str>) -> ShareSummary {
        ShareSummary {
            id: "a".into(),
            name: None,
            kind: "query".into(),
            created_at: "2026-12-31T10:00:00.000Z".into(),
            expires_at: expires_at.map(Into::into),
            size: 2048,
            views: 1,
            revoked: false,
            plan_lapsed: false,
            audience: None,
        }
    }

    #[test]
    fn a_link_has_ended_from_the_moment_of_its_date() {
        let now = moment("2027-01-10T00:00:00.000Z").expect("a date");
        for (expires_at, standing) in [
            (None, Standing::Active),
            (Some("2027-01-10T00:00:00.001Z"), Standing::Active),
            (Some("2027-01-10T00:00:00.000Z"), Standing::Expired),
            // Not a date: better called active than over.
            (Some("soon"), Standing::Active),
        ] {
            assert_eq!(
                Standing::of(&link(expires_at), now),
                standing,
                "{expires_at:?}"
            );
        }
        assert_eq!(day("soon"), "\u{2014}");
    }

    #[test]
    fn what_was_shared_is_said_once() {
        let unnamed = link(None);
        assert_eq!(title_of(&unnamed), "Query result");
        assert!(!facts_of(&unnamed).contains("Query result"));
        let named = ShareSummary {
            name: Some("Q4".into()),
            ..unnamed
        };
        assert_eq!(title_of(&named), "Q4");
        assert!(facts_of(&named).contains("Query result"));
        assert!(facts_of(&named).contains("1 view"));
    }
}
