//! The window that goes from "share this" to a link, and shows it.

use std::sync::Arc;

use gpui::{
    App, AsyncApp, ClipboardItem, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    SharedString, Subscription, Task, WeakEntity,
};
use i18n::{Message, t, tr, tr_message, tr_plural};
use ui::{
    Checkbox, CopyButton, Modal, ModalFooter, ModalHeader, Section, ToggleButtonGroup,
    ToggleButtonGroupStyle, ToggleButtonSimple, ToggleState, prelude::*,
};
use ui_input::InputField;
use util::ResultExt as _;
use util::size::format_file_size;
use workspace::notifications::NotificationId;
use workspace::{DismissDecision, ModalView, Workspace};
use zeroize::Zeroizing;
use zode_account::{Account, AccountStatus, ShareLimits, SignInFailed};
use zode_account_ui::SignInModal;
use zode_share::{Audience, BLOB_OVERHEAD, SealedShare, ShareError, ShareLink, ShareOptions};

use crate::audience_editor::{AudienceEditor, summary_of};
use crate::service::Service;
use crate::uploads_under_way::UploadUnderWay;
use crate::{
    Expiry, ShareContent, SharedLinksModal, expiry_note, links_left, links_notice, longest_note,
    password_note, size_note,
};

/// A link that was made. Its address holds the key, which nobody can give out
/// again, so it has no `Debug`.
struct MadeLink {
    url: SharedString,
    terms: Terms,
}

/// What opening the link takes, to say so once it is made.
#[derive(Clone)]
struct Terms {
    audience: Audience,
    protected: bool,
}

/// Asks how a link should behave, then makes it and shows it. No choice here is limited by
/// the plan: the server answers each request, and its refusal is shown.
///
/// Holds a password and the content to share, so it has no `Debug`.
pub struct ShareLinkModal {
    content: ShareContent,
    workspace: WeakEntity<Workspace>,
    account: Option<Entity<Account>>,
    include_extra: bool,
    expiry: Expiry,
    name: Entity<InputField>,
    password: Entity<InputField>,
    audience: Entity<AudienceEditor>,
    /// The text to encrypt. `None` while it is being built.
    payload: Option<Result<Arc<Zeroizing<Vec<u8>>>, ShareError>>,
    building: Option<Task<()>>,
    /// Set while a link is being made. Dropping it stops the work only until
    /// the upload starts; see [`Self::upload`].
    creating: Option<Task<()>>,
    /// Shown instead of the choices, until the window is closed.
    made: Option<MadeLink>,
    /// The window was closed, so a link that arrives now is not wanted.
    closed: bool,
    refusal: Option<ShareError>,
    sign_in_failure: Option<Message>,
    sign_in: Option<(Entity<SignInModal>, Subscription)>,
    /// The sign-in being waited for was asked for here, so leaving ends it.
    started_sign_in: bool,
    focus_handle: FocusHandle,
    _account_subscriptions: Vec<Subscription>,
    _audience_subscription: Subscription,
}

impl EventEmitter<DismissEvent> for ShareLinkModal {}

impl ModalView for ShareLinkModal {
    /// Every way out of the window ends here. Leaving cancels what has not been
    /// sent yet, and has what has been sent taken back.
    fn on_before_dismiss(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> DismissDecision {
        self.closed = true;
        self.creating = None;
        self.building = None;
        let showing_sign_in = self.sign_in.take().is_some();
        if showing_sign_in
            && self.started_sign_in
            && let Some(account) = &self.account
        {
            account.update(cx, |account, cx| account.cancel_sign_in(cx));
        }
        DismissDecision::Dismiss(true)
    }
}

impl Focusable for ShareLinkModal {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ShareLinkModal {
    /// Opens the window over `workspace`, or gives the one already open what
    /// is to be shared now, keeping what was chosen in it. One that shows a link
    /// already made gives way to a new window, so that no password is carried
    /// over to another link.
    pub fn open(
        workspace: &mut Workspace,
        content: ShareContent,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        if let Some(open) = workspace.active_modal::<Self>(cx) {
            if open.read(cx).made.is_none() {
                open.update(cx, |this, cx| {
                    this.take_focus(window, cx);
                    this.take_content(content, window, cx);
                });
                return;
            }
            workspace.hide_modal(window, cx);
        }
        let handle = cx.weak_entity();
        workspace.toggle_modal(window, cx, move |window, cx| {
            Self::new(content, handle, window, cx)
        });
    }

