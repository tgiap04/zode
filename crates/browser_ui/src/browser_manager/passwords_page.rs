use std::time::Duration;

use anyhow::{Context as _, Result};
use browser_data::{CsvImport, Login, ProfileId, Vault, Zeroizing};
use fs::Fs;
use gpui::{
    App, ClipboardItem, Context, Entity, Global, PromptLevel, Render, SharedString, Subscription,
    Task, Window,
};
use i18n::{Message, mark, t, tr};
use ui::{SwitchField, Tooltip, prelude::*};
use ui_input::{
    InputField,
    manager_parts::{
        Fallible, card, empty, form, glyph, muted, page, redraw_on_edit, remove_button, row,
        section,
    },
};

use super::{OfProfile, TURNED, ask_for_path, leave_removed_profile, profile_picker};
use crate::{
    browser_passwords::{self, Passwords, site_name},
    browser_profiles,
};

/// Far more than anyone has, and little enough to read whole.
const MAX_CSV_BYTES: u64 = 20 * 1024 * 1024;
/// How long a copied password stays on the clipboard.
const CLIPBOARD_LIFETIME: Duration = Duration::from_secs(60);

pub(super) struct PasswordsPage {
    pub(super) profile: ProfileId,
    passwords: Entity<Passwords>,
    _passwords_changed: Subscription,
    filter: Entity<InputField>,
    pub(super) site: Entity<InputField>,
    pub(super) username: Entity<InputField>,
    pub(super) password: Entity<InputField>,
    pub(super) outcome: Option<SharedString>,
    problem: Option<SharedString>,
}

impl Fallible for PasswordsPage {
    fn problem(&mut self) -> &mut Option<SharedString> {
        &mut self.problem
    }
}

impl OfProfile for PasswordsPage {
    fn profile(&self) -> &ProfileId {
        &self.profile
    }

    fn turn_to_profile(&mut self, profile: ProfileId, _: &mut Window, cx: &mut Context<Self>) {
        self.passwords = browser_passwords::of(&profile, cx);
        self._passwords_changed = cx.observe(&self.passwords, |_, _, cx| cx.notify());
        self.profile = profile;
        self.outcome = None;
        self.problem = None;
        if browser_passwords::is_on(cx) {
            self.open(cx);
        }
        cx.notify();
    }

    fn clear_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for field in [&self.site, &self.username, &self.password] {
            field.update(cx, |field, cx| field.clear(window, cx));
        }
    }
}

