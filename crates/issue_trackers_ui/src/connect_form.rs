//! The form that adds a connection. The secret field is masked, and what was
//! typed there goes to the keychain and nowhere else.

use gpui::{Context, Entity, EventEmitter, IntoElement, Render, Window};
use i18n::{t, tr};
use issue_trackers::{Connection, Secret, TrackerError, TrackerKind, parse_site};
use ui::prelude::*;
use ui_input::InputField;

use crate::connections::Connections;

pub struct ConnectForm {
    kind: TrackerKind,
    pub name: Entity<InputField>,
    pub site: Entity<InputField>,
    pub email: Entity<InputField>,
    pub secret: Entity<InputField>,
    pub error: Option<String>,
    connecting: bool,
}

pub enum ConnectFormEvent {
    Connected(String),
    Cancelled,
}

impl EventEmitter<ConnectFormEvent> for ConnectForm {}

impl ConnectForm {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut field = |placeholder: &str, masked: bool| {
            cx.new(|cx| {
                let field = InputField::new(window, cx, placeholder);
                if masked { field.masked(true) } else { field }
            })
        };
        Self {
            kind: TrackerKind::JiraCloud,
            name: field(t("Name, for example Work"), false),
            site: field(t("Site, for example acme.atlassian.net"), false),
            email: field(t("Email of the account"), false),
            secret: field(t("API token"), true),
            error: None,
            connecting: false,
        }
    }

    pub fn set_kind(&mut self, kind: TrackerKind, cx: &mut Context<Self>) {
        self.kind = kind;
        self.error = None;
        cx.notify();
    }

    pub fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.connecting {
            return;
        }
        let (connection, secret) = match self.read_fields(cx) {
            Ok(typed) => typed,
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                cx.notify();
                return;
            }
        };
        self.connecting = true;
        self.error = None;
        cx.notify();
        let id = connection.id.clone();
        let service = connection.kind.service();
        let task = Connections::global(cx).update(cx, |connections, cx| {
            connections.connect(connection, secret, cx)
        });
        // Detached so that closing the tab cannot stop it between saving the
        // secret and saving the connection.
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.connecting = false;
                match result {
                    Ok(_) => cx.emit(ConnectFormEvent::Connected(id)),
                    Err(TrackerError::SecretRejected { .. }) => {
                        this.error = Some(tr!(
                            "{service} did not accept this secret. Check it and try again.",
                            service
                        ));
                    }
                    Err(error) => this.error = Some(format!("{error:#}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn read_fields(&self, cx: &gpui::App) -> Result<(Connection, Secret), TrackerError> {
        let text = |field: &Entity<InputField>| field.read(cx).text(cx).trim().to_string();
        let site = parse_site(self.kind, &text(&self.site))?;
        let email = (self.kind == TrackerKind::JiraCloud).then(|| text(&self.email));
        if email.as_deref() == Some("") {
            return Err(TrackerError::InvalidInput {
                message: t("Jira Cloud needs the email of the account.").to_string(),
            });
        }
        let secret = Secret::new(self.secret.read(cx).text(cx))?;
        let name = Some(text(&self.name))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| self.kind.label().to_string());
        let connection = Connection {
            id: uuid::Uuid::new_v4().simple().to_string(),
            name,
            kind: self.kind,
            site,
            email,
            account: String::new(),
        };
        Ok((connection, secret))
    }
}

/// What to paste into the secret field, and where it comes from.
fn secret_hint(kind: TrackerKind) -> &'static str {
    match kind {
        TrackerKind::JiraCloud => {
            t("Create an API token (without scopes) in your Atlassian account settings.")
        }
        TrackerKind::JiraServer => t("Create a personal access token in your Jira profile."),
        TrackerKind::Linear => t("Create a personal API key in Linear under Security & access."),
    }
}

impl Render for ConnectForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let kind = self.kind;
        v_flex()
            .w_full()
            .max_w(rems(32.))
            .gap_2()
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                this.connect(window, cx);
            }))
            .child(Label::new(t("Connect an issue tracker")))
            .child(h_flex().gap_1().flex_wrap().children(
                TrackerKind::ALL.into_iter().map(|choice| {
                    Button::new(choice.label(), choice.label())
                        .style(ButtonStyle::Outlined)
                        .toggle_state(choice == kind)
                        .on_click(cx.listener(move |this, _, _, cx| this.set_kind(choice, cx)))
                }),
            ))
            .child(self.name.clone())
            .when(kind != TrackerKind::Linear, |this| {
                this.child(self.site.clone())
            })
            .when(kind == TrackerKind::JiraCloud, |this| {
                this.child(self.email.clone())
            })
            .child(self.secret.clone())
            .child(
                Label::new(secret_hint(kind))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                Label::new(
                    if zode_credentials_provider::keeps_credentials_in_plain_file(cx) {
                        t("This development build keeps the secret as plain text in its config folder.")
                    } else {
                        t("The secret is kept in the system keychain.")
                    },
                )
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
            .children(self.error.clone().map(|error| {
                Label::new(error)
                    .size(LabelSize::Small)
                    .color(Color::Error)
            }))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new(
                            "connect-tracker",
                            if self.connecting {
                                t("Connecting…")
                            } else {
                                t("Connect")
                            },
                        )
                        .style(ButtonStyle::Filled)
                        .disabled(self.connecting)
                        .on_click(cx.listener(|this, _, window, cx| this.connect(window, cx))),
                    )
                    .child(
                        Button::new("cancel-connect", t("Cancel"))
                            .disabled(self.connecting)
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(ConnectFormEvent::Cancelled)
                            })),
                    ),
            )
    }
}