    fn new(
        content: ShareContent,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| InputField::new(window, cx, t("Name (optional)")));
        let password =
            cx.new(|cx| InputField::new(window, cx, t("Password (optional)")).masked(true));
        let account = Account::global(cx);
        let audience = {
            let account = account.clone();
            cx.new(|cx| AudienceEditor::for_new_link(account, window, cx))
        };
        // Whether a link can be made yet depends on it.
        let audience_subscription = cx.observe(&audience, |_, _, cx| cx.notify());
        let account_subscriptions = account
            .as_ref()
            .map(|account| {
                vec![
                    cx.observe_in(account, window, |this, _, window, cx| {
                        // The code to approve has just arrived: keys go to it now.
                        if let Some((sign_in, _)) = &this.sign_in
                            && this.waiting_for_approval(cx)
                        {
                            window.focus(&sign_in.focus_handle(cx), cx);
                        }
                        if this.signed_in_account(cx).is_some() {
                            this.started_sign_in = false;
                            this.sign_in_failure = None;
                        }
                        cx.notify();
                    }),
                    cx.subscribe_in(
                        account,
                        window,
                        |this, _, event: &SignInFailed, window, cx| {
                            this.started_sign_in = false;
                            if this.sign_in.take().is_some() {
                                this.sign_in_failure = Some(tr_message!(
                                    "sign-in failed: {detail}",
                                    detail = event.0.message()
                                ));
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }
                        },
                    ),
                ]
            })
            .unwrap_or_default();
        let mut this = Self {
            content,
            workspace,
            account,
            include_extra: false,
            expiry: Expiry::DEFAULT,
            name,
            password,
            audience,
            payload: None,
            building: None,
            creating: None,
            made: None,
            closed: false,
            refusal: None,
            sign_in_failure: None,
            sign_in: None,
            started_sign_in: false,
            focus_handle: cx.focus_handle(),
            _account_subscriptions: account_subscriptions,
            _audience_subscription: audience_subscription,
        };
        this.build_payload(cx);
        this
    }

    /// Bringing the workspace forward hands the keys to whatever is under the
    /// dialog, which would leave Enter and Escape unheard.
    fn take_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.sign_in {
            Some((sign_in, _)) => window.focus(&sign_in.focus_handle(cx), cx),
            None => window.focus(&self.focus_handle, cx),
        }
    }

    /// A link being made keeps what it was made from.
    fn take_content(&mut self, content: ShareContent, window: &mut Window, cx: &mut Context<Self>) {
        if self.creating.is_some() {
            return;
        }
        self.content = content;
        // It goes out only when asked for, and nobody was asked about this one.
        self.include_extra = false;
        // It was given to what was to be shared before.
        self.name.update(cx, |name, cx| name.clear(window, cx));
        self.refusal = None;
        self.build_payload(cx);
    }

    /// Builds what will be sent, so that its size can be said first.
    fn build_payload(&mut self, cx: &mut Context<Self>) {
        self.payload = None;
        let build = self.content.build.clone();
        let include_extra = self.include_extra;
        let built = cx.background_spawn(async move { build(include_extra) });
        self.building = Some(cx.spawn(async move |this, cx| {
            let built = built.await.map(Arc::new);
            this.update(cx, |this, cx| {
                this.payload = Some(built);
                cx.notify();
            })
            .log_err();
        }));
        cx.notify();
    }

