use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use agent_toolkit::{
    accounts::{self, Account, Accounts, Provider},
    separate_accounts,
};
use agent_usage::{AccountUsage, AccountsWatch};
use anyhow::{Context as _, Result, ensure};
use collections::HashMap;
use gpui::{Context, Entity, PromptLevel, Render, SharedString, Subscription, WeakEntity, Window};
use i18n::{mark, t, tr, tr_message};
use project::{
    AgentBinary, AgentId,
    agent_server_store::{CLAUDE_CODE_AGENT_ID, CODEX_AGENT_ID},
};
use settings::{Settings as _, SettingsStore};
use ui::{Chip, SwitchField, Tooltip, prelude::*};
use ui_input::InputField;
use util::ResultExt as _;
use workspace::{StatusBarSettings, Workspace};

use super::{
    parts::{Fallible, agent_glyph, card, form, muted, page, remove_button, row, section},
    usage_sources::{Facts, UsageSources},
};
use crate::account_launch;

mod separate;

/// How long removing an account waits for Codex to forget its sign-in.
const SIGN_OUT_LIMIT: Duration = Duration::from_secs(10);
/// The most of what goes with an account that the question about it names.
const NAMED_AT_MOST: usize = 8;

pub(super) struct AccountsPage {
    workspace: WeakEntity<Workspace>,
    accounts: Accounts,
    /// Those of the CLIs with no usage to show and no switching.
    separate: separate_accounts::Accounts,
    /// Who each account is signed in as, by id; the CLI's own sign-in goes
    /// under the provider's name.
    people: HashMap<String, Option<String>>,
    label: Entity<InputField>,
    usage_sources: Entity<UsageSources>,
    problem: Option<SharedString>,
    /// Held while the page is shown, so that the accounts' usage is read.
    _usage_reads: [AccountsWatch; 2],
    _subscriptions: [Subscription; 2],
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

/// What the question about removing an account says goes with it. `own` is what
/// only its home holds.
fn removal_detail(own: &[String]) -> String {
    if own.is_empty() {
        return t(
            "Its sign-in and settings kept by Zode are deleted. Your sessions, and the \
             account itself, are not.",
        )
        .to_string();
    }
    let mut names = own
        .iter()
        .take(NAMED_AT_MOST)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let unnamed = own.len().saturating_sub(NAMED_AT_MOST);
    if unnamed > 0 {
        names = tr!("{names} and {count} more", names, count = unnamed);
    }
    tr!(
        "Its sign-in and settings kept by Zode are deleted, and so is what only this account \
         has, for good: {names}. What it shares with your own setup, and the account itself, \
         are not.",
        names
    )
}

/// Removes `account` from the saved list, and says whether it was the one in use
/// there: the page's own copy can be from before Zode moved to another.
fn take_out(accounts: &mut Accounts, account: &Account) -> bool {
    let was_in_use = accounts
        .selected(account.provider)
        .is_some_and(|selected| selected.id == account.id);
    accounts.remove(&account.id);
    was_in_use
}

impl AccountsPage {
    pub(super) fn new(
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut page = Self::unread(workspace, window, cx);
        page.reload(cx);
        page
    }

    /// The page before the saved list is read from disk.
    fn unread(
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            workspace,
            accounts: Accounts::default(),
            separate: separate_accounts::Accounts::default(),
            people: HashMap::default(),
            label: cx.new(|cx| InputField::new(window, cx, t("Name, such as Work"))),
            usage_sources: cx.new(|cx| UsageSources::new(Facts::of_this_run(cx), window, cx)),
            problem: None,
            _usage_reads: Provider::ALL
                .map(|provider| agent_usage::read_inactive_accounts(provider, cx)),
            _subscriptions: [
                agent_usage::observe_account_usage(cx),
                cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
            ],
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        Self::work(cx, read, Self::show);
        self.reload_separate(cx);
    }

    fn show(&mut self, (accounts, people): Read, _: &mut Context<Self>) {
        self.accounts = accounts;
        self.people = people;
    }

    fn select(&mut self, provider: Provider, id: Option<String>, cx: &mut Context<Self>) {
        Self::work(
            cx,
            move || change(|accounts| accounts.select(provider, id.as_deref())),
            move |this, read, cx| {
                this.show(read, cx);
                agent_usage::account_changed(provider, cx);
            },
        );
    }