impl PasswordsPage {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let profile = browser_profiles::global(cx)
            .read(cx)
            .list()
            .default_profile();
        let passwords = browser_passwords::of(&profile, cx);
        let page = Self {
            profile,
            _passwords_changed: cx.observe(&passwords, |_, _, cx| cx.notify()),
            passwords,
            filter: cx.new(|cx| {
                InputField::new(window, cx, t("Filter")).start_icon(IconName::MagnifyingGlass)
            }),
            site: cx.new(|cx| InputField::new(window, cx, "https://example.com")),
            username: cx.new(|cx| InputField::new(window, cx, t("Name or email"))),
            password: cx.new(|cx| InputField::new(window, cx, t("Password")).masked(true)),
            outcome: None,
            problem: None,
        };
        redraw_on_edit(&page.filter, window, cx);
        leave_removed_profile(window, cx);
        if browser_passwords::is_on(cx) {
            page.open(cx);
        }
        page
    }

    fn open(&self, cx: &mut Context<Self>) {
        let opening = self
            .passwords
            .update(cx, |passwords, cx| passwords.open(cx));
        cx.spawn(async move |this, cx| {
            if let Err(error) = opening.await {
                this.update(cx, |this, cx| {
                    this.fail(anyhow::anyhow!(Message::of(&error)), cx)
                })
                .ok();
            }
        })
        .detach();
    }

    fn turn_on(&mut self, on: bool, cx: &mut Context<Self>) {
        settings::update_settings_file(<dyn Fs>::global(cx), cx, move |content, _| {
            content.browser.get_or_insert_default().password_manager = Some(on);
        });
        if on {
            self.open(cx);
        }
    }

    fn change<R: Send + 'static>(
        &mut self,
        change: impl FnOnce(&mut Vault) -> Result<R> + Send + 'static,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, R, &mut Context<Self>) + 'static,
    ) {
        let changing = self
            .passwords
            .update(cx, |passwords, cx| passwords.change(change, cx));
        self.outcome = None;
        self.finish(changing, cx, then);
    }

    fn finish<R: 'static>(
        &mut self,
        changing: Task<Result<R>>,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, R, &mut Context<Self>) + 'static,
    ) {
        cx.spawn(async move |this, cx| {
            let changed = changing.await;
            this.update(cx, |this, cx| {
                match changed {
                    Ok(changed) => {
                        this.problem = None;
                        then(this, changed, cx);
                    }
                    Err(error) => this.fail(error, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let site = self.site.read(cx).text(cx).trim().to_string();
        let site = if site.contains("://") {
            site
        } else {
            format!("https://{site}")
        };
        let username = self.username.read(cx).text(cx);
        let password = Zeroizing::new(self.password.read(cx).text(cx));
        let adding = self.passwords.update(cx, |passwords, cx| {
            passwords.change(move |vault| vault.save(&site, &username, &password), cx)
        });
        self.outcome = None;
        cx.spawn_in(window, async move |this, cx| {
            let added = adding.await;
            this.update_in(cx, |this, window, cx| match added {
                Ok(()) => {
                    this.problem = None;
                    this.clear_fields(window, cx);
                    cx.notify();
                }
                Err(error) => this.fail(error, cx),
            })
            .ok();
        })
        .detach();
    }

    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = ask_for_path(false, t("Import"), cx);
        let profile = self.profile.clone();
        cx.spawn_in(window, async move |this, cx| {
            let path = path.await;
            this.update(cx, |this, cx| match path {
                Ok(Some(path)) => this.import_file(profile, path, cx),
                Ok(None) => {}
                Err(error) => this.fail(error, cx),
            })
            .ok();
        })
        .detach();
    }

    /// Imports the file chosen while the page was about `profile`.
    pub(super) fn import_file(
        &mut self,
        profile: ProfileId,
        path: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        if self.profile != profile {
            self.fail(anyhow::anyhow!(TURNED), cx);
            return;
        }
        self.change(
            move |vault| {
                let size = std::fs::metadata(&path)?.len();
                anyhow::ensure!(size <= MAX_CSV_BYTES, mark("This file is too large"));
                let text = std::fs::read_to_string(&path)
                    .map(Zeroizing::new)
                    .context(mark("This is not a CSV file of passwords"))?;
                vault.import_csv(&text)
            },
            cx,
            |this, import, _| this.outcome = Some(imported(&import)),
        )
    }

    pub(super) fn remove(&mut self, login: Login, window: &mut Window, cx: &mut Context<Self>) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &tr!(
                "Remove the password for {site}?",
                site = site_name(&login.origin)
            ),
            Some(t("Your account on the site is not changed.")),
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
                this.change(move |vault| vault.remove(&login.id), cx, |_, _, _| {})
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn copy_password(&mut self, password: Zeroizing<String>, cx: &mut Context<Self>) {
        // An earlier copy's take-back stays on its schedule when this write
        // fails: that password may still be on the clipboard.
        let item = ClipboardItem::new_string(password.to_string());
        if let Err(error) = cx.write_secret_to_clipboard(item) {
            self.fail(error.context(mark("The password could not be copied")), cx);
            return;
        }
        self.problem = None;
        take_back_later(password, cx);
        cx.notify();
    }

    fn render_login(&self, login: Login, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (to_copy, to_remove) = (login.password.clone(), login.clone());
        let name = if login.username.is_empty() {
            t("No name").to_string()
        } else {
            login.username.clone()
        };
        row(
            glyph(IconName::LockOutlined),
            Label::new(site_name(&login.origin).to_string()).truncate(),
            Some(name.into()),
            h_flex()
                .gap_1()
                .child(
                    IconButton::new(
                        SharedString::from(format!("copy-{}", login.id)),
                        IconName::Copy,
                    )
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Muted)
                    .tooltip(Tooltip::text(t("Copy Password")))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.copy_password(to_copy.clone(), cx)),
                    ),
                )
                .child(remove_button(&login.id).on_click(cx.listener(
                    move |this, _, window, cx| this.remove(to_remove.clone(), window, cx),
                ))),
        )
    }
}

/// The wait to take the password copied last off the clipboard. The app holds it,
/// so that closing the window, as one does to go and paste, does not end it, and
/// the next copy replaces it, so that the wait starts anew.
struct CopiedPassword {
    _take_back: Task<()>,
}

impl Global for CopiedPassword {}

/// Takes `password` back off the clipboard once its time is up, or when the app
/// quits, whichever comes first.
fn take_back_later(password: Zeroizing<String>, cx: &mut App) {
    let quit = cx.on_app_quit({
        let password = password.clone();
        move |cx| {
            take_back(&password, cx);
            std::future::ready(())
        }
    });
    let waiting = cx.spawn(async move |cx| {
        cx.background_executor().timer(CLIPBOARD_LIFETIME).await;
        cx.update(|cx| take_back(&password, cx));
        drop(quit);
    });
    cx.set_global(CopiedPassword {
        _take_back: waiting,
    });
}

/// Empties the clipboard only while it still holds exactly `password`: whatever
/// was copied since is the user's.
fn take_back(password: &str, cx: &mut App) {
    let still_there = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .is_some_and(|text| text == password);
    if still_there {
        cx.write_to_clipboard(ClipboardItem::new_string(String::new()));
    }
}

fn imported(import: &CsvImport) -> SharedString {
    let mut said = tr!(
        "{added} added, {updated} updated.",
        added = import.added,
        updated = import.updated
    );
    if import.unchanged > 0 {
        said.push_str(&tr!(
            " {count} were saved already.",
            count = import.unchanged
        ));
    }
    if import.skipped > 0 {
        said.push_str(&tr!(
            " {count} had no web address or no password.",
            count = import.skipped
        ));
    }
    said.push_str(t(
        " Delete the file now: anyone who opens it can read your passwords.",
    ));
    said.into()
}

impl Render for PasswordsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let on = browser_passwords::is_on(cx);
        let this = cx.weak_entity();
        let switch = SwitchField::new(
            "password-manager",
            Some(t("Offer to save and fill in passwords")),
            Some(
                t("Kept encrypted on this computer, with the key in your system's keychain. Takes \
                 effect for pages opened from now on.")
                    .into(),
            ),
            on,
            move |state, _, cx| {
                let on = state.selected();
                // Fails once the page is gone.
                this.update(cx, |this, cx| this.turn_on(on, cx)).ok();
            },
        );
        let page = page(
            t("Passwords"),
            t(
                "Asked for each time: a password goes into a page only when you pick it there. An \
             agent working in that tab can read what is filled in.",
            ),
            self.problem.as_ref(),
        )
        .child(card([form().child(switch)], cx));
        if !on {
            return page;
        }
        let page = page.child(
            h_flex()
                .gap_2()
                .child(Label::new(t("In the profile")))
                .child(profile_picker(self, window, cx)),
        );
        let logins = self.passwords.read(cx).logins().to_vec();
        let wanted = self.filter.read(cx).text(cx).trim().to_lowercase();
        let count = logins.len();
        let rows: Vec<_> = logins
            .into_iter()
            .filter(|login| {
                login.origin.to_lowercase().contains(&wanted)
                    || login.username.to_lowercase().contains(&wanted)
            })
            .map(|login| self.render_login(login, cx))
            .collect();
        let list = if rows.is_empty() {
            let (title, hint) = if count == 0 {
                (
                    t("No passwords yet"),
                    t("Sign in to a site in a browser tab, or add one below"),
                )
            } else {
                (
                    t("Nothing by that name"),
                    t("Change the filter to see the others"),
                )
            };
            empty(IconName::LockOutlined, title, hint, cx)
        } else {
            card(rows, cx)
        };
        page.child(
            v_flex()
                .gap_2()
                .child(
                    h_flex()
                        .justify_between()
                        .child(section(tr!("Saved ({count})", count)).flex_1())
                        .child(div().w(rems(14.)).child(self.filter.clone())),
                )
                .child(list),
        )
        .child(
            section(t("Add one")).child(card(
                [form().child(
                    h_flex()
                        .gap_2()
                        .on_action(
                            cx.listener(|this, _: &menu::Confirm, window, cx| this.add(window, cx)),
                        )
                        .children(
                            [&self.site, &self.username, &self.password]
                                .map(|field| div().flex_1().min_w_0().child(field.clone())),
                        )
                        .child(
                            Button::new("add-password", t("Add"))
                                .style(ButtonStyle::Filled)
                                .on_click(cx.listener(|this, _, window, cx| this.add(window, cx))),
                        ),
                )],
                cx,
            )),
        )
        .child(
            section(t("From another browser or password manager")).child(card(
                [form()
                    .child(
                        h_flex()
                            .gap_2()
                            .justify_between()
                            .child(muted(t(
                                "Export your passwords there as a CSV file, then choose it here.",
                            )))
                            .child(Button::new("import-passwords", t("Choose File…")).on_click(
                                cx.listener(|this, _, window, cx| this.import(window, cx)),
                            )),
                    )
                    .when_some(self.outcome.clone(), |form, outcome| {
                        form.child(Label::new(outcome).size(LabelSize::Small))
                    })],
                cx,
            )),
        )
    }
}
