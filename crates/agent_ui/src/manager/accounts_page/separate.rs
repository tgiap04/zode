//! The accounts of the CLIs that keep each account's sessions apart. They have
//! no usage to show, no limit to follow and no part in switching.

use agent_toolkit::separate_accounts::{Account, Accounts, Cli};

use super::*;
use crate::account_launch::separate::{agent_of, name};
use i18n::{mark, t, tr};

fn read() -> Result<Accounts> {
    agent_toolkit::store::load(&separate_accounts::file())
}

fn change(change: impl FnOnce(&mut Accounts) -> Result<()>) -> Result<Accounts> {
    agent_toolkit::store::update(&separate_accounts::file(), change)
}

/// What removing an account takes with it, which for these is the sessions.
fn removal_detail(account: &Account) -> String {
    let name = name(account.cli);
    match account.cli {
        Cli::OpenCode | Cli::Devin => tr!(
            "Its sign-in and every session it ran are deleted from this computer, which cannot be \
             undone. The {name} account itself is not.",
            name
        ),
        Cli::Kimi => tr!(
            "Its sign-in, its settings and every session it ran are deleted from this computer, \
             which cannot be undone. The {name} account itself is not.",
            name
        ),
    }
}

impl AccountsPage {
    pub(super) fn reload_separate(&mut self, cx: &mut Context<Self>) {
        Self::work(cx, read, |this, accounts, _| this.separate = accounts);
    }

    fn select_separate(&mut self, cli: Cli, id: Option<String>, cx: &mut Context<Self>) {
        Self::work(
            cx,
            move || change(|accounts| accounts.select(cli, id.as_deref())),
            |this, accounts, _| this.separate = accounts,
        );
    }

    fn add_separate(&mut self, cli: Cli, window: &mut Window, cx: &mut Context<Self>) {
        let Some(label) = self.take_label(window, cx) else {
            return;
        };
        let workspace = self.workspace.clone();
        let handle = window.window_handle();
        Self::work(
            cx,
            move || {
                let mut added = None;
                let accounts = change(|accounts| {
                    added = Some(accounts.add(cli, &label));
                    Ok(())
                })?;
                Ok((accounts, added.context(mark("the account was not added"))?))
            },
            move |this, (accounts, account), cx| {
                this.separate = accounts;
                sign_in(workspace, SignIn::Separate(account), handle, cx);
            },
        );
    }

    fn remove_separate(&mut self, account: Account, window: &mut Window, cx: &mut Context<Self>) {
        let home = match separate_accounts::home(&accounts::root(), &account) {
            Ok(home) => home,
            Err(error) => return self.fail(error, cx),
        };
        if let Some(why) = account_launch::in_use(&account.id, &account.label, &home, cx) {
            return self.fail(anyhow::anyhow!(why), cx);
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            &tr!("Remove the account {label}?", label = account.label),
            Some(&removal_detail(&account)),
            &[
                gpui::PromptButton::new(t("Remove")),
                gpui::PromptButton::cancel(t("Cancel")),
            ],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update(cx, |this, cx| {
                // One can have been opened while the question was.
                if let Some(why) = account_launch::in_use(&account.id, &account.label, &home, cx) {
                    return this.fail(anyhow::anyhow!(why), cx);
                }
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
                        // The home first: an entry that is left can be removed
                        // again, a sign-in nobody lists cannot.
                        separate_accounts::delete_home(&accounts::root(), &account)?;
                        change(|accounts| {
                            accounts.remove(&account.id);
                            Ok(())
                        })
                    },
                    |this, accounts, cx| {
                        this.separate = accounts;
                        // Its sessions are listed until the stores are read.
                        crate::SessionStore::global(cx).update(cx, |store, cx| store.refresh(cx));
                    },
                );
            })
            .ok();
        })
        .detach();
    }

    fn render_separate_account(
        &self,
        cli: Cli,
        account: Option<&Account>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = account.map(|account| account.id.clone());
        let key = id.clone().unwrap_or_else(|| format!("own:{cli:?}"));
        let selected = self.separate.selected(cli).map(|account| &account.id) == id.as_ref();
        let (title, detail): (SharedString, &str) = match account {
            Some(account) => (
                account.label.clone().into(),
                t("Its sign-in and sessions are kept by Zode"),
            ),
            None => (
                t("The sign-in your CLI has now").into(),
                t("Its sessions stay where the CLI keeps them"),
            ),
        };
        let actions = h_flex()
            .gap_1()
            .when_some(account.cloned(), |actions, account| {
                let to_remove = account.clone();
                actions
                    .child(
                        Button::new(SharedString::from(format!("sign-in-{key}")), t("Sign In"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                sign_in(
                                    this.workspace.clone(),
                                    SignIn::Separate(account.clone()),
                                    window.window_handle(),
                                    cx,
                                )
                            })),
                    )
                    .child(
                        remove_button(&key).on_click(cx.listener(move |this, _, window, cx| {
                            this.remove_separate(to_remove.clone(), window, cx)
                        })),
                    )
            })
            .when(!selected, |actions| {
                actions.child(
                    Button::new(SharedString::from(format!("use-{key}")), t("Use"))
                        .style(ButtonStyle::Filled)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_separate(cli, id.clone(), cx)
                        })),
                )
            });
        let title = h_flex()
            .gap_2()
            .child(Label::new(title).truncate())
            .when(selected, |title| {
                title.child(Chip::new(t("In use")).label_color(Color::Success))
            });
        let probe = format!("accounts-separate-{key}");
        div().debug_selector(move || probe).child(row(
            agent_glyph(agent_of(cli)),
            title,
            Some(detail.into()),
            actions,
        ))
    }

    /// A section for each CLI that has accounts: without any there is only the
    /// CLI's own sign-in, and nothing to choose.
    pub(super) fn render_separate(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let mut sections = Vec::new();
        for cli in offered() {
            let accounts: Vec<Account> = self.separate.of(cli).cloned().collect();
            if accounts.is_empty() {
                continue;
            }
            let mut rows = vec![
                self.render_separate_account(cli, None, cx)
                    .into_any_element(),
            ];
            for account in &accounts {
                rows.push(
                    self.render_separate_account(cli, Some(account), cx)
                        .into_any_element(),
                );
            }
            sections.push(section(name(cli)).child(card(rows, cx)));
        }
        sections
    }

    pub(super) fn render_add_separate(&self, cx: &mut Context<Self>) -> Div {
        let names = offered().map(name).collect::<Vec<_>>();
        v_flex()
            .gap_2()
            .child(h_flex().gap_2().flex_wrap().children(offered().map(|cli| {
                Button::new(
                    SharedString::from(format!("add-{cli:?}")),
                    tr!("Add {cli}", cli = name(cli)),
                )
                .on_click(
                    cx.listener(move |this, _, window, cx| this.add_separate(cli, window, cx)),
                )
            })))
            .child(muted(tr!("An account of {names} has sessions of its own: another account does not see them, and \
                 removing the account deletes them.", names = either(&names))))
    }
}

fn offered() -> impl Iterator<Item = Cli> {
    Cli::ALL.into_iter().filter(|cli| cli.has_accounts_here())
}

fn either(names: &[&str]) -> String {
    match names {
        [names @ .., last] if !names.is_empty() => {
            tr!("{names} or {last}", names = names.join(", "), last)
        }
        _ => names.concat(),
    }
}

#[cfg(test)]
#[path = "separate_tests.rs"]
mod tests;
