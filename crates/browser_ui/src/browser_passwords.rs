//! Saved passwords: offered to be saved when a page signs in with one, and
//! filled in only when the user picks one. All of it is off until
//! `browser.password_manager` is turned on.

use std::{
    collections::HashMap,
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, Result, anyhow};
use browser_data::{Login, ProfileId, Vault, Zeroizing, origin_of};
use futures::{FutureExt as _, future::Shared, lock::Mutex};
use gpui::{App, AppContext as _, AsyncApp, Context, Entity, Global, SharedString, Task};
use i18n::{Message, error_text, mark, t, tr};
use serde::Deserialize;
use settings::Settings as _;
use ui::{ContextMenu, PopoverMenu, Tooltip, prelude::*};
use workspace::Workspace;

use crate::{
    browser_manager, browser_settings::BrowserSettings, browser_url::is_web_url,
    browser_view::BrowserView,
};

const CAPTURE: &str = include_str!("browser_passwords/capture.js");
const CAPTURE_TOKEN: &str = "__ZODE_SIGN_IN_TOKEN__";
const MESSAGE_PREFIX: &str = "zode:sign-in:";
const FILL: &str = include_str!("browser_passwords/fill.js");
const MAX_MESSAGE_BYTES: usize = 16 * 1024;
const MAX_FILL_ANSWER_BYTES: usize = 1024;
/// Where in Zode's data folder each profile has a vault of its own.
const FOLDER: &str = "browser-passwords";
/// What the vaults' key is kept under in the system's keychain.
const KEY_NAME: &str = "zode://browser-passwords";
const NO_KEY: &str = mark(
    "The system's keychain did not give Zode the key to your saved passwords. \
    Allow it to, then try again. They may have been saved by another build of Zode (Stable, \
    Preview, Dev) that keeps its key elsewhere. Only if the key is gone for good: delete the \
    folder browser-passwords in Zode's data folder to start over, which deletes that build's \
    passwords too.",
);
/// Tells that a key was made. A keychain that is refused answers like one that
/// has none, and making another key then would lock out who uses the first.
const KEY_MADE: &str = "key.made";
const REMOVED: &str = mark("The browser profile was removed before this could be saved in it.");

/// A name and password a page just signed in with.
#[derive(Clone, PartialEq)]
pub(crate) struct SignIn {
    pub(crate) origin: String,
    pub(crate) username: String,
    pub(crate) password: Zeroizing<String>,
}

