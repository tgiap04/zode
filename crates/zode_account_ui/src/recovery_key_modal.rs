use std::time::Duration;

use gpui::{
    App, ClipboardItem, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, SharedString,
    Subscription, Task, Window,
};
use i18n::{error_text, t, tr};
use ui::design_metrics::dialog;
use ui::{
    Checkbox, KeyBinding, Modal, ModalFooter, ModalHeader, Section, Severity, Tooltip, brand_tile,
    dialog_banner, dialog_well, prelude::*,
};
use ui_input::{ErasedEditorEvent, InputField};
use util::ResultExt as _;
use workspace::{DismissDecision, ModalView};
use zode_sync::SyncSession;

const COPIED_FEEDBACK: Duration = Duration::from_secs(2);

/// How long the key stays on the clipboard after Copy.
///
/// Long enough to switch to a password manager and paste. A clipboard is read
/// by every other program on the machine and by clipboard history tools, so the
/// key must not be left there for the rest of the session.
const CLIPBOARD_LIFETIME: Duration = Duration::from_secs(60);

/// Why the window is open.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RecoveryKeyMode {
    /// First time on this account: make a key and show it once.
    Create,
    /// Show the key this machine already holds.
    Reveal,
    /// Take the key from another machine.
    Enter,
    /// Replace the key and re-encrypt everything stored under it.
    Rotate,
}

/// The recovery key, shown or taken.
///
/// # Why this window blocks
///
/// This is the only moment the user is told something that cannot be
/// recovered. The server holds ciphertext and no key; if the recovery key is
/// lost, the synced data is gone, and no support request can undo it. That is
/// not a caveat to put in a tooltip — it is the deal, and the window says so
/// and requires an acknowledgement before it will close.
///
/// The alternative, a dismissible notice, reliably produces a user who
/// discovers the terms at the exact moment they can no longer act on them.
pub struct RecoveryKeyModal {
    session: Entity<SyncSession>,
    mode: RecoveryKeyMode,
    phrase: Option<SharedString>,
    /// Reveal is waiting on the keychain. Once it answers, no phrase and no
    /// error means this machine holds no key for this account.
    loading_key: bool,
    input: Entity<InputField>,
    /// Live read of what has been typed, so the window can say whether it is a
    /// well-formed key before the user commits to it.
    typed_state: TypedState,
    acknowledged: bool,
    copied_reset: Option<Task<()>>,
    /// Takes the copied key back off the clipboard when its lifetime is up or
    /// the app quits. Closing the window hands it on rather than cancelling it,
    /// because the key is usually pasted after the window is gone.
    clipboard_expiry: Option<Task<()>>,
    /// Why the last Copy did not reach the clipboard.
    copy_error: Option<SharedString>,
    error: Option<SharedString>,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TypedState {
    Empty,
    /// Not a key yet, but could still become one as more is typed.
    Incomplete,
    Valid,
    Invalid(SharedString),
}

impl EventEmitter<DismissEvent> for RecoveryKeyModal {}
impl ModalView for RecoveryKeyModal {
    /// Every way out of the window ends here: Escape, a click on the backdrop,
    /// the modal layer closing it. The acknowledgement is asked for in this one
    /// place, so no route skips it.
    fn on_before_dismiss(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> DismissDecision {
        DismissDecision::Dismiss(self.can_close())
    }
}

impl Focusable for RecoveryKeyModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.mode == RecoveryKeyMode::Enter {
            self.input.focus_handle(cx)
        } else {
            self.focus_handle.clone()
        }
    }
}

impl RecoveryKeyModal {
    pub fn new(
        session: Entity<SyncSession>,
        mode: RecoveryKeyMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputField::new(window, cx, "ZODE-XXXXX-XXXXX-…"));

        let editor = input.read(cx).editor().clone();
        let edited = editor.subscribe(
            Box::new({
                let this = cx.weak_entity();
                move |event, _window, cx| {
                    if event == ErasedEditorEvent::BufferEdited {
                        this.update(cx, |this, cx| {
                            let typed = this.input.read(cx).text(cx);
                            this.typed_state = classify(&typed);
                            this.error = None;
                            cx.notify();
                        })
                        .log_err();
                    }
                }
            }),
            window,
            cx,
        );

        // The window is released by every way of closing it. The key is still on
        // the clipboard then, perhaps on its way into a password manager, so the
        // pending clean-up is let go to run out its own deadline.
        let released = cx.on_release(|this, _cx| {
            if let Some(expiry) = this.clipboard_expiry.take() {
                expiry.detach();
            }
        });

        let mut this = Self {
            session,
            mode,
            phrase: None,
            loading_key: false,
            input,
            typed_state: TypedState::Empty,
            acknowledged: false,
            copied_reset: None,
            clipboard_expiry: None,
            copy_error: None,
            error: None,
            focus_handle: cx.focus_handle(),
            _subscriptions: vec![edited, released],
        };

