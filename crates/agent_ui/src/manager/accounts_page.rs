use std::{path::Path, time::Duration};

use agent_toolkit::accounts::{self, Account, Accounts, Provider};
use anyhow::{Context as _, Result, ensure};
use collections::HashMap;
use gpui::{Context, Entity, PromptLevel, Render, SharedString, WeakEntity, Window};
use project::{
    AgentBinary, AgentId,
    agent_server_store::{CLAUDE_CODE_AGENT_ID, CODEX_AGENT_ID},
};
use ui::{Chip, SwitchField, prelude::*};
use ui_input::InputField;
use util::ResultExt as _;
use workspace::Workspace;

use super::parts::{Fallible, agent_glyph, card, form, muted, page, remove_button, row, section};
use crate::account_launch;

/// How long removing an account waits for Codex to forget its sign-in.
const SIGN_OUT_LIMIT: Duration = Duration::from_secs(10);

pub(super) struct AccountsPage {
    workspace: WeakEntity<Workspace>,
    accounts: Accounts,
    /// Who each account is signed in as, by id; the CLI's own sign-in goes
    /// under the provider's name.
    people: HashMap<String, Option<String>>,
    label: Entity<InputField>,
    problem: Option<SharedString>,
}

impl Fallible for AccountsPage {
    fn problem(&mut self) -> &mut Option<SharedString> {
        &mut self.problem
    }
}

fn own(provider: Provider) -> String {
    format!("own:{provider:?}")
}

fn name(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "Claude Code",
        Provider::Codex => "Codex",
    }
}

fn agent_of(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => CLAUDE_CODE_AGENT_ID,
        Provider::Codex => CODEX_AGENT_ID,
    }
}

type Read = (Accounts, HashMap<String, Option<String>>);

fn read() -> Result<Read> {
    let accounts: Accounts = agent_toolkit::store::load(&accounts::file())?;
    let mut people = HashMap::default();
    for provider in Provider::ALL {
        people.insert(
            own(provider),
            accounts::signed_in_as(provider, &provider.default_home()),
        );
    }
    for account in &accounts.accounts {
        let home = accounts::home(&accounts::root(), account)?;
        people.insert(
            account.id.clone(),
            accounts::signed_in_as(account.provider, &home),
        );
    }
    Ok((accounts, people))
}

/// Reads the list afresh before changing it: the usage store switches accounts
/// too, and what it wrote must not be undone.
fn change(change: impl FnOnce(&mut Accounts) -> Result<()>) -> Result<Read> {
    agent_toolkit::store::update(&accounts::file(), change)?;
    read()
}

impl AccountsPage {
    pub(super) fn new(
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut page = Self {
            workspace,
            accounts: Accounts::default(),
            people: HashMap::default(),
            label: cx.new(|cx| InputField::new(window, cx, "Name, such as Work")),
            problem: None,
        };
        page.reload(cx);
        page
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        Self::work(cx, read, Self::show);
    }

    fn show(&mut self, (accounts, people): Read, _: &mut Context<Self>) {
        self.accounts = accounts;
        self.people = people;
    }

    fn select(&mut self, provider: Provider, id: Option<String>, cx: &mut Context<Self>) {
        Self::work(
            cx,
            move || change(|accounts| accounts.select(provider, id.as_deref())),
            |this, read, cx| {
                this.show(read, cx);
                agent_usage::account_changed(cx);
            },
        );
    }

    fn add(&mut self, provider: Provider, window: &mut Window, cx: &mut Context<Self>) {
        let label = self.label.read(cx).text(cx).trim().to_string();
        if label.is_empty() {
            self.fail(anyhow::anyhow!("Give the account a name first"), cx);
            return;
        }
        self.label.update(cx, |field, cx| field.clear(window, cx));
        let workspace = self.workspace.clone();
        let handle = window.window_handle();
        Self::work(
            cx,
            move || {
                let mut added = None;
                let read = change(|accounts| {
                    added = Some(accounts.add(provider, &label));
                    Ok(())
                })?;
                Ok((read, added.context("the account was not added")?))
            },
            move |this, (read, account), cx| {
                this.show(read, cx);
                sign_in(workspace, account, handle, cx);
            },
        );
    }