    /// Tab: to the next box to type in, or the one before.
    fn switch_box(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.creating.is_some() || self.made.is_some() {
            return;
        }
        let mut boxes = vec![self.name.focus_handle(cx)];
        boxes.extend(
            self.audience
                .read(cx)
                .typed_box()
                .map(|typed| typed.focus_handle(cx)),
        );
        boxes.push(self.password.focus_handle(cx));
        let current = boxes
            .iter()
            .position(|focus| focus.contains_focused(window, cx));
        let next = match (current, forward) {
            (None, _) => 0,
            (Some(current), true) => (current + 1) % boxes.len(),
            (Some(current), false) => (current + boxes.len() - 1) % boxes.len(),
        };
        if let Some(focus) = boxes.get(next) {
            window.focus(focus, cx);
        }
    }

    /// What the window says is left out of the link.
    pub fn notes(&self) -> &[SharedString] {
        &self.content.notes
    }

    /// Why the last attempt made no link.
    pub fn refusal(&self) -> Option<&ShareError> {
        self.refusal.as_ref()
    }

    fn signed_in_account(&self, cx: &App) -> Option<Entity<Account>> {
        self.account
            .clone()
            .filter(|account| account.read(cx).status().is_signed_in())
    }

    fn waiting_for_approval(&self, cx: &App) -> bool {
        self.account.as_ref().is_some_and(|account| {
            matches!(
                account.read(cx).status(),
                AccountStatus::WaitingForApproval { .. }
            )
        })
    }

    fn limits(&self, cx: &App) -> Option<ShareLimits> {
        self.account.as_ref()?.read(cx).plan()?.limits.share
    }

    /// Shows the sign-in inside this window, so that what was chosen here is
    /// still chosen afterwards.
    fn sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(account) = self.account.clone() else {
            return;
        };
        self.sign_in_failure = None;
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