impl fmt::Debug for SignIn {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SignIn")
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

/// The script that tells of sign-ins, signing its messages with `token`.
pub(crate) fn capture_script(token: &str) -> String {
    CAPTURE.replace(CAPTURE_TOKEN, token)
}

/// Reads what a page of this `token` says it signed in with. `page_url` is the
/// page's address as the webview gives it: a page has no say in which site a
/// password is for.
pub(crate) fn read_sign_in(message: &str, token: &str, page_url: &str) -> Option<SignIn> {
    #[derive(Deserialize)]
    struct Told {
        username: String,
        password: String,
    }
    let told = message
        .strip_prefix(MESSAGE_PREFIX)?
        .strip_prefix(token)?
        .strip_prefix(':')?;
    if told.len() > MAX_MESSAGE_BYTES {
        return None;
    }
    let told: Told = serde_json::from_str(told).ok()?;
    let password = Zeroizing::new(told.password);
    if password.is_empty() {
        return None;
    }
    Some(SignIn {
        origin: origin_of(page_url)?,
        username: told.username,
        password,
    })
}

type Opening = Shared<Task<Result<(), Arc<anyhow::Error>>>>;

/// What the button of a page has to list.
pub(crate) enum Listed {
    Logins(Vec<Login>),
    /// The vault is being opened: there is no telling yet.
    Opening,
    /// Why the vault is not open.
    Failed(SharedString),
}

/// The passwords saved in one profile.
pub(crate) struct Passwords {
    /// Zode's data folder, or nowhere at all in tests that need none.
    folder: Option<PathBuf>,
    profile: ProfileId,
    vault: Option<Arc<Mutex<Vault>>>,
    /// What the vault holds, to show without waiting for it.
    logins: Vec<Login>,
    opening: Option<Opening>,
    /// Why the vault could not be opened when that was last tried.
    problem: Option<SharedString>,
}

type Key = Shared<Task<Result<[u8; 32], Arc<anyhow::Error>>>>;

struct GlobalPasswords {
    /// Zode's data folder.
    folder: Option<PathBuf>,
    key: Option<Key>,
    of_profiles: HashMap<ProfileId, Entity<Passwords>>,
}

impl Global for GlobalPasswords {}

pub(crate) fn init(folder: Option<PathBuf>, cx: &mut App) {
    cx.set_global(GlobalPasswords {
        folder,
        key: None,
        of_profiles: HashMap::new(),
    });
}

/// The passwords saved in `profile`, which no other profile is offered.
pub(crate) fn of(profile: &ProfileId, cx: &mut App) -> Entity<Passwords> {
    let global = cx.global::<GlobalPasswords>();
    if let Some(passwords) = global.of_profiles.get(profile) {
        return passwords.clone();
    }
    let folder = global.folder.clone();
    let passwords = cx.new(|_| Passwords {
        folder,
        profile: profile.clone(),
        vault: None,
        logins: Vec::new(),
        opening: None,
        problem: None,
    });
    cx.global_mut::<GlobalPasswords>()
        .of_profiles
        .insert(profile.clone(), passwords.clone());
    passwords
}

/// Lets go of what was read for a profile that was removed.
pub(crate) fn forget(profile: &ProfileId, cx: &mut App) {
    cx.global_mut::<GlobalPasswords>()
        .of_profiles
        .remove(profile);
}

pub(crate) fn vault_file(folder: &Path, profile: &ProfileId) -> PathBuf {
    folder.join(FOLDER).join(profile.as_str())
}

/// The key all vaults are sealed with. It is asked for once for all profiles,
/// since each time may have the system ask the user.
fn shared_key(folder: PathBuf, cx: &mut App) -> Key {
    if let Some(key) = &cx.global::<GlobalPasswords>().key {
        return key.clone();
    }
    let key = cx
        .spawn(async move |cx| {
            let key = vault_key(folder, cx).await;
            if key.is_err() {
                cx.update(|cx| cx.global_mut::<GlobalPasswords>().key = None);
            }
            key.map_err(Arc::new)
        })
        .shared();
    cx.global_mut::<GlobalPasswords>().key = Some(key.clone());
    key
}

async fn vault_key(folder: PathBuf, cx: &mut AsyncApp) -> Result<[u8; 32]> {
    let read = async |cx: &mut AsyncApp| {
        let credentials = cx.update(|cx| zode_credentials_provider::global(cx));
        let Some((_, key)) = credentials.read_credentials(KEY_NAME, cx).await? else {
            return Ok(None);
        };
        <[u8; 32]>::try_from(key)
            .map(Some)
            .map_err(|_| anyhow!(mark("The key to your saved passwords is damaged.")))
    };
    let was_made = cx
        .background_spawn({
            let folder = folder.clone();
            async move { key_was_made(&folder) }
        })
        .await?;
    // No lock is held while the user may be asked: others would wait for the
    // answer, each with a thread.
    let key = read(cx).await?;
    if let Some(key) = key {
        if !was_made {
            cx.background_spawn(async move { note_key(&folder) })
                .await?;
        }
        return Ok(key);
    }
    anyhow::ensure!(!was_made, NO_KEY);
    let (turn, was_made) = cx
        .background_spawn({
            let folder = folder.clone();
            async move {
                let turn = browser_data::lock(&folder.join("key"))?;
                anyhow::Ok((turn, key_was_made(&folder)?))
            }
        })
        .await?;
    if was_made {
        // By another Zode, since this one looked.
        drop(turn);
        return read(cx).await?.context(NO_KEY);
    }
    let key = Vault::new_key()?;
    cx.update(|cx| zode_credentials_provider::global(cx))
        .write_credentials(KEY_NAME, "zode", &key, cx)
        .await
        .context(mark("The key could not be put in the system's keychain."))?;
    cx.background_spawn(async move { note_key(&folder) })
        .await?;
    drop(turn);
    Ok(key)
}

fn key_was_made(folder: &Path) -> std::io::Result<bool> {
    let kept = match std::fs::read_dir(folder) {
        Ok(kept) => kept,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    for entry in kept {
        let name = entry?.file_name();
        let is_vault = name.to_str().and_then(ProfileId::parse).is_some();
        if is_vault || name == KEY_MADE {
            return Ok(true);
        }
    }
    Ok(false)
}

fn note_key(folder: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(folder)?;
    std::fs::write(folder.join(KEY_MADE), "")
}

pub(crate) fn is_on(cx: &App) -> bool {
    BrowserSettings::get_global(cx).password_manager
}

impl Passwords {
    pub(crate) fn logins(&self) -> &[Login] {
        &self.logins
    }

    fn for_page(&self, url: &str) -> Vec<Login> {
        let origin = origin_of(url);
        self.logins
            .iter()
            .filter(|login| Some(&login.origin) == origin.as_ref())
            .cloned()
            .collect()
    }

    /// What is saved for the page at `url`, or why that cannot be told.
    pub(crate) fn listed_for(&mut self, url: &str, cx: &mut Context<Self>) -> Listed {
        if self.vault.is_some() {
            return Listed::Logins(self.for_page(url));
        }
        if let Some(problem) = &self.problem {
            return Listed::Failed(problem.clone());
        }
        // It may have been turned on after the page loaded.
        drop(self.open(cx));
        Listed::Opening
    }

    /// Opens the vault for a page that just loaded, so that its site's logins
    /// are there when asked for. After one failure only the user asks again: a
    /// keychain that was refused would otherwise ask at every page.
    pub(crate) fn open_for_page(&mut self, cx: &mut Context<Self>) {
        if self.problem.is_none() {
            // It goes on by itself; only its end is not waited for.
            drop(self.open(cx));
        }
    }

    /// Opens the vault, which may have the system ask the user for the key. A
    /// failure is not kept: the next one to ask tries again.
    pub(crate) fn open(&mut self, cx: &mut Context<Self>) -> Opening {
        if let Some(opening) = &self.opening {
            return opening.clone();
        }
        let (folder, profile) = (self.folder.clone(), self.profile.clone());
        let opening = cx
            .spawn(async move |this, cx| {
                let opened: Result<Vault> = async {
                    let folder = folder.context(mark("Passwords are not kept here."))?;
                    let key = cx
                        .update(|cx| shared_key(folder.join(FOLDER), cx))
                        .await
                        .map_err(|error| anyhow!(Message::of(&error)))?;
                    cx.background_spawn(async move {
                        let vault = Vault::open(vault_file(&folder, &profile), key)?;
                        // Another window, or another Zode, may remove it.
                        Ok(vault.checked(move || {
                            let is_removed = crate::browser_profiles::is_removed(&folder, &profile);
                            anyhow::ensure!(!is_removed, REMOVED);
                            Ok(())
                        }))
                    })
                    .await
                }
                .await;
                this.update(cx, |this, cx| {
                    let opened = opened.map(|vault| {
                        this.logins = vault.logins().to_vec();
                        this.vault = Some(Arc::new(Mutex::new(vault)));
                    });
                    this.problem = opened.as_ref().err().map(|error| error_text(error).into());
                    if this.problem.is_some() {
                        this.opening = None;
                    }
                    cx.notify();
                    opened.map_err(Arc::new)
                })
                .map_err(Arc::new)?
            })
            .shared();
        self.opening = Some(opening.clone());
        opening
    }

    pub(crate) fn change<R: Send + 'static>(
        &mut self,
        change: impl FnOnce(&mut Vault) -> Result<R> + Send + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<R>> {
        let opening = self.open(cx);
        cx.spawn(async move |this, cx| {
            opening
                .await
                .map_err(|error| anyhow!(Message::of(&error)))?;
            let vault = this
                .read_with(cx, |this, _| this.vault.clone())?
                .context(mark("The saved passwords are not open."))?;
            // Held until its outcome is on show, so that an earlier one cannot
            // take its place.
            let mut vault = vault.lock_owned().await;
            let (vault, changed) = cx
                .background_spawn(async move {
                    let changed = change(&mut vault);
                    (vault, changed)
                })
                .await;
            this.update(cx, |this, cx| {
                this.logins = vault.logins().to_vec();
                cx.notify();
            })?;
            changed
        })
    }
}

/// The bar that asks whether to save what a page just signed in with.
pub(crate) struct SaveOffer {
    sign_in: SignIn,
    /// The tab may be in another by the time it is answered.
    profile: ProfileId,
    /// Whether another password is saved for the same name.
    replaces: bool,
    problem: Option<SharedString>,
}

impl BrowserView {
    pub(crate) fn signed_in(&mut self, sign_in: SignIn, cx: &mut Context<Self>) {
        // It may have been turned off since the page was made.
        if !is_on(cx) {
            return;
        }
        let profile = self.profile.clone();
        let passwords = of(&profile, cx);
        // A keychain that was refused is asked again only by the user, who does
        // so with Save: a page can sign in as often as it likes.
        let opening = passwords.update(cx, |passwords, cx| {
            passwords.problem.is_none().then(|| passwords.open(cx))
        });
        cx.spawn(async move |this, cx| {
            // If they cannot be opened, saving says why.
            let opened = match opening {
                Some(opening) => opening.await.is_ok(),
                None => false,
            };
            this.update(cx, |this, cx| {
                if this.profile != profile {
                    return;
                }
                let known = passwords.read(cx).logins().iter().find(|login| {
                    login.origin == sign_in.origin && login.username == sign_in.username
                });
                if opened && known.is_some_and(|login| login.password == sign_in.password) {
                    return;
                }
                this.save_offer = Some(SaveOffer {
                    replaces: known.is_some(),
                    sign_in,
                    profile,
                    problem: None,
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn save_offered(&mut self, cx: &mut Context<Self>) {
        let Some(offer) = &self.save_offer else {
            return;
        };
        let sign_in = offer.sign_in.clone();
        let profile = offer.profile.clone();
        let saving = of(&profile, cx).update(cx, {
            let sign_in = sign_in.clone();
            move |passwords, cx| {
                passwords.change(
                    move |vault| vault.save(&sign_in.origin, &sign_in.username, &sign_in.password),
                    cx,
                )
            }
        });
        cx.spawn(async move |this, cx| {
            let saved = saving.await;
            this.update(cx, |this, cx| {
                // Another sign-in may be on offer by now.
                let Some(offer) = this
                    .save_offer
                    .as_mut()
                    .filter(|offer| offer.sign_in == sign_in)
                else {
                    return;
                };
                match saved {
                    Ok(()) => this.save_offer = None,
                    Err(error) => {
                        log::warn!("saving a password: {error:#}");
                        offer.problem = Some(error_text(&error).into());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn fill_login(&mut self, login: &Login, cx: &mut Context<Self>) {
        // Checked again by the script, in the page as it then is.
        if origin_of(&self.url).as_ref() != Some(&login.origin) {
            return;
        }
        let filled = self.run_page_script(&fill_script(login), MAX_FILL_ANSWER_BYTES, cx);
        cx.spawn(async move |this, cx| {
            let answer = filled.await;
            let problem = match answer {
                Ok(Some(answer)) if answer == "filled" => return,
                Ok(_) => t("This page has no sign-in form to fill in.").to_string(),
                Err(error) => tr!(
                    "Could not fill in the form: {error}",
                    error = error_text(&error)
                ),
            };
            this.update(cx, |this, cx| {
                this.notice = Some(problem.into());
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn render_save_offer(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let offer = self.save_offer.as_ref()?;
        let site = site_name(&offer.sign_in.origin);
        let name = &offer.sign_in.username;
        let question = match (offer.replaces, name.is_empty()) {
            (true, true) => tr!("Update the password for {site}?", site),
            (true, false) => tr!("Update the password of {name} for {site}?", name, site),
            (false, true) => tr!("Save the password for {site}?", site),
            (false, false) => tr!("Save the password of {name} for {site}?", name, site),
        };
        Some(
            crate::browser_view_render::page_bar(cx)
                .debug_selector(|| "browser-save-password".into())
                .child(Icon::new(IconName::LockOutlined).size(IconSize::Small))
                .child(match &offer.problem {
                    Some(problem) => Label::new(problem.clone())
                        .size(LabelSize::Small)
                        .color(Color::Error)
                        .truncate(),
                    None => Label::new(question).size(LabelSize::Small).truncate(),
                })
                .child(div().flex_1())
                .child(
                    Button::new("browser-save-password-yes", t("Save"))
                        .style(ButtonStyle::Filled)
                        .label_size(LabelSize::Small)
                        .on_click(cx.listener(|this, _, _, cx| this.save_offered(cx))),
                )
                .child(
                    Button::new("browser-save-password-no", t("Not Now"))
                        .label_size(LabelSize::Small)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.save_offer = None;
                            cx.notify();
                        })),
                ),
        )
    }

    /// The button that lists the logins saved for the site on show.
    pub(crate) fn render_passwords_button(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        if !is_on(cx) || !is_web_url(&self.url) || !self.has_live_page() {
            return None;
        }
        let tab = cx.weak_entity();
        Some(
            PopoverMenu::new("browser-passwords-menu")
                .trigger_with_tooltip(
                    IconButton::new("browser-passwords", IconName::LockOutlined)
                        .shape(ui::IconButtonShape::Square)
                        .icon_size(IconSize::Small),
                    Tooltip::text(t("Passwords for This Site")),
                )
                .anchor(gpui::Anchor::TopRight)
                .menu(move |window, cx| {
                    let tab = tab.clone();
                    let (url, profile) = tab
                        .read_with(cx, |tab, _| (tab.url.clone(), tab.profile.clone()))
                        .ok()?;
                    let passwords = of(&profile, cx);
                    let listed =
                        passwords.update(cx, |passwords, cx| passwords.listed_for(&url, cx));
                    let has_workspace = Workspace::for_window(window, cx).is_some();
                    Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                        let logins = match listed {
                            Listed::Logins(logins) if logins.is_empty() => {
                                menu = menu.label(t("No passwords saved for this site"));
                                logins
                            }
                            Listed::Logins(logins) => logins,
                            Listed::Opening => {
                                menu = menu.label(t("Opening your saved passwords…"));
                                Vec::new()
                            }
                            Listed::Failed(why) => {
                                // The whole of it is on the page that manages them.
                                let briefly = why.split_inclusive(". ").next().unwrap_or(&why);
                                menu = menu
                                    .label(t("Your saved passwords could not be opened"))
                                    .label(briefly.trim().to_string())
                                    .entry(t("Try Again"), None, move |_, cx| {
                                        passwords
                                            .update(cx, |passwords, cx| drop(passwords.open(cx)));
                                    });
                                Vec::new()
                            }
                        };
                        for login in logins {
                            let tab = tab.clone();
                            let name = if login.username.is_empty() {
                                t("Password without a name").to_string()
                            } else {
                                login.username.clone()
                            };
                            menu = menu.entry(name, None, move |_, cx| {
                                tab.update(cx, |tab, cx| tab.fill_login(&login, cx)).ok();
                            });
                        }
                        menu.when(has_workspace, |menu| {
                            menu.separator()
                                .entry(t("Manage Passwords…"), None, |window, cx| {
                                    browser_manager::open_page(
                                        browser_manager::Page::Passwords,
                                        window,
                                        cx,
                                    )
                                })
                        })
                    }))
                }),
        )
    }
}

/// Each value is written out by itself: to take them from a list, the page's own
/// idea of a list would be asked, before the script looks at which site it is on.
fn fill_script(login: &Login) -> Zeroizing<String> {
    let text = |value: &str| Zeroizing::new(serde_json::Value::from(value).to_string());
    let (origin, username) = (text(&login.origin), text(&login.username));
    let password = text(&login.password);
    Zeroizing::new(format!(
        "({FILL}\n)({}, {}, {})",
        *origin, *username, *password
    ))
}

pub(crate) fn site_name(origin: &str) -> &str {
    origin.strip_prefix("https://").unwrap_or(origin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        browser_view_tests::{add_tab, init_test, test_workspace},
        page_view::PageEvent,
    };
    use browser_data::profiles::Profiles;
    use gpui::{TestAppContext, UpdateGlobal as _, VisualTestContext};
    use settings::SettingsStore;

    fn turn_on(folder: &Path, cx: &mut TestAppContext) {
        cx.update(|cx| {
            init(Some(folder.to_path_buf()), cx);
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.browser.get_or_insert_default().password_manager = Some(true);
                });
            });
        });
    }

    fn sign_in(view: &Entity<BrowserView>, password: &str, cx: &mut VisualTestContext) {
        let sign_in = SignIn {
            origin: "https://a.test".into(),
            username: "me".into(),
            password: Zeroizing::new(password.into()),
        };
        view.update_in(cx, |view, window, cx| {
            view.handle_page_event(PageEvent::SignedIn(sign_in), window, cx)
        });
        cx.run_until_parked();
    }

    fn offered(view: &Entity<BrowserView>, cx: &VisualTestContext) -> Option<bool> {
        view.read_with(cx, |view, _| Some(view.save_offer.as_ref()?.replaces))
    }

    #[gpui::test]
    async fn a_sign_in_is_offered_once_and_saved_only_when_wanted(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let log = init_test(cx, false);
        turn_on(folder.path(), cx);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://a.test/login", cx);
        assert_eq!(log.borrow().sign_in_captures, [true]);

        sign_in(&view, "first", cx);
        assert_eq!(offered(&view, cx), Some(false));
        assert!(cx.update(|_, cx| of(&ProfileId::default(), cx).read(cx).logins().is_empty()));

        view.update(cx, |view, cx| view.save_offered(cx));
        cx.run_until_parked();
        assert_eq!(offered(&view, cx), None);

        sign_in(&view, "first", cx);
        assert_eq!(offered(&view, cx), None, "it is saved already");
        sign_in(&view, "second", cx);
        assert_eq!(offered(&view, cx), Some(true));
        view.update(cx, |view, cx| view.save_offered(cx));
        cx.run_until_parked();
        cx.update(|_, cx| {
            let passwords = of(&ProfileId::default(), cx).read(cx);
            assert_eq!(passwords.logins().len(), 1);
            assert_eq!(passwords.logins()[0].password.as_str(), "second");
        });
    }

    #[gpui::test]
    async fn nothing_is_watched_or_offered_while_it_is_off(cx: &mut TestAppContext) {
        let log = init_test(cx, false);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://a.test/login", cx);

        sign_in(&view, "first", cx);

        assert_eq!(log.borrow().sign_in_captures, [false]);
        assert_eq!(offered(&view, cx), None);
    }

    #[gpui::test]
    async fn a_password_goes_only_into_a_page_of_its_own_site(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let log = init_test(cx, false);
        turn_on(folder.path(), cx);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://a.test/login", cx);
        let saving = cx.update(|_, cx| {
            of(&ProfileId::default(), cx).update(cx, |passwords, cx| {
                passwords.change(|vault| vault.save("https://a.test", "me", "pw\"'"), cx)
            })
        });
        saving.await.unwrap();
        let login = cx.update(|_, cx| {
            of(&ProfileId::default(), cx)
                .read(cx)
                .for_page("https://a.test/x")[0]
                .clone()
        });
        assert!(cx.update(|_, cx| {
            of(&ProfileId::default(), cx)
                .read(cx)
                .for_page("https://b.test/")
                .is_empty()
        }));
        let scripts = log.borrow().scripts.len();

        log.borrow_mut()
            .script_replies
            .push_back("\"filled\"".into());
        view.update(cx, |view, cx| view.fill_login(&login, cx));
        cx.run_until_parked();
        assert_eq!(log.borrow().scripts.len(), scripts + 1);
        assert!(log.borrow().scripts[scripts].contains(r#")("https://a.test", "me", "pw\"'")"#));
        assert_eq!(view.read_with(cx, |view, _| view.notice.clone()), None);

        log.borrow_mut().script_replies.push_back("null".into());
        view.update(cx, |view, cx| view.fill_login(&login, cx));
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| view.notice.is_some()));

        view.update_in(cx, |view, window, cx| {
            view.navigate("https://b.test/".into(), window, cx)
        });
        cx.run_until_parked();
        let scripts = log.borrow().scripts.len();
        view.update(cx, |view, cx| view.fill_login(&login, cx));
        cx.run_until_parked();
        assert_eq!(log.borrow().scripts.len(), scripts);
    }

    #[gpui::test]
    async fn a_profile_is_offered_only_its_own_passwords(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        init_test(cx, false);
        turn_on(folder.path(), cx);
        let list = folder.path().join("browser-profiles.json");
        let (_, work) = Profiles::change(&list, |profiles| profiles.create("Work")).unwrap();
        // The keychain of tests keeps nothing, so both open before one is saved.
        for profile in [&ProfileId::default(), &work] {
            let opening =
                cx.update(|cx| of(profile, cx).update(cx, |passwords, cx| passwords.open(cx)));
            opening.await.unwrap();
        }
        let saving = cx.update(|cx| {
            of(&work, cx).update(cx, |passwords, cx| {
                passwords.change(|vault| vault.save("https://a.test", "boss", "pw"), cx)
            })
        });
        saving.await.unwrap();

        cx.update(|cx| {
            let known = |profile: &ProfileId, cx: &mut App| {
                of(profile, cx).read(cx).for_page("https://a.test").len()
            };
            assert_eq!(known(&work, cx), 1);
            assert_eq!(known(&ProfileId::default(), cx), 0);
        });
        assert!(vault_file(folder.path(), &work).is_file());
        assert!(!vault_file(folder.path(), &ProfileId::default()).exists());

        // As another Zode does, which this one is not told of.
        Profiles::change(&list, |profiles| profiles.remove(&work)).unwrap();
        std::fs::remove_file(vault_file(folder.path(), &work)).unwrap();
        let saving = cx.update(|cx| {
            of(&work, cx).update(cx, |passwords, cx| {
                passwords.change(|vault| vault.save("https://a.test", "late", "pw"), cx)
            })
        });
        assert!(saving.await.unwrap_err().to_string().contains("removed"));
        assert!(!vault_file(folder.path(), &work).exists());
    }

    #[gpui::test]
    async fn a_keychain_without_the_key_it_was_given_gets_no_other(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        init_test(cx, false);
        turn_on(folder.path(), cx);
        let work = ProfileId::parse("0123456789abcdef").unwrap();
        let open = |profile: &ProfileId, cx: &mut TestAppContext| {
            cx.update(|cx| of(profile, cx).update(cx, |passwords, cx| passwords.open(cx)))
        };
        // Both wait for the one key, and neither for the other.
        let (first, second) = (open(&ProfileId::default(), cx), open(&work, cx));
        first.await.unwrap();
        second.await.unwrap();
        assert!(folder.path().join(FOLDER).join(KEY_MADE).is_file());

        // As in another Zode: the keychain of tests keeps nothing, which is
        // also how one that is refused answers. Nothing was saved yet.
        turn_on(folder.path(), cx);
        let refused = open(&work, cx).await.unwrap_err().to_string();
        assert!(refused.contains("keychain"));
        // Another build of Zode keeps its key elsewhere: deleting the folder
        // on this advice must not be a surprise to who uses that one.
        for named in ["Stable", "Preview", "Dev", "that build's passwords too"] {
            assert!(refused.contains(named), "{named} in {refused}");
        }
        let asked_again = open(&work, cx).await;
        assert!(asked_again.is_err());

        std::fs::remove_dir_all(folder.path().join(FOLDER)).unwrap();
        open(&work, cx)
            .await
            .expect("the message says how to start over");
    }

    #[gpui::test]
    async fn a_page_cannot_have_a_refused_keychain_ask_again(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let vault = vault_file(folder.path(), &ProfileId::default());
        std::fs::create_dir_all(vault.parent().unwrap()).unwrap();
        std::fs::write(&vault, "kept").unwrap();
        init_test(cx, false);
        turn_on(folder.path(), cx);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://a.test/login", cx);
        let is_asked = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| of(&ProfileId::default(), cx).read(cx).opening.is_some())
        };
        let opening = cx.update(|_, cx| {
            of(&ProfileId::default(), cx).update(cx, |passwords, cx| passwords.open(cx))
        });
        assert!(opening.await.is_err());
        assert!(!is_asked(cx));

        view.update(cx, |view, cx| {
            let told = r#"zode:sign-in:tok:{"username":"me","password":"pw"}"#;
            view.signed_in(read_sign_in(told, "tok", "https://a.test").unwrap(), cx);
        });
        assert!(!is_asked(cx));
        cx.run_until_parked();
        assert!(offered(&view, cx).is_some(), "saving says why it cannot");
    }

    /// "None saved" is said only of a vault that was opened and looked into.
    #[gpui::test]
    async fn the_button_says_why_it_has_no_passwords_to_list(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let vault = vault_file(folder.path(), &ProfileId::default());
        std::fs::create_dir_all(vault.parent().unwrap()).unwrap();
        std::fs::write(&vault, "kept").unwrap();
        init_test(cx, false);
        turn_on(folder.path(), cx);
        let passwords = cx.update(|cx| of(&ProfileId::default(), cx));
        let listed = |cx: &mut TestAppContext| {
            passwords.update(cx, |passwords, cx| {
                passwords.listed_for("https://a.test/login", cx)
            })
        };

        // Turned on after the page loaded: nobody has opened them yet.
        assert!(matches!(listed(cx), Listed::Opening));
        cx.run_until_parked();
        let Listed::Failed(why) = listed(cx) else {
            panic!("a vault that could not be opened has not been looked into");
        };
        assert!(why.contains("keychain"), "{why}");
        let is_asked = passwords.read_with(cx, |passwords, _| passwords.opening.is_some());
        assert!(
            !is_asked,
            "only the user has a refused keychain asked again"
        );

        std::fs::remove_dir_all(folder.path().join(FOLDER)).unwrap();
        let opening = passwords.update(cx, |passwords, cx| passwords.open(cx));
        opening.await.unwrap();
        assert!(matches!(listed(cx), Listed::Logins(logins) if logins.is_empty()));
    }

    #[gpui::test]
    async fn a_sign_in_is_saved_in_the_profile_it_was_made_in(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        init_test(cx, false);
        turn_on(folder.path(), cx);
        let (workspace, cx) = test_workspace(cx).await;
        let view = add_tab(&workspace, "https://a.test/login", cx);

        view.update_in(cx, |view, window, cx| {
            let told = r#"zode:sign-in:tok:{"username":"me","password":"pw"}"#;
            view.signed_in(read_sign_in(told, "tok", "https://a.test").unwrap(), cx);
            let work = ProfileId::parse("0123456789abcdef").unwrap();
            view.set_profile(work, window, cx);
        });
        cx.run_until_parked();

        assert_eq!(offered(&view, cx), None);
    }

    #[gpui::test]
    async fn a_vault_without_its_key_is_left_alone(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let vault = vault_file(
            folder.path(),
            &ProfileId::parse("0123456789abcdef").unwrap(),
        );
        std::fs::create_dir_all(vault.parent().unwrap()).unwrap();
        std::fs::write(&vault, "kept").unwrap();
        init_test(cx, false);
        turn_on(folder.path(), cx);

        let opening = cx.update(|cx| {
            of(&ProfileId::default(), cx).update(cx, |passwords, cx| passwords.open(cx))
        });
        assert!(opening.await.unwrap_err().to_string().contains("keychain"));
        assert_eq!(std::fs::read_to_string(&vault).unwrap(), "kept");
        cx.update(|cx| {
            of(&ProfileId::default(), cx).update(cx, |passwords, cx| {
                passwords.open_for_page(cx);
                assert!(passwords.opening.is_none(), "a page does not ask again");
            })
        });
    }

    #[test]
    fn a_sign_in_is_for_the_page_it_came_from_and_needs_its_token() {
        let message =
            r#"zode:sign-in:tok:{"username":"me","password":"pw","origin":"https://bank.test"}"#;
        let read = read_sign_in(message, "tok", "https://a.test:8443/login?x").unwrap();
        assert_eq!(read.origin, "https://a.test:8443");
        assert_eq!(
            (read.username.as_str(), read.password.as_str()),
            ("me", "pw")
        );
        assert!(!format!("{read:?}").contains("pw"));

        assert!(read_sign_in(message, "other", "https://a.test").is_none());
        assert!(read_sign_in(message, "tok", "file:///a.html").is_none());
        let empty = r#"zode:sign-in:tok:{"username":"me","password":""}"#;
        assert!(read_sign_in(empty, "tok", "https://a.test").is_none());
        let long = format!(
            r#"zode:sign-in:tok:{{"username":"","password":"{}"}}"#,
            "x".repeat(MAX_MESSAGE_BYTES)
        );
        assert!(read_sign_in(&long, "tok", "https://a.test").is_none());
    }

    #[test]
    fn the_capture_script_signs_with_the_token_of_its_page() {
        let script = capture_script("abc");
        assert!(script.contains("zode:sign-in:abc:") && !script.contains(CAPTURE_TOKEN));
    }
}