    fn remove(&mut self, account: Account, window: &mut Window, cx: &mut Context<Self>) {
        let home = match accounts::home(&accounts::root(), &account) {
            Ok(home) => home,
            Err(error) => return self.fail(error, cx),
        };
        if let Some(why) = account_launch::in_use(&account, &home, cx) {
            return self.fail(anyhow::anyhow!(why), cx);
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Remove the account {}?", account.label),
            Some(
                "Its sign-in and settings kept by Zode are deleted. Your sessions, and the \
                 account itself, are not.",
            ),
            &["Remove", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update(cx, |this, cx| {
                // One can have been opened while the question was.
                if let Some(why) = account_launch::in_use(&account, &home, cx) {
                    return this.fail(anyhow::anyhow!(why), cx);
                }
                Self::work(
                    cx,
                    move || {
                        ensure!(
                            !crate::hosted::any_under_account(&home)?,
                            "An agent in the background is running under {}. Stop it first.",
                            account.label
                        );
                        sign_out(&account);
                        // The sign-in first: an entry that is left can be
                        // removed again, a sign-in nobody lists cannot.
                        accounts::delete_home(&accounts::root(), &account)?;
                        change(|accounts| {
                            accounts.remove(&account.id);
                            Ok(())
                        })
                    },
                    |this, read, cx| {
                        this.show(read, cx);
                        agent_usage::account_changed(cx);
                    },
                );
            })
            .ok();
        })
        .detach();
    }

    fn render_account(
        &self,
        provider: Provider,
        account: Option<&Account>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = account.map(|account| account.id.clone());
        let key = id.clone().unwrap_or_else(|| own(provider));
        let selected = self.accounts.selected(provider).map(|account| &account.id) == id.as_ref();
        let person = self.people.get(&key).cloned().flatten();
        let detail = match (&person, account) {
            (Some(person), _) => person.clone(),
            // Claude keeps the sign-in in the keychain on macOS, so not
            // finding one is not proof there is none.
            (None, _) => "Not signed in, as far as Zode can tell".to_string(),
        };
        let title: SharedString = account.map_or_else(
            || "The sign-in your CLI has now".into(),
            |account| account.label.clone().into(),
        );
        let actions =
            h_flex()
                .gap_1()
                .when_some(account.cloned(), |actions, account| {
                    let to_remove = account.clone();
                    actions
                        .child(
                            Button::new(SharedString::from(format!("sign-in-{key}")), "Sign In")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    sign_in(
                                        this.workspace.clone(),
                                        account.clone(),
                                        window.window_handle(),
                                        cx,
                                    )
                                })),
                        )
                        .child(remove_button(&key).on_click(cx.listener(
                            move |this, _, window, cx| this.remove(to_remove.clone(), window, cx),
                        )))
                })
                .when(!selected, |actions| {
                    actions.child(
                        Button::new(SharedString::from(format!("use-{key}")), "Use")
                            .style(ButtonStyle::Filled)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.select(provider, id.clone(), cx)
                            })),
                    )
                });
        let title = h_flex()
            .gap_2()
            .child(Label::new(title).truncate())
            .when(selected, |title| {
                title.child(Chip::new("In use").label_color(Color::Success))
            });
        row(
            agent_glyph(agent_of(provider)),
            title,
            Some(detail.into()),
            actions,
        )
    }
}

/// Has Codex drop a sign-in it keeps outside the account's home. The account is
/// removed whether or not that works. Blocking.
fn sign_out(account: &Account) {
    if account.provider != Provider::Codex {
        return;
    }
    // Without its CLI there is no way to, and mostly nothing to do.
    let Ok(codex) = which::which("codex") else {
        return;
    };
    accounts::sign_out_of_keyring(&accounts::root(), account, &codex, SIGN_OUT_LIMIT).log_err();
}

