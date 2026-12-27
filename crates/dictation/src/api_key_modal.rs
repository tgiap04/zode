//! Saving the API key of the transcription service in the system keychain.
//!
//! The key is tied to the address in the settings at the time it is saved, and
//! is never written to a settings file.

use gpui::{
    App, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, SharedString, Task, Window,
};
use i18n::{t, tr};
use issue_trackers::{Secret, delete_secret_at, read_secret_at, write_secret_at};
use settings::Settings as _;
use ui::{Modal, ModalFooter, ModalHeader, Section, prelude::*};
use ui_input::InputField;
use util::ResultExt as _;
use workspace::{DismissDecision, ModalView};

use crate::service::service_address;
use crate::{DictationSettings, KEY_URL, notices};

const PLACEHOLDER: &str = "Paste the API key";

pub struct ApiKeyModal {
    key_input: Entity<InputField>,
    /// The address the key is for, or why there is none yet.
    address: Result<String, SharedString>,
    status: (SharedString, Color),
    saved: bool,
    _read: Task<()>,
    /// While a keychain write runs the dialog stays, since dropping the task
    /// would cancel it without a word.
    write: Option<Task<()>>,
}

impl ApiKeyModal {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let address = service_address(&DictationSettings::get_global(cx).service_address)
            .map_err(|notice| notice.message);
        let key_input = new_key_input(window, cx);
        let read = match &address {
            Ok(address) => {
                let address = address.clone();
                let credentials = zode_credentials_provider::global(cx);
                cx.spawn(async move |this, cx| {
                    let read = read_secret_at(&*credentials, KEY_URL, &address, cx).await;
                    this.update(cx, |this, cx| {
                        this.saved = read.is_ok();
                        this.status = match read {
                            Ok(_) => (
                                t("A key is saved. Paste a new one to replace it.").into(),
                                Color::Muted,
                            ),
                            Err(issue_trackers::TrackerError::NoSecret) => {
                                (t("No key saved yet.").into(), Color::Warning)
                            }
                            Err(error) => (notices::key_problem(error).message, Color::Warning),
                        };
                        cx.notify();
                    })
                    .log_err();
                })
            }
            Err(_) => Task::ready(()),
        };
        let status = match &address {
            Ok(_) => (t("Checking the system keychain…").into(), Color::Muted),
            Err(message) => (message.clone(), Color::Warning),
        };
        Self {
            key_input,
            address,
            status,
            saved: false,
            _read: read,
            write: None,
        }
    }

    pub(crate) fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.write.is_some() {
            return;
        }
        let Ok(address) = self.address.clone() else {
            return;
        };
        let secret = match Secret::new(self.key_input.read(cx).text(cx)) {
            Ok(secret) => secret,
            Err(error) => {
                self.status = (format!("{error:#}").into(), Color::Error);
                cx.notify();
                return;
            }
        };
        // A new field, so the key stays in neither the old one nor its undo
        // history.
        let had_focus = self.key_input.focus_handle(cx).is_focused(window);
        self.key_input = new_key_input(window, cx);
        if had_focus {
            window.focus(&self.key_input.focus_handle(cx), cx);
        }
        let credentials = zode_credentials_provider::global(cx);
        self.write = Some(cx.spawn(async move |this, cx| {
            let written = write_secret_at(&*credentials, KEY_URL, &address, &secret, cx).await;
            this.update(cx, |this, cx| {
                this.write = None;
                match written {
                    Ok(()) => {
                        this.saved = true;
                        this.status = (
                            t("Key saved in the system keychain.").into(),
                            Color::Success,
                        );
                    }
                    Err(error) => this.status = (format!("{error:#}").into(), Color::Error),
                }
                cx.notify();
            })
            .log_err();
        }));
        cx.notify();
    }

    pub(crate) fn remove(&mut self, cx: &mut Context<Self>) {
        if self.write.is_some() {
            return;
        }
        let credentials = zode_credentials_provider::global(cx);
        self.write = Some(cx.spawn(async move |this, cx| {
            let deleted = delete_secret_at(&*credentials, KEY_URL, cx).await;
            this.update(cx, |this, cx| {
                this.write = None;
                match deleted {
                    Ok(()) => {
                        this.saved = false;
                        this.status = (
                            t("Key removed from the system keychain.").into(),
                            Color::Muted,
                        );
                    }
                    Err(error) => this.status = (format!("{error:#}").into(), Color::Error),
                }
                cx.notify();
            })
            .log_err();
        }));
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn set_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.key_input
            .update(cx, |input, cx| input.set_text(key, window, cx));
    }

    #[cfg(test)]
    pub(crate) fn status(&self) -> &str {
        &self.status.0
    }

    #[cfg(test)]
    pub(crate) fn key_text(&self, cx: &App) -> String {
        self.key_input.read(cx).text(cx)
    }
}

fn new_key_input(window: &mut Window, cx: &mut Context<ApiKeyModal>) -> Entity<InputField> {
    cx.new(|cx| InputField::new(window, cx, PLACEHOLDER).masked(true))
}

impl ModalView for ApiKeyModal {
    fn on_before_dismiss(&mut self, _: &mut Window, _: &mut Context<Self>) -> DismissDecision {
        DismissDecision::Dismiss(self.write.is_none())
    }
}

impl EventEmitter<DismissEvent> for ApiKeyModal {}

impl Focusable for ApiKeyModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.key_input.focus_handle(cx)
    }
}

impl Render for ApiKeyModal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (status, color) = self.status.clone();
        let description = match &self.address {
            Ok(address) => {
                tr!(
                    "For {address}. Stored in the system keychain, never in settings.json.",
                    address
                )
            }
            Err(_) => t("Stored in the system keychain, never in settings.json.").to_string(),
        };
        let writing = self.write.is_some();

        v_flex()
            .key_context("DictationApiKeyModal")
            .elevation_3(cx)
            .occlude()
            .w(rems(32.))
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| this.save(window, cx)))
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .child(
                Modal::new("dictation-api-key", None)
                    .header(
                        ModalHeader::new()
                            .child(
                                Headline::new(t("Transcription API Key")).size(HeadlineSize::Small),
                            )
                            .description(description),
                    )
                    .section(
                        Section::new()
                            .child(self.key_input.clone())
                            .child(Label::new(status).size(LabelSize::Small).color(color)),
                    )
                    .footer(
                        ModalFooter::new().end_slot(
                            h_flex()
                                .gap_1()
                                .child(
                                    Button::new("dictation-api-key-remove", t("Remove"))
                                        .disabled(writing || !self.saved)
                                        .on_click(cx.listener(|this, _, _, cx| this.remove(cx))),
                                )
                                .child(
                                    Button::new("dictation-api-key-save", t("Save"))
                                        .style(ButtonStyle::Filled)
                                        .disabled(writing || self.address.is_err())
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.save(window, cx)
                                            }),
                                        ),
                                ),
                        ),
                    ),
            )
    }
}