    /// The server refused a session this machine still holds, so it is ended
    /// before a new one is asked for.
    fn sign_in_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(account) = self.signed_in_account(cx) {
            account
                .update(cx, |account, cx| account.sign_out(cx))
                .detach();
        }
        self.refusal = None;
        self.sign_in(window, cx);
    }

    /// Return. In the box of who the link is for, it adds what is typed.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let choosing = self.creating.is_none() && self.made.is_none();
        if choosing && self.audience.read(cx).wants_return(window, cx) {
            self.audience.update(cx, |audience, cx| {
                audience.add_typed(window, cx);
            });
            return;
        }
        self.create(window, cx);
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Enter still comes here once the link is shown, where it must neither
        // make another nor close the only place the link can be read.
        if self.creating.is_some() || self.made.is_some() {
            return;
        }
        let Some(account) = self.signed_in_account(cx) else {
            self.sign_in(window, cx);
            return;
        };
        let Some(Ok(payload)) = self.payload.clone() else {
            return;
        };
        let Some(audience) = self
            .audience
            .update(cx, |audience, cx| audience.settle(window, cx))
        else {
            return;
        };
        self.refusal = None;
        // The choices are shut while the link is made, so keys must not stay in
        // one of them.
        window.focus(&self.focus_handle, cx);
        let kind = self.content.kind;
        let expires_in_days = self.expiry.days();
        let name = self.name.read(cx).text(cx);
        let password = Zeroizing::new(self.password.read(cx).text(cx));
        let terms = Terms {
            audience: audience.clone(),
            protected: !password.is_empty(),
        };

        self.creating = Some(cx.spawn(async move |this, cx| {
            let prepared = async {
                let service = Service::connect(&account, cx).await?;
                let sealed = cx
                    .background_spawn(async move {
                        let options = ShareOptions {
                            name: Some(&name),
                            expires_in_days,
                            password: (!password.is_empty()).then_some(password.as_str()),
                            audience: &audience,
                        };
                        zode_share::seal(kind, &payload, options)
                    })
                    .await?;
                Ok((service, sealed))
            }
            .await;
            // Reached on the thread that closes the window: a window closed by
            // now has dropped this task, and nothing is sent.
            this.update(cx, |this, cx| match prepared {
                Ok((service, sealed)) => this.upload(service, sealed, terms, cx),
                Err(refusal) => this.finish(Err(refusal), terms, cx),
            })
            .log_err();
        }));
        cx.notify();
    }

    /// Sends the upload. Once it has left, the server may hold the link whether
    /// or not anyone waits for the answer, so this runs on its own, holding the
    /// window only weakly: a window that is gone by then has the link deleted.
    fn upload(
        &mut self,
        service: Service,
        share: SealedShare,
        terms: Terms,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        cx.spawn(async move |this, cx| {
            let under_way = UploadUnderWay::note(cx).await;
            // Closed while that was written: nothing has left yet.
            if this.read_with(cx, |this, _| this.closed).unwrap_or(true) {
                under_way.settled().await;
                return;
            }
            let request = service.clone();
            let outcome = cx
                .background_spawn(async move {
                    zode_share::create(
                        &request.http_client,
                        &request.api_url,
                        &request.access_token,
                        &zode_account::web_url(),
                        share,
                    )
                    .await
                })
                .await;
            let mut outcome = Some(outcome);
            // A window already released cannot be updated, which leaves the
            // outcome to be dealt with below, as for a closed one.
            this.update(cx, |this, cx| {
                if !this.closed
                    && let Some(outcome) = outcome.take()
                {
                    this.finish(outcome, terms, cx);
                }
            })
            .ok();
            if let Some(outcome) = outcome {
                take_back(outcome, service, workspace, cx).await;
            }
            under_way.settled().await;
        })
        .detach();
    }

    fn finish(
        &mut self,
        outcome: Result<ShareLink, ShareError>,
        terms: Terms,
        cx: &mut Context<Self>,
    ) {
        self.creating = None;
        // The plan is read again after a refusal by it, and after anything that
        // may have changed how many links there are.
        if matches!(
            outcome,
            Ok(_) | Err(ShareError::PlanLimit(_) | ShareError::MayExist(_))
        ) {
            refresh_plan(self.account.as_ref(), cx);
        }
        match outcome {
            Ok(link) => self.hand_over(link, terms, cx),
            Err(refusal) => {
                self.refusal = Some(refusal);
                cx.notify();
            }
        }
    }

    fn hand_over(&mut self, link: ShareLink, terms: Terms, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(link.url.clone()));
        self.made = Some(MadeLink {
            url: link.url.into(),
            terms,
        });
        cx.notify();
    }

    /// What is shared, how big it is, and how many links there is room for.
    fn facts(&self, size: Option<u64>, limits: Option<&ShareLimits>) -> SharedString {
        let mut facts = self.content.summary.to_string();
        if let Some(size) = size {
            facts.push_str(" · ");
            facts.push_str(&format_file_size(size, false));
        }
        if let Some(left) = links_left(limits) {
            facts.push_str(" · ");
            facts.push_str(&tr_plural!(left, "{count} link left", "{count} links left"));
        }
        facts.into()
    }

    fn render_form(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let creating = self.creating.is_some();
        let limits = self.limits(cx);
        let limits = limits.as_ref();
        let size = match &self.payload {
            Some(Ok(payload)) => Some((payload.len() + BLOB_OVERHEAD) as u64),
            _ => None,
        };

        let expiry_buttons = Expiry::CHOICES.map(|choice| {
            ToggleButtonSimple::new(
                choice.label(),
                cx.listener(move |this, _, _window, cx| {
                    if this.creating.is_none() {
                        this.expiry = choice;
                        cx.notify();
                    }
                }),
            )
        });
        let chosen = Expiry::CHOICES
            .iter()
            .position(|choice| *choice == self.expiry)
            .unwrap_or_default();

        Section::new()
            .child(Label::new(self.facts(size, limits)).size(LabelSize::Small))
            .children(self.content.notes.iter().cloned().map(muted))
            .children(size.and_then(|size| size_note(limits, size)).map(warning))
            .child(div().debug_selector(|| "share-name".into()).map(|element| {
                // As with the password below.
                if creating {
                    let name = self.name.read(cx).text(cx);
                    element.child(
                        muted(if name.trim().is_empty() {
                            t("Without a name").into()
                        } else {
                            name.into()
                        })
                        .truncate(),
                    )
                } else {
                    element.child(self.name.clone())
                }
            }))
            .child(muted(
                t("Only you see the name, in your list of links. It is not encrypted.").into(),
            ))
            .child(
                div()
                    .debug_selector(|| "share-audience".into())
                    .map(|element| {
                        // As with the name above.
                        if creating {
                            element.child(muted(self.audience.read(cx).summary()))
                        } else {
                            element.child(self.audience.clone())
                        }
                    }),
            )
            .children(self.content.extra.clone().map(|extra| {
                div().debug_selector(|| "share-include-extra".into()).child(
                    Checkbox::new("share-include-extra", self.include_extra.into())
                        .label(extra)
                        .label_size(LabelSize::Small)
                        .disabled(creating)
                        .on_click(cx.listener(|this, state: &ToggleState, _window, cx| {
                            this.include_extra = *state == ToggleState::Selected;
                            this.build_payload(cx);
                        })),
                )
            }))
            .child(Label::new(t("Link expires after")).size(LabelSize::Small))
            .child(
                div()
                    .debug_selector(|| "share-expiry".into())
                    .when(creating, |element| element.opacity(0.5))
                    .child(
                        ToggleButtonGroup::single_row("share-expiry", expiry_buttons)
                            .style(ToggleButtonGroupStyle::Outlined)
                            .selected_index(chosen),
                    ),
            )
            .children(expiry_note(limits, self.expiry).map(warning))
            .children(longest_note(limits, self.expiry).map(muted))
            .child(
                div()
                    .debug_selector(|| "share-password".into())
                    .map(|element| {
                        // The box cannot be shut, so it gives way to what it holds.
                        if creating {
                            element.child(muted(if self.password.read(cx).is_empty(cx) {
                                t("Without a password").into()
                            } else {
                                t("With a password").into()
                            }))
                        } else {
                            element.child(self.password.clone())
                        }
                    }),
            )
            .children(password_note(limits).map(muted))
    }

    fn render_made(&self, made: &MadeLink, cx: &App) -> impl IntoElement + use<> {
        let who = summary_of(&made.terms.audience);
        let copied: SharedString = match (&made.terms.audience, made.terms.protected) {
            (Audience::Anyone, true) => {
                t("Share link copied. Opening it also needs the password.").into()
            }
            (Audience::Anyone, false) => {
                t("Share link copied. Anyone who has it can read what you shared.").into()
            }
            (Audience::Only(_), true) => tr!("Share link copied. Only those you chose can open it ({who}): they sign in and enter the password.", who).into(),
            (Audience::Only(_), false) => tr!("Share link copied. Only those you chose can open it ({who}), and they have to sign in.", who).into(),
        };
        let colors = cx.theme().colors();
        Section::new()
            .child(Label::new(copied).size(LabelSize::Small))
            .child(
                h_flex()
                    .debug_selector(|| "share-made-link".into())
                    .w_full()
                    .gap_1()
                    .pl_2()
                    .pr_1()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(colors.border)
                    .bg(colors.editor_background)
                    .child(
                        div().flex_1().min_w_0().child(
                            Label::new(made.url.clone())
                                .size(LabelSize::Small)
                                .buffer_font(cx)
                                .truncate(),
                        ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .debug_selector(|| "share-copy-link".into())
                            .child(
                                CopyButton::new("share-copy-link", made.url.clone())
                                    .tooltip_label(t("Copy Link")),
                            ),
                    ),
            )
            .child(muted(
                t("Keep this link: once this window is closed, Zode cannot show it again.").into(),
            ))
    }

    fn render_made_actions(
        &self,
        made: &MadeLink,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let url = made.url.clone();
        h_flex()
            .gap_1()
            .child(
                div().debug_selector(|| "share-open-link".into()).child(
                    Button::new("share-open-link", t("Open Link"))
                        .on_click(move |_, _window, cx| cx.open_url(&url)),
                ),
            )
            .child(
                div().debug_selector(|| "share-done".into()).child(
                    Button::new("share-done", t("Done"))
                        .style(ButtonStyle::Filled)
                        .on_click(cx.listener(|_, _, _window, cx| cx.emit(DismissEvent))),
                ),
            )
    }

    /// Why there is no link, and where to go about it.
    fn render_refusal(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let refusal = self.refusal().or_else(|| match &self.payload {
            Some(Err(error)) => Some(error),
            _ => None,
        })?;
        let next_step = match refusal {
            ShareError::PlanLimit(limit) => {
                let url = limit.upgrade_url.clone();
                Some(
                    step_button("share-see-plans", t("See Plans"))
                        .on_click(move |_, _window, cx| cx.open_url(&url)),
                )
            }
            ShareError::MayExist(_) => Some(
                // Not a listener: the list takes this window's place, which
                // needs it to be free.
                step_button("share-manage-links", t("Manage Shared Links")).on_click({
                    let workspace = self.workspace.clone();
                    move |_, window, cx| {
                        workspace
                            .update(cx, |workspace, cx| {
                                SharedLinksModal::open(workspace, window, cx)
                            })
                            .log_err();
                    }
                }),
            ),
            ShareError::Unauthorized => Some(
                step_button("share-sign-in-again", t("Sign In Again"))
                    .on_click(cx.listener(|this, _, window, cx| this.sign_in_again(window, cx))),
            ),
            _ => None,
        };
        let shown: SharedString = refusal.message().shown().to_string().into();
        Some(
            v_flex()
                .gap_1()
                .debug_selector(|| "share-refusal".into())
                .child(Label::new(shown).size(LabelSize::Small).color(Color::Error))
                .children(next_step.map(|button| {
                    // As wide as its words, for the test that presses it too.
                    h_flex().child(
                        div()
                            .debug_selector(|| "share-next-step".into())
                            .child(button),
                    )
                })),
        )
    }

    fn render_actions(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let signed_in = self.signed_in_account(cx).is_some();
        let creating = self.creating.is_some();
        let ready = matches!(self.payload, Some(Ok(_))) && !self.audience.read(cx).is_waiting(cx);
        let primary = if signed_in {
            Button::new("share-create", t("Create Link"))
                .loading(creating)
                .disabled(creating || !ready)
        } else {
            Button::new("share-sign-in", t("Sign In"))
        };
        h_flex()
            .gap_1()
            .child(
                Button::new("share-cancel", t("Cancel"))
                    .on_click(cx.listener(|_, _, _window, cx| cx.emit(DismissEvent))),
            )
            .child(
                div().debug_selector(|| "share-primary".into()).child(
                    primary
                        .style(ButtonStyle::Filled)
                        .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
                ),
            )
    }
}