/// Opens a terminal in which the CLI signs in under `account`. What is typed
/// there goes to the CLI and nowhere else.
fn sign_in(
    workspace: WeakEntity<Workspace>,
    account: Account,
    window: gpui::AnyWindowHandle,
    cx: &mut Context<AccountsPage>,
) {
    cx.spawn(async move |this, cx| {
        let opened = open_sign_in(&workspace, account, window, cx).await;
        this.update(cx, |this, cx| match opened {
            Ok(()) => this.reload(cx),
            Err(error) => this.fail(error, cx),
        })
        .ok();
    })
    .detach();
}

async fn open_sign_in(
    workspace: &WeakEntity<Workspace>,
    account: Account,
    window: gpui::AnyWindowHandle,
    cx: &mut gpui::AsyncApp,
) -> Result<()> {
    let provider = account.provider;
    let agent = AgentId::new(agent_of(provider));
    let (is_local, store) = workspace.read_with(cx, |workspace, cx| {
        let project = workspace.project().read(cx);
        (project.is_local(), project.agent_server_store().clone())
    })?;
    ensure!(
        is_local,
        "Accounts are kept on this machine: sign in from a local project"
    );
    let binary = store
        .update(cx, |store, cx| store.resolve_agent_binary(&agent, cx))
        .await?;
    let AgentBinary::Found(binary) = binary else {
        anyhow::bail!("{provider:?}'s command is not installed");
    };
    // Until the terminal has ended: its account cannot be removed meanwhile.
    let _signing_in = cx.update(|cx| account_launch::signing_in(&account, cx));
    let launch = cx
        .background_spawn({
            let account = account.clone();
            async move { account_launch::prepare_account(&account) }
        })
        .await?;
    let task = account_launch::sign_in_task(&account, Path::new(&binary), launch);
    let finished = cx.update_window(window, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.spawn_in_terminal(task, window, cx)
        })
    })??;
    finished.await.transpose()?;
    Ok(())
}

impl Render for AccountsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = page(
            "Accounts",
            "Agents opened from now on in local projects run under the account in use. \
             Sessions, skills and settings are shared between accounts.",
            self.problem.as_ref(),
        );
        for provider in Provider::ALL {
            let accounts: Vec<Account> = self.accounts.of(provider).cloned().collect();
            let mut rows = vec![self.render_account(provider, None, cx).into_any_element()];
            for account in &accounts {
                rows.push(
                    self.render_account(provider, Some(account), cx)
                        .into_any_element(),
                );
            }
            body = body.child(section(name(provider)).child(card(rows, cx)));
        }
        let this = cx.weak_entity();
        let switch = SwitchField::new(
            "auto-switch",
            Some("Switch when the account in use runs out"),
            Some(
                "New sessions, and running ones that reach the limit, go on under the account \
                 with the most left."
                    .into(),
            ),
            self.accounts.auto_switch,
            move |state, _, cx| {
                let on = state.selected();
                // Fails once the page is gone.
                this.update(cx, |_, cx| {
                    Self::work(
                        cx,
                        move || {
                            change(|accounts| {
                                accounts.auto_switch = on;
                                Ok(())
                            })
                        },
                        Self::show,
                    );
                })
                .ok();
            },
        );
        body.child(
            section("Add an account").child(card(
                [form()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(self.label.clone()))
                            .children(Provider::ALL.map(|provider| {
                                Button::new(
                                    SharedString::from(format!("add-{provider:?}")),
                                    format!("Add {}", name(provider)),
                                )
                                .style(ButtonStyle::Filled)
                                .on_click(cx.listener(
                                    move |this, _, window, cx| this.add(provider, window, cx),
                                ))
                            })),
                    )
                    .child(muted(
                        "A terminal opens in which the CLI signs in. Zode does not see what you \
                         type there. Check that your plan's terms allow using several accounts.",
                    ))],
                cx,
            )),
        )
        .child(section("When a limit is reached").child(card([form().child(switch)], cx)))
    }
}
