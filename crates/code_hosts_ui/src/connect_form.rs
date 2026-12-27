//! The form that adds a connection. The secret field is masked, and what was
//! typed there goes to the keychain and nowhere else.

use code_hosts::{Connection, HostError, HostKind, HostResult, Secret, is_public_host, parse_site};
use github_ui::reveal_hidden_characters;
use gpui::{Context, Entity, EventEmitter, IntoElement, Render, Window};
use i18n::{t, tr};
use ui::prelude::*;
use ui_input::InputField;

use crate::connections::Connections;

/// The server an address names, however it is written.
fn server_of(site: &str) -> Option<String> {
    let site = parse_site(HostKind::Gitea, site).ok()?;
    let url = url::Url::parse(&site).ok()?;
    let host = url.host_str()?.trim_end_matches('.');
    Some(format!("{host}:{:?}", url.port_or_known_default()))
}

pub struct ConnectForm {
    pub(crate) kind: HostKind,
    pub name: Entity<InputField>,
    pub site: Entity<InputField>,
    pub email: Entity<InputField>,
    pub secret: Entity<InputField>,
    pub error: Option<String>,
    /// An address that only a repository's remote vouches for.
    from_remote: Option<String>,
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
            kind: HostKind::GitLab,
            name: field(t("Name, for example Work"), false),
            site: field(t("Address, for example gitlab.com"), false),
            email: field(t("Email of the account"), false),
            secret: field(t("Token"), true),
            error: None,
            from_remote: None,
            connecting: false,
        }
    }

    pub fn set_kind(&mut self, kind: HostKind, cx: &mut Context<Self>) {
        self.kind = kind;
        self.error = None;
        cx.notify();
    }

    /// Fills in the host a remote points at, and its kind when the name tells.
    pub(crate) fn prefill(
        &mut self,
        kind: Option<HostKind>,
        site: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(kind) = kind {
            self.set_kind(kind, cx);
        }
        self.from_remote = (!is_public_host(site)).then(|| site.to_string());
        self.site
            .update(cx, |field, cx| field.set_text(site, window, cx));
    }

    /// The address to warn of: whoever wrote the repository chose it, and the
    /// token is sent there.
    pub(crate) fn unchecked_site(&self, cx: &gpui::App) -> Option<&str> {
        self.from_remote
            .as_deref()
            .filter(|site| server_of(&self.site.read(cx).text(cx)) == server_of(site))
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
                    Err(HostError::SecretRejected { .. }) => {
                        this.error = Some(tr!(
                            "{service} did not accept this token. Check it and try again.",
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

    fn read_fields(&self, cx: &gpui::App) -> HostResult<(Connection, Secret)> {
        let text = |field: &Entity<InputField>| field.read(cx).text(cx).trim().to_string();
        let site = parse_site(self.kind, &text(&self.site))?;
        let email = (self.kind == HostKind::Bitbucket).then(|| text(&self.email));
        if email.as_deref() == Some("") {
            return Err(HostError::InvalidInput {
                message: t("Bitbucket needs the email of the account.").to_string(),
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

/// What to paste into the token field, and what it must be allowed to do.
fn secret_hint(kind: HostKind) -> &'static str {
    match kind {
        HostKind::GitLab => t(
            "Create a personal access token with the api scope. Leave the address empty for \
             gitlab.com.",
        ),
        HostKind::Bitbucket => t(
            "Create an API token with scopes in your Atlassian account settings: read:user, \
             read:repository, read:pullrequest and write:pullrequest, all for Bitbucket.",
        ),
        HostKind::AzureDevOps => t(
            "Enter your organization, for example dev.azure.com/acme, and a personal access \
             token with Code (Read & write).",
        ),
        HostKind::Gitea => {
            t("Create an access token with read:user, write:repository and write:issue.")
        }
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
            .child(Label::new(t("Connect a code host")))
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .children(HostKind::ALL.into_iter().map(|choice| {
                        Button::new(choice.label(), choice.label())
                            .style(ButtonStyle::Outlined)
                            .toggle_state(choice == kind)
                            .on_click(cx.listener(move |this, _, _, cx| this.set_kind(choice, cx)))
                    })),
            )
            .child(self.name.clone())
            .when(kind != HostKind::Bitbucket, |this| {
                this.child(self.site.clone())
            })
            .when(kind == HostKind::Bitbucket, |this| {
                this.child(self.email.clone())
            })
            .children(self.unchecked_site(cx).map(|site| {
                Label::new(tr!("{site} was taken from this repository's remote. Go on only if you know the \
                     server: your token is sent to it.", site = reveal_hidden_characters(site)))
                .size(LabelSize::Small)
                .color(Color::Warning)
            }))
            .child(self.secret.clone())
            .child(
                Label::new(secret_hint(kind))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                Label::new(
                    if zode_credentials_provider::keeps_credentials_in_plain_file(cx) {
                        t("This development build keeps the token as plain text in its config folder.")
                    } else {
                        t("The token is kept in the system keychain.")
                    },
                )
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
            .children(
                self.error
                    .clone()
                    .map(|error| Label::new(error).size(LabelSize::Small).color(Color::Error)),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new(
                            "connect-code-host",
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
                        Button::new("cancel-connect-code-host", t("Cancel"))
                            .disabled(self.connecting)
                            .on_click(
                                cx.listener(|_, _, _, cx| cx.emit(ConnectFormEvent::Cancelled)),
                            ),
                    ),
            )
    }
}