/// A button under a refusal, saying where to go about it.
fn step_button(id: &'static str, label: &'static str) -> Button {
    Button::new(id, label)
        .label_size(LabelSize::Small)
        .style(ButtonStyle::Outlined)
}

fn refresh_plan(account: Option<&Entity<Account>>, cx: &mut App) {
    if let Some(account) = account {
        account.update(cx, |account, cx| account.refresh_plan(cx));
    }
}

/// Takes back an upload nobody is waiting for any more, and says so when a
/// link may be left on the server.
async fn take_back(
    outcome: Result<ShareLink, ShareError>,
    service: Service,
    workspace: WeakEntity<Workspace>,
    cx: &mut AsyncApp,
) {
    // `Some` when a link may be left on the server, with its id when known.
    let left = match outcome {
        Ok(link) => {
            let id = link.id.clone();
            let deleted = cx
                .background_spawn(async move {
                    zode_share::delete(
                        &service.http_client,
                        &service.api_url,
                        &service.access_token,
                        &link.id,
                    )
                    .await
                })
                .await;
            deleted.is_err().then_some(Some(id))
        }
        Err(ShareError::MayExist(_)) => Some(None),
        // Refused before anything was stored.
        Err(_) => return,
    };
    cx.update(|cx| refresh_plan(Account::global(cx).as_ref(), cx));
    let Some(id) = left else {
        return;
    };
    match id {
        Some(id) => log::warn!("a cancelled share link is left live: {id}"),
        None => log::warn!("a cancelled share link may be left live; its id is not known"),
    }
    workspace
        .update(cx, |workspace, cx| {
            struct ShareLinkLeft;
            let toast = links_notice(
                NotificationId::unique::<ShareLinkLeft>(),
                t("A share link you cancelled may still exist. Delete it in Manage Shared Links."),
                cx.weak_entity(),
            );
            workspace.show_toast(toast, cx);
        })
        .log_err();
}