    /// The name typed for a new account, taken out of its field.
    fn take_label(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<String> {
        let label = self.label.read(cx).text(cx).trim().to_string();
        if label.is_empty() {
            self.fail(anyhow::anyhow!(mark("Give the account a name first")), cx);
            return None;
        }
        self.label.update(cx, |field, cx| field.clear(window, cx));
        Some(label)
    }

    fn add(&mut self, provider: Provider, window: &mut Window, cx: &mut Context<Self>) {
        let Some(label) = self.take_label(window, cx) else {
            return;
        };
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
                Ok((read, added.context(mark("the account was not added"))?))
            },
            move |this, (read, account), cx| {
                this.show(read, cx);
                // Its row in the popover, and its card here, are read with the
                // others.
                agent_usage::list_accounts_again(cx);
                sign_in(workspace, SignIn::WithUsage(account), handle, cx);
            },
        );
    }

    fn remove(&mut self, account: Account, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_to_remove(accounts::root(), account, window, cx);
    }

    /// Asks whether to remove `account`, whose home is under `root`, and does
    /// it when the answer is yes.
    fn ask_to_remove(
        &mut self,
        root: PathBuf,
        account: Account,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let home = match accounts::home(&root, &account) {
            Ok(home) => home,
            Err(error) => return self.fail(error, cx),
        };
        if let Some(why) = account_launch::in_use(&account.id, &account.label, &home, cx) {
            return self.fail(anyhow::anyhow!(why), cx);
        }
        // Read now, so that the question names what is there.
        let own = cx.background_spawn({
            let (root, account) = (root.clone(), account.clone());
            async move { accounts::own_entries(&root, &account) }
        });
        cx.spawn_in(window, async move |this, cx| {
            let own = own.await;
            let asked = this.update_in(cx, |this, window, cx| match own {
                Ok(own) => Some(window.prompt(
                    PromptLevel::Warning,
                    &tr!("Remove the account {name}?", name = account.label),
                    Some(&removal_detail(&own)),
                    &[
                        gpui::PromptButton::new(t("Remove")),
                        gpui::PromptButton::cancel(t("Cancel")),
                    ],
                    cx,
                )),
                Err(error) => {
                    this.fail(error, cx);
                    None
                }
            });
            // Nothing to ask once the page is gone.
            let Ok(Some(answer)) = asked else {
                return;
            };
            if answer.await != Ok(0) {
                return;
            }
            this.update(cx, |this, cx| {
                // One can have been opened while the question was.
                if let Some(why) = account_launch::in_use(&account.id, &account.label, &home, cx) {
                    return this.fail(anyhow::anyhow!(why), cx);
                }
                let provider = account.provider;
                let removed = home.clone();
                Self::work(
                    cx,
                    move || {
                        ensure!(
                            !crate::hosted::any_under_account(&home)?,
                            "{}",
                            tr!(
                                "An agent in the background is running under {account}. Stop it first.",
                                account = account.label
                            )
                        );
                        sign_out(&account);
                        // The sign-in first: an entry that is left can be
                        // removed again, a sign-in nobody lists cannot.
                        accounts::delete_home(&root, &account)?;
                        let mut was_in_use = false;
                        let read = change(|accounts| {
                            was_in_use = take_out(accounts, &account);
                            Ok(())
                        })?;
                        Ok((read, was_in_use))
                    },
                    move |this, (read, was_in_use), cx| {
                        this.show(read, cx);
                        agent_usage::account_removed(provider, removed, was_in_use, cx);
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
            (None, _) => t("Not signed in, as far as Zode can tell").to_string(),
        };
        let title: SharedString = account.map_or_else(
            || t("The sign-in your CLI has now").into(),
            |account| account.label.clone().into(),
        );
        let usage = agent_usage::account_usage(provider, id.as_deref(), cx)
            .map(|usage| usage_of(provider, id.clone(), &key, &usage, cx));
        // Only the account in use has a reset to use.
        let reset = agent_usage::reset_button(provider, id.as_deref(), cx).map(|button| {
            agent_usage::reset_control(
                format!("accounts-use-reset-{key}"),
                &button,
                move |_, window, cx| agent_usage::use_reset(provider, window, cx),
            )
        });
        let actions =
            h_flex()
                .gap_1()
                .children(usage)
                .children(reset)
                .when_some(account.cloned(), |actions, account| {
                    let to_remove = account.clone();
                    actions
                        .child(
                            Button::new(SharedString::from(format!("sign-in-{key}")), t("Sign In"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    sign_in(
                                        this.workspace.clone(),
                                        SignIn::WithUsage(account.clone()),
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
                        Button::new(SharedString::from(format!("use-{key}")), t("Use"))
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
                title.child(Chip::new(t("In use")).label_color(Color::Success))
            });
        row(
            agent_glyph(agent_of(provider)),
            title,
            Some(detail.into()),
            actions,
        )
    }
}

/// What an account's card says of its usage, and the way to read it again.
fn usage_of(
    provider: Provider,
    id: Option<String>,
    key: &str,
    usage: &AccountUsage,
    cx: &App,
) -> Div {
    let gauge = format!("accounts-usage-{key}");
    let refresh = format!("accounts-usage-refresh-{key}");
    let tooltip = match provider {
        Provider::Claude => t("Refresh Claude usage"),
        Provider::Codex => t("Refresh Codex usage"),
    };
    h_flex()
        .gap_1()
        .child(
            div()
                .debug_selector(move || gauge)
                .child(agent_usage::account_summary(key, usage, cx)),
        )
        .children(usage.offers_refresh().then(|| {
            let button = IconButton::new(
                SharedString::from(format!("refresh-usage-{key}")),
                IconName::RotateCw,
            )
            .icon_size(IconSize::Small)
            .icon_color(Color::Muted)
            .loading(usage.is_reading())
            .tooltip(Tooltip::text(tooltip))
            .on_click(move |_, _, cx| {
                agent_usage::refresh_account_usage(provider, id.as_deref(), cx)
            });
            div().debug_selector(move || refresh).child(button)
        }))
}

/// Has Codex drop a sign-in it keeps outside the account's home. The account is
/// removed whether or not that works. Blocking.
fn sign_out(account: &Account) {
    if account.provider != Provider::Codex {
        return;
    }
    // Without its CLI there is no way to, and mostly nothing to do.
    let Some(codex) = agent_usage::find_program("codex") else {
        return;
    };
    accounts::sign_out_of_keyring(&accounts::root(), account, &codex, SIGN_OUT_LIMIT).log_err();
}

/// An account to be signed in to.
#[derive(Clone)]
enum SignIn {
    WithUsage(Account),
    Separate(separate_accounts::Account),
}

impl SignIn {
    fn agent(&self) -> &'static str {
        match self {
            Self::WithUsage(account) => agent_of(account.provider),
            Self::Separate(account) => account_launch::separate::agent_of(account.cli),
        }
    }

    fn cli_name(&self) -> &'static str {
        match self {
            Self::WithUsage(account) => name(account.provider),
            Self::Separate(account) => account_launch::separate::name(account.cli),
        }
    }

    fn id(&self) -> &str {
        match self {
            Self::WithUsage(account) => &account.id,
            Self::Separate(account) => &account.id,
        }
    }

    fn label(&self) -> &str {
        match self {
            Self::WithUsage(account) => &account.label,
            Self::Separate(account) => &account.label,
        }
    }

    /// `has_private_server` for an OpenCode that would have a server running in
    /// the background, the user's own, sign in instead.
    fn args(&self, has_private_server: bool) -> Vec<&'static str> {
        let args = match self {
            Self::WithUsage(account) => account.provider.sign_in_args(),
            Self::Separate(account) => account.cli.sign_in_args(),
        };
        let mut args = args.to_vec();
        args.extend(has_private_server.then_some("--standalone"));
        args
    }

    /// Blocking.
    fn prepare(&self) -> Result<account_launch::AccountLaunch> {
        match self {
            Self::WithUsage(account) => account_launch::prepare_account(account),
            Self::Separate(account) => account_launch::separate::prepare_account(account),
        }
    }
}

/// Opens a terminal in which the CLI signs in under `account`. What is typed
/// there goes to the CLI and nowhere else.
fn sign_in(
    workspace: WeakEntity<Workspace>,
    account: SignIn,
    window: gpui::AnyWindowHandle,
    cx: &mut Context<AccountsPage>,
) {
    cx.spawn(async move |this, cx| {
        let opened = open_sign_in(&workspace, account, window, cx).await;
        this.update(cx, |this, cx| match opened {
            Ok(()) => {
                this.reload(cx);
                agent_usage::list_accounts_again(cx);
            }
            Err(error) => this.fail(error, cx),
        })
        .ok();
    })
    .detach();
}

async fn open_sign_in(
    workspace: &WeakEntity<Workspace>,
    account: SignIn,
    window: gpui::AnyWindowHandle,
    cx: &mut gpui::AsyncApp,
) -> Result<()> {
    let agent = AgentId::new(account.agent());
    let (is_local, store) = workspace.read_with(cx, |workspace, cx| {
        let project = workspace.project().read(cx);
        (project.is_local(), project.agent_server_store().clone())
    })?;
    ensure!(
        is_local,
        t("Accounts are kept on this machine: sign in from a local project")
    );
    let binary = store
        .update(cx, |store, cx| store.resolve_agent_binary(&agent, cx))
        .await?;
    let AgentBinary::Found(binary) = binary else {
        anyhow::bail!(tr_message!(
            "{cli_name}'s command is not installed",
            cli_name = account.cli_name()
        ));
    };
    let has_private_server = agent.as_ref() == project::OPENCODE_AGENT_ID && {
        let version = store.update(cx, |store, cx| store.opencode_version(&agent, &binary, cx));
        crate::agent_browser_launch::opencode_standalone_from_probe(version.await)
    };
    // Until the terminal has ended: its account cannot be removed meanwhile.
    let _signing_in = cx.update(|cx| account_launch::signing_in(account.id(), cx));
    let launch = cx
        .background_spawn({
            let account = account.clone();
            async move { account.prepare() }
        })
        .await?;
    let task = account_launch::sign_in_task(
        account.id(),
        account.label(),
        Path::new(&binary),
        &account.args(has_private_server),
        launch,
    );
    let finished = cx.update_window(window, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.spawn_in_terminal(task, window, cx)
        })
    })??;
    finished.await.transpose()?;
    Ok(())
}

/// Whether Claude is asked for its usage at all, or only heard from a running
/// session.
fn claude_usage_switch(cx: &App) -> Div {
    let on = StatusBarSettings::get_global(cx).claude_usage_polling;
    let switch = SwitchField::new(
        "claude-usage-polling",
        Some(t("Check Claude usage")),
        Some(
            t("Use your Claude Code login to check usage, credits and inactive accounts. Turn off \
             for terminal readings only.")
                .into(),
        ),
        on,
        |state, _, cx| {
            let on = state.selected();
            settings::update_settings_file(<dyn fs::Fs>::global(cx), cx, move |content, _| {
                content
                    .status_bar
                    .get_or_insert_default()
                    .claude_usage_polling = Some(on);
            });
        },
    );
    form()
        .debug_selector(|| "accounts-claude-polling".into())
        .child(switch)
}

impl Render for AccountsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = page(
            t("Accounts"),
            t(
                "Agents opened from now on in local projects run under the account in use. \
             Claude Code and Codex accounts share sessions, skills and settings.",
            ),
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
            if provider == Provider::Claude {
                rows.push(claude_usage_switch(cx).into_any_element());
            }
            body = body.child(section(name(provider)).child(card(rows, cx)));
        }
        for section in self.render_separate(cx) {
            body = body.child(section);
        }
        let this = cx.weak_entity();
        let switch = SwitchField::new(
            "auto-switch",
            Some(t("Switch when the account in use runs out")),
            Some(
                t(
                    "New sessions of Claude Code and Codex, and running ones that reach the limit, \
                 go on under the account with the most left.",
                )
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
            section(t("Add an account")).child(card(
                [form()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(self.label.clone()))
                            .children(Provider::ALL.map(|provider| {
                                Button::new(
                                    SharedString::from(format!("add-{provider:?}")),
                                    tr!("Add {provider}", provider = name(provider)),
                                )
                                .style(ButtonStyle::Filled)
                                .on_click(cx.listener(
                                    move |this, _, window, cx| this.add(provider, window, cx),
                                ))
                            })),
                    )
                    .child(self.render_add_separate(cx))
                    .child(muted(t(
                        "A terminal opens in which the CLI signs in. Zode does not see what you \
                         type there. Check that your plan's terms allow using several accounts.",
                    )))],
                cx,
            )),
        )
        .child(section(t("When a limit is reached")).child(card([form().child(switch)], cx)))
        .child(self.usage_sources.clone())
    }
}

#[cfg(test)]
#[path = "accounts_page_tests.rs"]
mod tests;