        this.start(cx);
        this
    }

    /// Does what the mode asks for on opening.
    fn start(&mut self, cx: &mut Context<Self>) {
        let session = self.session.clone();
        match self.mode {
            RecoveryKeyMode::Create => {
                let creating = session.update(cx, |session, cx| session.create_key(cx));
                cx.spawn(async move |this, cx| {
                    let result = creating.await;
                    _ = this.update(cx, |this, cx| {
                        match result {
                            Ok(phrase) => this.phrase = Some(phrase.into()),
                            Err(error) => this.error = Some(format!("{error:#}").into()),
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            // Read from the keychain rather than from what the session
            // happens to hold: nothing else may have loaded it this run.
            RecoveryKeyMode::Reveal => {
                self.loading_key = true;
                let loading = session.update(cx, |session, cx| session.load_key(cx));
                cx.spawn(async move |this, cx| {
                    let loaded = loading.await;
                    _ = this.update(cx, |this, cx| {
                        this.loading_key = false;
                        match loaded {
                            Ok(()) => {
                                this.phrase = this
                                    .session
                                    .read(cx)
                                    .reveal_recovery_key(cx)
                                    .map(Into::into);
                            }
                            Err(error) => {
                                this.error = Some(
                                    tr!(
                                        "The recovery key could not be read: {error}",
                                        error = format!("{:#}", error)
                                    )
                                    .into(),
                                );
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            RecoveryKeyMode::Rotate => {
                let rotating = session.update(cx, |session, cx| session.rotate_key(cx));
                cx.spawn(async move |this, cx| {
                    let result = rotating.await;
                    _ = this.update(cx, |this, cx| {
                        let (phrase, error) =
                            rotation_message(result.map_err(|error| error_text(&error)));
                        this.phrase = phrase;
                        this.error = error;
                        cx.notify();
                    });
                })
                .detach();
            }
            RecoveryKeyMode::Enter => {}
        }
    }

    /// Turns a window that found no key into the one that makes or takes one.
    fn switch_to(&mut self, mode: RecoveryKeyMode, window: &mut Window, cx: &mut Context<Self>) {
        self.mode = mode;
        self.phrase = None;
        self.error = None;
        self.acknowledged = false;
        self.start(cx);
        let focus = self.focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Reveal found nothing to show and nothing went wrong finding it.
    fn has_no_key(&self) -> bool {
        self.mode == RecoveryKeyMode::Reveal
            && !self.loading_key
            && self.phrase.is_none()
            && self.error.is_none()
    }

    fn placeholder(&self) -> &'static str {
        match self.mode {
            RecoveryKeyMode::Reveal if self.loading_key => t("Reading the keychain…"),
            RecoveryKeyMode::Reveal if self.error.is_some() => t("No key to show"),
            RecoveryKeyMode::Reveal => t("No recovery key on this machine"),
            _ => t("Generating…"),
        }
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        let Some(phrase) = self.phrase.clone() else {
            return;
        };
        // The take-back of an earlier copy stays on its schedule: a failed write
        // may have left the clipboard as it was, or (on Windows, which empties
        // it before writing) cleared it, and the take-back only empties a
        // clipboard that still holds the key.
        if let Err(error) =
            cx.write_secret_to_clipboard(ClipboardItem::new_string(phrase.to_string()))
        {
            self.copied_reset = None;
            self.copy_error = Some(
                tr!(
                    "Could not copy the key: {error}",
                    error = format!("{:#}", error)
                )
                .into(),
            );
            cx.notify();
            return;
        }
        self.copy_error = None;
        // Replacing the task cancels the previous one, so copying again restarts
        // the wait instead of letting the first one clear the new copy.
        self.clipboard_expiry = Some(take_back_later(phrase, cx));
        self.copied_reset = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_FEEDBACK).await;
            this.update(cx, |this, cx| {
                this.copied_reset = None;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        match self.mode {
            RecoveryKeyMode::Enter => {
                let typed = self.input.read(cx).text(cx);
                let accepting = self
                    .session
                    .update(cx, |session, cx| session.accept_recovery_key(typed, cx));
                cx.spawn(async move |this, cx| match accepting.await {
                    Ok(()) => _ = this.update(cx, |_, cx| cx.emit(DismissEvent)),
                    Err(error) => {
                        _ = this.update(cx, |this, cx| {
                            this.error = Some(error_text(&error).into());
                            cx.notify();
                        })
                    }
                })
                .detach();
            }
            // Closing is the whole action; the key was already written to the
            // keychain before it was shown.
            RecoveryKeyMode::Create | RecoveryKeyMode::Reveal | RecoveryKeyMode::Rotate => {
                if self.can_close() {
                    cx.emit(DismissEvent);
                }
            }
        }
    }

    fn can_close(&self) -> bool {
        match self.mode {
            // The one gate in the whole feature. See the type comment.
            // Rotation is held to it too: the old key stops working the moment
            // the first artifact is re-encrypted, so this string is the only
            // way back to the data.
            RecoveryKeyMode::Create | RecoveryKeyMode::Rotate => {
                // A key that could not be made is an error on screen and
                // nothing to save, so leaving loses nothing -- and without this
                // the window would have no way out at all.
                let generation_failed = self.phrase.is_none() && self.error.is_some();
                generation_failed || (self.acknowledged && self.phrase.is_some())
            }
            _ => true,
        }
    }

    fn title(&self) -> &'static str {
        match self.mode {
            RecoveryKeyMode::Create => t("Save your recovery key"),
            RecoveryKeyMode::Reveal => t("Your recovery key"),
            RecoveryKeyMode::Enter => t("Enter your recovery key"),
            RecoveryKeyMode::Rotate => t("Your new recovery key"),
        }
    }
}

/// Takes `key` back off the clipboard once its lifetime is up, or when the app
/// quits, whichever comes first.
///
/// The returned task owns the quit observer, so dropping it ends both. It does
/// not borrow the window, which lets it outlive the window it was started by.
fn take_back_later(key: SharedString, cx: &mut Context<RecoveryKeyModal>) -> Task<()> {
    let quit = App::on_app_quit(cx, {
        let key = key.clone();
        move |app| {
            take_back(&key, app);
            std::future::ready(())
        }
    });
    cx.spawn(async move |_this, cx| {
        cx.background_executor().timer(CLIPBOARD_LIFETIME).await;
        cx.update(|app| take_back(&key, app));
        drop(quit);
    })
}

/// Empties the clipboard, but only while it still holds exactly `key`: whatever
/// the user copied since is theirs.
fn take_back(key: &str, cx: &mut App) {
    let holds_the_key = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .is_some_and(|text| text == key);
    if holds_the_key {
        cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
    }
}

/// What the typed text is, as far as it goes.
///
/// Deliberately does NOT rewrite the buffer as the user types. Folding
/// characters underneath a moving cursor fights whoever is typing, and pasting
/// is the common case anyway. The window reports; it does not correct.
fn classify(typed: &str) -> TypedState {
    let significant = typed
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-' && *c != '_')
        .count();
    if significant == 0 {
        return TypedState::Empty;
    }
    match zode_sync::recovery_key::decode(typed) {
        Ok(_) => TypedState::Valid,
        Err(zode_sync::RecoveryKeyError::WrongLength { .. }) => TypedState::Incomplete,
        Err(error) => TypedState::Invalid(format!("{error:#}").into()),
    }
}

impl Render for RecoveryKeyModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let copied = self.copied_reset.is_some();
        let confirm_binding = KeyBinding::for_action_in(&menu::Confirm, &self.focus_handle(cx), cx);

        // `elevation_3` carries the background, border, radius and shadow.
        // Without it the modal is transparent and whatever is behind it reads
        // straight through the middle of the key.
        let shell = div()
            .key_context("RecoveryKeyModal")
            .track_focus(&self.focus_handle)
            .elevation_3(cx)
            .occlude()
            .w(rems_from_px(dialog::KEY_WIDTH))
            .max_h(rems(40.))
            .debug_selector(|| "account-recovery-key-modal".into())
            .on_action(cx.listener(|this, _: &menu::Confirm, _window, cx| this.confirm(cx)))
            .on_action(cx.listener(|this, _: &menu::Cancel, _window, cx| {
                if this.can_close() {
                    cx.emit(DismissEvent);
                }
            }));

        let header = ModalHeader::new()
            .when(self.mode != RecoveryKeyMode::Enter, |header| {
                header.tile(brand_tile(
                    IconName::LockOutlined,
                    px(dialog::KEY_TILE),
                    px(dialog::KEY_TILE_RADIUS),
                    dialog::KEY_TILE_ICON,
                    cx,
                ))
            })
            .child(Headline::new(self.title()).size(HeadlineSize::Small))
            .description(match self.mode {
                RecoveryKeyMode::Enter => t("Type the key from a machine that is already syncing."),
                RecoveryKeyMode::Rotate => {
                    t("Your old key no longer opens anything. Every other machine must be given this one.")
                }
                _ => t("Zode cannot recover this for you. Nobody can."),
            });

        let modal = Modal::new("account-recovery-key", None).header(header);
        let modal = match self.mode {
            RecoveryKeyMode::Enter => modal.section(
                Section::new()
                    .child(self.input.clone())
                    .child(match &self.typed_state {
                        TypedState::Empty => {
                            Label::new(t("Separators and capitalisation do not matter."))
                                .size(LabelSize::XSmall)
                                .color(Color::Muted)
                        }
                        TypedState::Incomplete => {
                            Label::new(t("Keep going — a recovery key is 53 characters."))
                                .size(LabelSize::XSmall)
                                .color(Color::Muted)
                        }
                        TypedState::Valid => Label::new(t("That looks like a valid key."))
                            .size(LabelSize::XSmall)
                            .color(Color::Success),
                        TypedState::Invalid(reason) => Label::new(reason.clone())
                            .size(LabelSize::XSmall)
                            .color(Color::Error),
                    }),
            ),
            _ => modal.section(
                Section::new().child(
                    dialog_well(cx)
                        .p(rems_from_px(dialog::KEY_WELL_PADDING))
                        .gap(rems_from_px(dialog::KEY_WELL_GAP))
                        .items_center()
                        .child(match self.phrase.clone() {
                            Some(phrase) => Label::new(phrase)
                                .size(LabelSize::Custom(rems_from_px(dialog::KEY_SIZE)))
                                .buffer_font(cx)
                                .into_any_element(),
                            None => Label::new(self.placeholder())
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .into_any_element(),
                        })
                        .when(self.has_no_key(), |well| {
                            well.child(
                                h_flex()
                                    .gap_1()
                                    .child(
                                        Button::new("recovery-key-enter", t("Enter Recovery Key"))
                                            .style(ButtonStyle::Filled)
                                            .label_size(LabelSize::Small)
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.switch_to(RecoveryKeyMode::Enter, window, cx)
                                            })),
                                    )
                                    .child(
                                        Button::new(
                                            "recovery-key-create",
                                            t("Create Recovery Key"),
                                        )
                                        .style(ButtonStyle::Filled)
                                        .label_size(LabelSize::Small)
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.switch_to(RecoveryKeyMode::Create, window, cx)
                                            }),
                                        ),
                                    ),
                            )
                        })
                        .when(!self.has_no_key(), |well| {
                            well.child(
                                Button::new(
                                    "recovery-key-copy",
                                    if copied { t("Copied") } else { t("Copy") },
                                )
                                .style(ButtonStyle::Filled)
                                .label_size(LabelSize::Small)
                                .color(if copied {
                                    Color::Success
                                } else {
                                    Color::Default
                                })
                                .start_icon(
                                    Icon::new(if copied {
                                        IconName::Check
                                    } else {
                                        IconName::Copy
                                    })
                                    .size(IconSize::Small),
                                )
                                .disabled(self.phrase.is_none())
                                .on_click(cx.listener(|this, _, _window, cx| this.copy(cx))),
                            )
                        }),
                ),
            ),
        };

        let errors = self.error.iter().chain(&self.copy_error).cloned();
        let modal = modal.children(errors.map(|error| {
            Section::new().child(
                dialog_banner(Severity::Error, cx)
                    .items_center()
                    .child(
                        Icon::new(IconName::XCircle)
                            .size(IconSize::XSmall)
                            .color(Color::Error),
                    )
                    .child(Label::new(error).size(LabelSize::Small).color(Color::Error)),
            )
        }));

        let acknowledgement =
            matches!(self.mode, RecoveryKeyMode::Create | RecoveryKeyMode::Rotate).then(|| {
                Checkbox::new("recovery-key-ack", self.acknowledged.into())
                    .label(t("I have saved this key somewhere safe"))
                    .label_size(LabelSize::Small)
                    .disabled(self.phrase.is_none())
                    .on_click(cx.listener(|this, state: &ui::ToggleState, _window, cx| {
                        this.acknowledged = *state == ui::ToggleState::Selected;
                        cx.notify();
                    }))
            });

        let footer = ModalFooter::new()
                .start_slot::<Checkbox>(acknowledgement)
                .end_slot(
                h_flex()
                    .gap_1()
                    .when(self.mode == RecoveryKeyMode::Enter, |element| {
                        element.child(
                            Button::new("recovery-key-cancel", t("Cancel"))
                                .style(ButtonStyle::Filled)
                                .on_click(cx.listener(|_, _, _window, cx| cx.emit(DismissEvent))),
                        )
                    })
                    .child(
                        Button::new(
                            "recovery-key-confirm",
                            match self.mode {
                                RecoveryKeyMode::Enter => t("Use This Key"),
                                _ => t("Done"),
                            },
                        )
                        .style(ButtonStyle::Brand)
                        .key_binding(confirm_binding)
                        .disabled(match self.mode {
                            RecoveryKeyMode::Enter => self.typed_state != TypedState::Valid,
                            _ => !self.can_close(),
                        })
                        .when(
                            matches!(
                                self.mode,
                                RecoveryKeyMode::Create | RecoveryKeyMode::Rotate
                            ),
                            |button| {
                                button.tooltip(Tooltip::text(
                                    t("Tick the box first — this key cannot be shown again after you lose it"),
                                ))
                            },
                        )
                        .on_click(cx.listener(|this, _, _window, cx| this.confirm(cx))),
                    ),
            );

        shell.child(modal.footer(footer))
    }
}

/// What the window shows after a replacement: the key to write down, and
/// what is left to do.
///
/// An interrupted replacement whose new key is already this machine's key
/// shows it, since it is now the only key to the moved data. One that stopped
/// before that shows no key: the current one still opens everything, and the
/// next attempt continues with the same new key.
fn rotation_message(
    result: Result<zode_sync::KeyRotation, impl std::fmt::Display>,
) -> (Option<SharedString>, Option<SharedString>) {
    use zode_sync::KeyRotation;
    match result {
        Ok(KeyRotation::Complete { phrase }) => (Some(phrase.into()), None),
        Ok(KeyRotation::Interrupted {
            phrase,
            adopted: true,
            reason,
        }) => (
            Some(phrase.into()),
            Some(
                tr!("This is now your recovery key: write it down. The replacement is not finished ({reason}). Replace it again to finish; it continues with this same key.", reason)
                .into(),
            ),
        ),
        Ok(KeyRotation::Interrupted {
            adopted: false,
            reason,
            ..
        }) => (
            None,
            Some(
                tr!("Nothing was replaced yet: {reason} Your current recovery key still opens everything. Replace it again to finish.", reason)
                .into(),
            ),
        ),
        Err(error) => (None, Some(format!("{error}").into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use zode_account::{Account, AccountStatus, AccountUser};

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        });
    }

    fn session(cx: &mut TestAppContext) -> Entity<SyncSession> {
        let account = cx.update(|cx| {
            cx.new(|_| {
                Account::for_test(AccountStatus::SignedIn(AccountUser {
                    id: "1".into(),
                    email: "ada@example.com".into(),
                    name: None,
                    avatar_url: None,
                }))
            })
        });
        cx.update(|cx| cx.new(|_| SyncSession::new(account)))
    }

    fn draw(mode: RecoveryKeyMode, cx: &mut TestAppContext) -> Entity<RecoveryKeyModal> {
        init_test(cx);
        let session = session(cx);
        let (modal, cx) =
            cx.add_window_view(|window, cx| RecoveryKeyModal::new(session, mode, window, cx));
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        modal
    }

    /// A keychain holding one entry, or refusing to be read.
    struct FakeKeychain {
        entry: Option<(String, Vec<u8>)>,
        locked: bool,
    }

    impl credentials_provider::CredentialsProvider for FakeKeychain {
        fn read_credentials<'a>(
            &'a self,
            _url: &'a str,
            _cx: &'a gpui::AsyncApp,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = anyhow::Result<Option<(String, Vec<u8>)>>> + 'a>,
        > {
            Box::pin(async move {
                if self.locked {
                    anyhow::bail!("the keychain is locked");
                }
                Ok(self.entry.clone())
            })
        }

        fn write_credentials<'a>(
            &'a self,
            _url: &'a str,
            _username: &'a str,
            _password: &'a [u8],
            _cx: &'a gpui::AsyncApp,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + 'a>> {
            Box::pin(async { Ok(()) })
        }

        fn delete_credentials<'a>(
            &'a self,
            _url: &'a str,
            _cx: &'a gpui::AsyncApp,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + 'a>> {
            Box::pin(async { Ok(()) })
        }
    }

    const FAKE_KEY: [u8; 32] = [0x42; 32];

    /// Opens Reveal on a fresh session, as the account menu does, with the
    /// keychain given. Nothing has loaded the key before it opens.
    fn reveal_with(
        keychain: FakeKeychain,
        cx: &mut TestAppContext,
    ) -> (Entity<RecoveryKeyModal>, &mut gpui::VisualTestContext) {
        init_test(cx);
        let account = cx.update(|cx| {
            cx.new(|_| {
                Account::for_test_with_keychain(
                    AccountStatus::SignedIn(AccountUser {
                        id: "1".into(),
                        email: "ada@example.com".into(),
                        name: None,
                        avatar_url: None,
                    }),
                    std::sync::Arc::new(keychain),
                )
            })
        });
        let session = cx.update(|cx| cx.new(|_| SyncSession::new(account)));
        let (modal, cx) = cx.add_window_view(|window, cx| {
            RecoveryKeyModal::new(session, RecoveryKeyMode::Reveal, window, cx)
        });
        cx.run_until_parked();
        (modal, cx)
    }

    /// The bug: Show Recovery Key read the session before anything had loaded
    /// the key into it, and waited on "Generating…" for ever.
    #[gpui::test]
    fn revealing_reads_the_key_from_the_keychain(cx: &mut TestAppContext) {
        let (modal, cx) = reveal_with(
            FakeKeychain {
                entry: Some(("1".into(), FAKE_KEY.to_vec())),
                locked: false,
            },
            cx,
        );

        modal.read_with(cx, |modal, _| {
            assert_eq!(
                modal.phrase.as_ref().map(|phrase| phrase.to_string()),
                Some(zode_sync::recovery_key::encode(
                    &zode_sync::Dek::from_bytes(FAKE_KEY)
                )),
            );
            assert!(!modal.loading_key);
        });
    }

    #[gpui::test]
    fn revealing_with_no_key_offers_to_make_or_take_one(cx: &mut TestAppContext) {
        let (modal, cx) = reveal_with(
            FakeKeychain {
                entry: None,
                locked: false,
            },
            cx,
        );

        modal.read_with(cx, |modal, _| {
            assert!(modal.has_no_key(), "the window is still waiting");
            assert_eq!(modal.placeholder(), "No recovery key on this machine");
        });

        modal.update_in(cx, |modal, window, cx| {
            modal.switch_to(RecoveryKeyMode::Enter, window, cx)
        });
        modal.read_with(cx, |modal, _| {
            assert!(modal.mode == RecoveryKeyMode::Enter);
            assert!(!modal.has_no_key());
        });
    }

    /// The one keychain entry holds whichever account last saved a key. Another
    /// account's key is never this one's to show.
    #[gpui::test]
    fn revealing_never_shows_another_account_s_key(cx: &mut TestAppContext) {
        let (modal, cx) = reveal_with(
            FakeKeychain {
                entry: Some(("someone-else".into(), FAKE_KEY.to_vec())),
                locked: false,
            },
            cx,
        );

        modal.read_with(cx, |modal, _| {
            assert_eq!(modal.phrase, None);
            assert!(modal.has_no_key());
        });
    }

    #[gpui::test]
    fn a_keychain_that_cannot_be_read_says_so(cx: &mut TestAppContext) {
        let (modal, cx) = reveal_with(
            FakeKeychain {
                entry: None,
                locked: true,
            },
            cx,
        );

        modal.read_with(cx, |modal, _| {
            assert!(!modal.loading_key, "the window is still waiting");
            assert!(
                modal
                    .error
                    .as_ref()
                    .is_some_and(|error| error.contains("locked")),
                "{:?}",
                modal.error
            );
            assert!(
                !modal.has_no_key(),
                "a failed read is not an empty keychain"
            );
        });
    }

    /// A keychain that answers a second after it is asked, so the account can
    /// change while it thinks.
    struct SlowKeychain;

    impl credentials_provider::CredentialsProvider for SlowKeychain {
        fn read_credentials<'a>(
            &'a self,
            _url: &'a str,
            cx: &'a gpui::AsyncApp,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = anyhow::Result<Option<(String, Vec<u8>)>>> + 'a>,
        > {
            Box::pin(async move {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(1))
                    .await;
                Ok(Some(("1".into(), FAKE_KEY.to_vec())))
            })
        }

        fn write_credentials<'a>(
            &'a self,
            _url: &'a str,
            _username: &'a str,
            _password: &'a [u8],
            _cx: &'a gpui::AsyncApp,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + 'a>> {
            Box::pin(async { Ok(()) })
        }

        fn delete_credentials<'a>(
            &'a self,
            _url: &'a str,
            _cx: &'a gpui::AsyncApp,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = anyhow::Result<()>> + 'a>> {
            Box::pin(async { Ok(()) })
        }
    }

    /// Signing in as someone else while the key loads is said, not shown as
    /// "no key on this machine" with an offer to create one.
    #[gpui::test]
    fn an_account_change_during_the_read_is_said(cx: &mut TestAppContext) {
        init_test(cx);
        let account = cx.update(|cx| {
            cx.new(|_| {
                Account::for_test_with_keychain(
                    AccountStatus::SignedIn(AccountUser {
                        id: "1".into(),
                        email: "ada@example.com".into(),
                        name: None,
                        avatar_url: None,
                    }),
                    std::sync::Arc::new(SlowKeychain),
                )
            })
        });
        let session = cx.update(|cx| cx.new(|_| SyncSession::new(account.clone())));
        let (modal, cx) = cx.add_window_view(|window, cx| {
            RecoveryKeyModal::new(session, RecoveryKeyMode::Reveal, window, cx)
        });
        account.update(cx, |account, cx| {
            account.set_status_for_test(
                AccountStatus::SignedIn(AccountUser {
                    id: "2".into(),
                    email: "grace@example.com".into(),
                    name: None,
                    avatar_url: None,
                }),
                cx,
            )
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(2));
        cx.run_until_parked();

        modal.read_with(cx, |modal, _| {
            assert!(
                modal
                    .error
                    .as_ref()
                    .is_some_and(|error| error.contains("account changed")),
                "{:?}",
                modal.error
            );
            assert!(!modal.has_no_key(), "the window offers to create a key");
        });
    }

    #[gpui::test]
    fn the_window_draws_in_every_mode(cx: &mut TestAppContext) {
        draw(RecoveryKeyMode::Reveal, cx);
    }

    #[gpui::test]
    fn the_enter_window_draws(cx: &mut TestAppContext) {
        draw(RecoveryKeyMode::Enter, cx);
    }

    /// The window is the design's 500px, at the design's 16px UI size.
    #[gpui::test]
    fn the_window_is_500_wide(cx: &mut TestAppContext) {
        init_test(cx);
        crate::test_support::use_design_ui_size(cx);
        let session = session(cx);
        let (_modal, cx) = cx.add_window_view(|window, cx| {
            RecoveryKeyModal::new(session, RecoveryKeyMode::Reveal, window, cx)
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        let bounds = cx
            .debug_bounds("account-recovery-key-modal")
            .expect("the modal must be drawn");
        assert_eq!(bounds.size.width, px(500.));
    }

    /// The verdict under the field follows what is typed, which is wired through
    /// the field's own edit event rather than through the editor the window used
    /// to own.
    #[gpui::test]
    fn typing_into_the_field_updates_the_verdict(cx: &mut TestAppContext) {
        init_test(cx);
        let session = session(cx);
        let (modal, cx) = cx.add_window_view(|window, cx| {
            RecoveryKeyModal::new(session, RecoveryKeyMode::Enter, window, cx)
        });
        let valid = zode_sync::recovery_key::encode(&zode_sync::Dek::from_bytes([0x42; 32]));

        let type_into_field = |text: &str, cx: &mut gpui::VisualTestContext| {
            modal.update_in(cx, |modal, window, cx| {
                modal
                    .input
                    .update(cx, |field, cx| field.set_text(text, window, cx));
            });
            cx.run_until_parked();
        };

        type_into_field(&valid, cx);
        modal.read_with(cx, |modal, _| {
            assert_eq!(modal.typed_state, TypedState::Valid)
        });

        type_into_field("ZODE-ABC", cx);
        modal.read_with(cx, |modal, _| {
            assert_eq!(modal.typed_state, TypedState::Incomplete)
        });

        type_into_field("", cx);
        modal.read_with(cx, |modal, _| {
            assert_eq!(modal.typed_state, TypedState::Empty)
        });
    }

    /// The one gate in the feature: a user who has not said they saved the key
    /// cannot dismiss the window that showed it.
    #[gpui::test]
    fn creating_a_key_cannot_be_dismissed_before_it_is_acknowledged(cx: &mut TestAppContext) {
        let modal = draw(RecoveryKeyMode::Create, cx);

        modal.update(cx, |modal, _| {
            assert!(
                modal.phrase.is_some(),
                "creating must produce a key to show"
            );
            assert!(
                !modal.can_close(),
                "an unacknowledged key must keep the window open"
            );
        });

        modal.update(cx, |modal, _| {
            modal.acknowledged = true;
            assert!(modal.can_close(), "acknowledging must release the window");
        });

        modal.update(cx, |modal, _| {
            // Acknowledging something that was never shown must not count —
            // otherwise a failed generation produces a user who confirmed they
            // saved a key that does not exist.
            modal.phrase = None;
            assert!(!modal.can_close(), "there must be a key to have saved");
        });
    }

    /// The window exists to protect a key. When there is none, because making it
    /// failed, there is nothing to protect, and a window that cannot be left is
    /// worse than one that can.
    #[gpui::test]
    fn a_key_that_could_not_be_made_does_not_trap_the_user(cx: &mut TestAppContext) {
        let (layer, cx) = modal_layer_showing(RecoveryKeyMode::Create, cx);
        layer
            .read_with(cx, |layer, _| layer.active_modal::<RecoveryKeyModal>())
            .expect("the modal is open")
            .update(cx, |modal, _| {
                modal.phrase = None;
                modal.error = Some("the keychain is locked".into());
            });

        let closed = layer.update_in(cx, |layer, window, cx| layer.hide_modal(window, cx));

        assert!(closed, "the failure left the window with no way out");
    }

    /// Typed input is classified as the user goes, so a mistyped key is caught
    /// before it is submitted rather than surfacing later as an
    /// indistinguishable decryption failure.
    #[gpui::test]
    fn typed_input_is_classified_as_it_is_entered(cx: &mut TestAppContext) {
        init_test(cx);
        let dek = zode_sync::Dek::from_bytes([0x42; 32]);
        let valid = zode_sync::recovery_key::encode(&dek);

        assert_eq!(classify(""), TypedState::Empty);
        assert_eq!(classify("ZODE-ABC"), TypedState::Incomplete);
        assert_eq!(classify(&valid), TypedState::Valid);

        // One character changed: right length, wrong check symbol.
        let mut wrong: Vec<char> = valid.replace('-', "").chars().collect();
        wrong[6] = if wrong[6] == '2' { '3' } else { '2' };
        let mistyped: String = wrong.into_iter().collect();
        assert!(
            matches!(classify(&mistyped), TypedState::Invalid(_)),
            "{:?}",
            classify(&mistyped)
        );
    }

    fn modal_layer_showing(
        mode: RecoveryKeyMode,
        cx: &mut TestAppContext,
    ) -> (Entity<workspace::ModalLayer>, &mut gpui::VisualTestContext) {
        init_test(cx);
        let session = session(cx);
        let (layer, cx) = cx.add_window_view(|_, _| workspace::ModalLayer::new());
        layer.update_in(cx, |layer, window, cx| {
            layer.toggle_modal(window, cx, |window, cx| {
                RecoveryKeyModal::new(session, mode, window, cx)
            })
        });
        cx.run_until_parked();
        (layer, cx)
    }

    fn acknowledge(layer: &Entity<workspace::ModalLayer>, cx: &mut gpui::VisualTestContext) {
        let modal = layer
            .read_with(cx, |layer, _| layer.active_modal::<RecoveryKeyModal>())
            .expect("the modal is open");
        modal.update(cx, |modal, _| modal.acknowledged = true);
    }

    /// Escape was never the only way out. A click on the backdrop reaches the
    /// modal layer, not the window, so the gate has to be answered where the
    /// layer asks.
    #[gpui::test]
    fn a_click_outside_cannot_dismiss_a_key_that_was_not_acknowledged(cx: &mut TestAppContext) {
        let (layer, cx) = modal_layer_showing(RecoveryKeyMode::Create, cx);

        let closed = layer.update_in(cx, |layer, window, cx| layer.hide_modal(window, cx));

        assert!(!closed, "the backdrop closed a key nobody said they saved");
        assert!(layer.read_with(cx, |layer, _| layer.has_active_modal()));
    }

    /// A test session holds no key to rotate, so the window is given the new key
    /// it would have shown.
    #[gpui::test]
    fn a_rotated_key_is_held_to_the_same_gate(cx: &mut TestAppContext) {
        let (layer, cx) = modal_layer_showing(RecoveryKeyMode::Rotate, cx);
        layer
            .read_with(cx, |layer, _| layer.active_modal::<RecoveryKeyModal>())
            .expect("the modal is open")
            .update(cx, |modal, _| {
                modal.error = None;
                modal.phrase = Some("ZODE-NEW-KEY".into());
            });

        let closed = layer.update_in(cx, |layer, window, cx| layer.hide_modal(window, cx));

        assert!(!closed, "the backdrop closed a rotated key nobody saved");
    }

    #[gpui::test]
    fn an_acknowledged_key_can_be_dismissed_from_outside(cx: &mut TestAppContext) {
        let (layer, cx) = modal_layer_showing(RecoveryKeyMode::Create, cx);
        acknowledge(&layer, cx);

        let closed = layer.update_in(cx, |layer, window, cx| layer.hide_modal(window, cx));

        assert!(closed);
        assert!(!layer.read_with(cx, |layer, _| layer.has_active_modal()));
    }

    /// Entering a key and viewing one already held have nothing to lose by
    /// closing, so the gate must not reach them.
    #[gpui::test]
    fn a_window_with_nothing_to_lose_still_closes_from_outside(cx: &mut TestAppContext) {
        for mode in [RecoveryKeyMode::Enter, RecoveryKeyMode::Reveal] {
            let (layer, cx) = modal_layer_showing(mode, cx);

            let closed = layer.update_in(cx, |layer, window, cx| layer.hide_modal(window, cx));

            assert!(closed);
        }
    }

    fn clipboard_text(cx: &TestAppContext) -> Option<String> {
        cx.read_from_clipboard().and_then(|item| item.text())
    }

    fn copy_the_key(modal: &Entity<RecoveryKeyModal>, cx: &mut TestAppContext) -> String {
        modal.update(cx, |modal, cx| {
            modal.copy(cx);
            modal
                .phrase
                .clone()
                .expect("creating must produce a key to copy")
                .to_string()
        })
    }

    #[gpui::test]
    fn the_copied_key_leaves_the_clipboard_after_a_while(cx: &mut TestAppContext) {
        let modal = draw(RecoveryKeyMode::Create, cx);

        let phrase = copy_the_key(&modal, cx);
        assert_eq!(clipboard_text(cx).as_deref(), Some(phrase.as_str()));
        assert!(
            cx.clipboard_holds_a_secret(),
            "the key is in the clipboard's history"
        );

        cx.executor().advance_clock(CLIPBOARD_LIFETIME / 2);
        cx.run_until_parked();
        assert_eq!(
            clipboard_text(cx).as_deref(),
            Some(phrase.as_str()),
            "the key must stay long enough to be pasted"
        );

        cx.executor().advance_clock(CLIPBOARD_LIFETIME);
        cx.run_until_parked();
        assert_eq!(
            clipboard_text(cx),
            None,
            "the key is still on the clipboard"
        );
    }

    /// The clipboard is the user's. Something they copied after the key is not
    /// ours to remove.
    #[gpui::test]
    fn something_copied_after_the_key_is_left_alone(cx: &mut TestAppContext) {
        let modal = draw(RecoveryKeyMode::Create, cx);
        copy_the_key(&modal, cx);

        cx.write_to_clipboard(ClipboardItem::new_string("a shopping list".into()));
        cx.executor().advance_clock(CLIPBOARD_LIFETIME * 2);
        cx.run_until_parked();

        assert_eq!(clipboard_text(cx).as_deref(), Some("a shopping list"));
    }

    /// Copying again restarts the wait rather than letting the first timer
    /// clear a key the user has just put back.
    #[gpui::test]
    fn copying_again_restarts_the_wait(cx: &mut TestAppContext) {
        let modal = draw(RecoveryKeyMode::Create, cx);
        let phrase = copy_the_key(&modal, cx);

        cx.executor().advance_clock(CLIPBOARD_LIFETIME * 3 / 4);
        cx.run_until_parked();
        copy_the_key(&modal, cx);
        cx.executor().advance_clock(CLIPBOARD_LIFETIME / 2);
        cx.run_until_parked();

        assert_eq!(
            clipboard_text(cx).as_deref(),
            Some(phrase.as_str()),
            "the first copy's timer cleared the second copy early"
        );
    }

    const CLIPBOARD_HELD: &str = "another program holds the clipboard";

    /// Windows refuses the clipboard while another program has it open. The
    /// window must not claim the key was copied, or the user leaves with
    /// nothing to paste.
    #[gpui::test]
    fn a_copy_that_never_reached_the_clipboard_is_not_called_copied(cx: &mut TestAppContext) {
        let modal = draw(RecoveryKeyMode::Create, cx);
        cx.set_clipboard_write_error(Some(CLIPBOARD_HELD.into()));

        copy_the_key(&modal, cx);

        modal.read_with(cx, |modal, _| {
            assert!(
                modal.copied_reset.is_none(),
                "the button says Copied for a key that is not on the clipboard"
            );
            let shown = modal.copy_error.as_ref().map_or("", |error| error.as_ref());
            assert!(
                shown.contains(CLIPBOARD_HELD),
                "the failure was not shown: {shown:?}"
            );
            assert!(
                modal.clipboard_expiry.is_none(),
                "nothing was copied, so nothing waits to be taken back"
            );
        });
        assert_eq!(clipboard_text(cx), None);
    }

    /// A failed copy must not stop or delay the take-back of a key that an
    /// earlier copy did put on the clipboard.
    #[gpui::test]
    fn a_failed_copy_keeps_the_earlier_copy_on_its_schedule(cx: &mut TestAppContext) {
        let modal = draw(RecoveryKeyMode::Create, cx);
        let phrase = copy_the_key(&modal, cx);

        cx.executor().advance_clock(CLIPBOARD_LIFETIME * 3 / 4);
        cx.run_until_parked();
        cx.set_clipboard_write_error(Some(CLIPBOARD_HELD.into()));
        copy_the_key(&modal, cx);
        cx.set_clipboard_write_error(None);
        assert_eq!(clipboard_text(cx).as_deref(), Some(phrase.as_str()));

        cx.executor().advance_clock(CLIPBOARD_LIFETIME / 2);
        cx.run_until_parked();
        assert_eq!(
            clipboard_text(cx),
            None,
            "the failed copy pushed back the take-back of the key already copied"
        );
    }

    #[gpui::test]
    fn a_copy_that_works_after_a_failed_one_clears_the_failure(cx: &mut TestAppContext) {
        let modal = draw(RecoveryKeyMode::Create, cx);
        cx.set_clipboard_write_error(Some(CLIPBOARD_HELD.into()));
        copy_the_key(&modal, cx);
        cx.set_clipboard_write_error(None);

        let phrase = copy_the_key(&modal, cx);

        modal.read_with(cx, |modal, _| {
            assert_eq!(modal.copy_error, None);
            assert!(modal.copied_reset.is_some());
        });
        assert_eq!(clipboard_text(cx).as_deref(), Some(phrase.as_str()));
    }

    /// Opens the window, ticks the box, copies the key, and returns the layer
    /// and the key.
    fn copy_then_acknowledge(
        cx: &mut TestAppContext,
    ) -> (
        Entity<workspace::ModalLayer>,
        &mut gpui::VisualTestContext,
        String,
    ) {
        let (layer, cx) = modal_layer_showing(RecoveryKeyMode::Create, cx);
        acknowledge(&layer, cx);
        let phrase = layer
            .read_with(cx, |layer, _| layer.active_modal::<RecoveryKeyModal>())
            .expect("the modal is open")
            .update(cx, |modal, cx| {
                modal.copy(cx);
                modal.phrase.clone().expect("a key to copy").to_string()
            });
        (layer, cx, phrase)
    }

    /// Quits through the app rather than the window: shutting down removes the
    /// window, which the window-scoped `update` cannot survive.
    fn quit_app(cx: &mut gpui::VisualTestContext) {
        cx.cx.update(|app| app.shutdown());
    }

    fn clipboard_of(cx: &gpui::VisualTestContext) -> Option<String> {
        cx.read_from_clipboard().and_then(|item| item.text())
    }

    /// Copy, tick the box, press Done, paste into the password manager: the last
    /// step happens after the window is gone, so closing it cannot be what takes
    /// the key away.
    #[gpui::test]
    fn closing_the_window_leaves_the_key_on_the_clipboard_to_be_pasted(cx: &mut TestAppContext) {
        let (layer, cx, phrase) = copy_then_acknowledge(cx);

        layer.update_in(cx, |layer, window, cx| layer.hide_modal(window, cx));
        cx.run_until_parked();
        cx.executor().advance_clock(CLIPBOARD_LIFETIME / 2);
        cx.run_until_parked();

        assert_eq!(
            clipboard_of(cx),
            Some(phrase),
            "the key was taken away before it could be pasted"
        );
    }

    /// The deadline belongs to the copy, not to the window: closing it hands the
    /// rest of the wait to a task of its own.
    #[gpui::test]
    fn the_key_leaves_the_clipboard_on_schedule_after_the_window_closed(cx: &mut TestAppContext) {
        let (layer, cx, _) = copy_then_acknowledge(cx);

        cx.executor().advance_clock(CLIPBOARD_LIFETIME / 2);
        cx.run_until_parked();
        layer.update_in(cx, |layer, window, cx| layer.hide_modal(window, cx));
        cx.run_until_parked();
        cx.executor()
            .advance_clock(CLIPBOARD_LIFETIME / 2 + Duration::from_secs(1));
        cx.run_until_parked();

        assert_eq!(
            clipboard_of(cx),
            None,
            "the key outlived its lifetime once the window was gone"
        );
    }

    /// Quitting must not leave the key behind for the rest of the session of
    /// whatever else is running.
    #[gpui::test]
    fn quitting_takes_the_key_off_the_clipboard(cx: &mut TestAppContext) {
        let (_layer, cx, phrase) = copy_then_acknowledge(cx);
        assert_eq!(clipboard_of(cx), Some(phrase));

        quit_app(cx);

        assert_eq!(clipboard_of(cx), None, "the key survived the quit");
    }

    #[gpui::test]
    fn quitting_after_the_window_closed_still_takes_the_key_off_the_clipboard(
        cx: &mut TestAppContext,
    ) {
        let (layer, cx, phrase) = copy_then_acknowledge(cx);
        layer.update_in(cx, |layer, window, cx| layer.hide_modal(window, cx));
        cx.run_until_parked();
        assert_eq!(clipboard_of(cx), Some(phrase));

        quit_app(cx);

        assert_eq!(clipboard_of(cx), None, "the key survived the quit");
    }

    #[gpui::test]
    fn closing_the_window_leaves_an_unrelated_clipboard_alone(cx: &mut TestAppContext) {
        let (layer, cx, _) = copy_then_acknowledge(cx);
        cx.write_to_clipboard(ClipboardItem::new_string("a shopping list".into()));

        layer.update_in(cx, |layer, window, cx| layer.hide_modal(window, cx));
        cx.run_until_parked();
        cx.executor().advance_clock(CLIPBOARD_LIFETIME * 2);
        cx.run_until_parked();
        assert_eq!(clipboard_of(cx).as_deref(), Some("a shopping list"));

        quit_app(cx);
        assert_eq!(
            clipboard_of(cx).as_deref(),
            Some("a shopping list"),
            "quitting took something that was never the key"
        );
    }

    #[gpui::test]
    fn a_window_that_never_copied_does_not_touch_the_clipboard(cx: &mut TestAppContext) {
        let (layer, cx) = modal_layer_showing(RecoveryKeyMode::Create, cx);
        acknowledge(&layer, cx);
        cx.write_to_clipboard(ClipboardItem::new_string("a shopping list".into()));

        layer.update_in(cx, |layer, window, cx| layer.hide_modal(window, cx));
        cx.run_until_parked();

        assert_eq!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some("a shopping list")
        );
    }

    #[test]
    fn an_interrupted_replacement_shows_the_key_only_once_it_is_in_use() {
        use zode_sync::KeyRotation;
        let (phrase, error) = rotation_message(Ok::<_, String>(KeyRotation::Interrupted {
            phrase: "ZODE-NEW".into(),
            adopted: true,
            reason: "the service is unreachable".into(),
        }));
        assert_eq!(phrase, Some(SharedString::from("ZODE-NEW")));
        assert!(error.is_some_and(|error| error.contains("write it down")));

        let (phrase, error) = rotation_message(Ok::<_, String>(KeyRotation::Interrupted {
            phrase: "ZODE-NEW".into(),
            adopted: false,
            reason: ".env sync is part of Pro.".into(),
        }));
        assert_eq!(phrase, None, "a key not in use is not shown to write down");
        assert!(error.is_some_and(|error| error.contains("still opens everything")));

        let (phrase, error) = rotation_message(Ok::<_, String>(KeyRotation::Complete {
            phrase: "ZODE-NEW".into(),
        }));
        assert_eq!(
            (phrase, error),
            (Some(SharedString::from("ZODE-NEW")), None)
        );
    }
}