fn muted(text: SharedString) -> Label {
    Label::new(text).size(LabelSize::XSmall).color(Color::Muted)
}

fn warning(text: SharedString) -> Label {
    Label::new(text)
        .size(LabelSize::XSmall)
        .color(Color::Warning)
}

impl Render for ShareLinkModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Only once there is a code to show: asking for one may fail, and then
        // the form is still here to try again from.
        if let Some((sign_in, _)) = &self.sign_in
            && self.waiting_for_approval(cx)
        {
            return div().child(sign_in.clone());
        }

        let signed_out = self.signed_in_account(cx).is_none();
        let sign_in_failure = self
            .sign_in_failure
            .as_ref()
            .map(|failure| SharedString::from(failure.shown().to_string()));

        let (body, actions) = match &self.made {
            Some(made) => (
                self.render_made(made, cx).into_any_element(),
                self.render_made_actions(made, cx).into_any_element(),
            ),
            None => (
                self.render_form(cx).into_any_element(),
                self.render_actions(cx).into_any_element(),
            ),
        };
        let choosing = self.made.is_none();
        div().child(
            div()
                .key_context("ShareLinkModal")
                .track_focus(&self.focus_handle)
                .elevation_3(cx)
                .occlude()
                .w(rems(30.))
                .max_h(rems(40.))
                .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                    this.confirm(window, cx)
                }))
                .on_action(cx.listener(|this, _: &menu::SelectNext, window, cx| {
                    this.switch_box(true, window, cx)
                }))
                .on_action(cx.listener(|this, _: &menu::SelectPrevious, window, cx| {
                    this.switch_box(false, window, cx)
                }))
                .on_action(cx.listener(|_, _: &menu::Cancel, _window, cx| cx.emit(DismissEvent)))
                .child(
                    Modal::new("share-link", None)
                        .header(
                            ModalHeader::new()
                                .child(
                                    Headline::new(t("Share as Link")).size(HeadlineSize::Small),
                                )
                                .description(t(
                                    "It is encrypted on this computer, and Zode's servers cannot read it.",
                                )),
                        )
                        .child(body)
                        .when(choosing, |modal| {
                            modal.child(
                                v_flex()
                                    .px_3()
                                    .gap_1()
                                    .when(signed_out, |element| {
                                        element.child(muted(
                                            t("Sign in to Zode to create a link.").into(),
                                        ))
                                    })
                                    .children(sign_in_failure.map(|failure| {
                                        div()
                                            .debug_selector(|| "share-sign-in-failure".into())
                                            .child(
                                                Label::new(failure)
                                                    .size(LabelSize::Small)
                                                    .color(Color::Error),
                                            )
                                    }))
                                    .children(self.render_refusal(cx)),
                            )
                        })
                        .footer(ModalFooter::new().end_slot(actions)),
                ),
        )
    }
}
