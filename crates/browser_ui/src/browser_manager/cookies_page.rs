use std::path::PathBuf;

use anyhow::{Context as _, Result};
use browser_data::{
    Imported, InstalledBrowser, SiteFilter, installed_browsers, profiles::ProfileId, read_browser,
    read_file,
};
use gpui::{AppContext as _, Context, Entity, Render, SharedString, Window, http_client::Host};
use i18n::{t, tr, tr_plural};
use ui::{Callout, prelude::*};
use ui_input::{
    InputField,
    manager_parts::{Fallible, card, empty, form, glyph, muted, page, row, section},
};

use super::{OfProfile, TURNED, ask_for_path, leave_removed_profile, profile_picker};
use crate::browser_profiles;

pub(super) struct CookiesPage {
    /// Where the cookies go.
    profile: ProfileId,
    sites: Entity<InputField>,
    /// `None` until they have been looked for.
    browsers: Option<Vec<InstalledBrowser>>,
    importing: bool,
    pub(super) outcome: Option<SharedString>,
    problem: Option<SharedString>,
}

impl Fallible for CookiesPage {
    fn problem(&mut self) -> &mut Option<SharedString> {
        &mut self.problem
    }
}

impl OfProfile for CookiesPage {
    fn profile(&self) -> &ProfileId {
        &self.profile
    }

    fn turn_to_profile(&mut self, profile: ProfileId, _: &mut Window, cx: &mut Context<Self>) {
        self.profile = profile;
        self.outcome = None;
        self.problem = None;
        cx.notify();
    }
}

impl CookiesPage {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Tests have browsers of their own; this machine's are not theirs to read.
        if cfg!(not(test)) {
            Self::work(
                cx,
                || Ok(installed_browsers()),
                |this, browsers, _| this.browsers = Some(browsers),
            );
        }
        leave_removed_profile(window, cx);
        Self {
            profile: browser_profiles::global(cx)
                .read(cx)
                .list()
                .default_profile(),
            sites: cx
                .new(|cx| InputField::new(window, cx, t("All sites, or some: github.com, x.com"))),
            browsers: None,
            importing: false,
            outcome: None,
            problem: None,
        }
    }

    fn import_from_browser(
        &mut self,
        browser: InstalledBrowser,
        profile: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.import(
            move |sites| read_browser(&browser, profile, &sites),
            window,
            cx,
        );
    }

    fn import_from_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = ask_for_path(false, t("Import"), cx);
        let profile = self.profile.clone();
        cx.spawn_in(window, async move |this, cx| {
            let path = path.await;
            this.update_in(cx, |this, window, cx| match path {
                Ok(Some(path)) => this.import_file(profile, path, window, cx),
                Ok(None) => {}
                Err(error) => this.fail(error, cx),
            })
            .ok();
        })
        .detach();
    }

    /// Imports the file chosen for `profile`.
    pub(super) fn import_file(
        &mut self,
        profile: ProfileId,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.profile == profile {
            self.import(move |sites| read_file(&path, &sites), window, cx);
        } else {
            self.fail(anyhow::anyhow!(TURNED), cx);
        }
    }

    pub(super) fn import(
        &mut self,
        read: impl FnOnce(SiteFilter) -> Result<Imported> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.importing {
            return;
        }
        let sites = match sites_in(&self.sites.read(cx).text(cx)) {
            Ok(sites) => sites,
            Err(error) => {
                self.outcome = None;
                self.fail(error, cx);
                return;
            }
        };
        self.importing = true;
        self.outcome = None;
        self.problem = None;
        cx.notify();
        let profile = self.profile.clone();
        let read = cx.background_spawn(async move { read(sites) });
        cx.spawn_in(window, async move |this, cx| {
            let added: Result<SharedString> = async {
                let Imported { cookies, skipped } = read.await?;
                let found = cookies.len();
                let taken = if cookies.is_empty() {
                    0
                } else {
                    cx.update(|window, cx| {
                        browser_profiles::add_cookies(profile.clone(), cookies, window, cx)
                    })?
                    .await?
                };
                let name =
                    cx.update(|_, cx| browser_profiles::global(cx).read(cx).name(&profile))?;
                Ok(outcome(taken, found - taken, &skipped.sentences(), &name))
            }
            .await;
            this.update(cx, |this, cx| {
                this.importing = false;
                match added {
                    Ok(outcome) => this.outcome = Some(outcome),
                    Err(error) => this.fail(error, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

fn outcome(taken: usize, refused: usize, skipped: &[String], profile: &str) -> SharedString {
    let mut said = match taken {
        0 => t("No cookies were added.").to_string(),
        _ => tr_plural!(
            taken,
            "1 cookie is now in {profile}.",
            "{count} cookies are now in {profile}.",
            profile
        ),
    };
    if refused > 0 {
        said.push_str(&tr!(" The browser refused {refused}.", refused));
    }
    for sentence in skipped {
        said.push(' ');
        said.push_str(sentence);
    }
    if taken > 0 {
        said.push_str(t(" Reload a page to be signed in there."));
    }
    said.into()
}

/// The sites named in `text`, however they are parted, as hosts: people paste
/// whole addresses. Only a field left empty stands for every site.
fn sites_in(text: &str) -> Result<SiteFilter> {
    let sites = text
        .split([',', ';', ' ', '\n', '\t'])
        .filter(|written| !written.is_empty())
        .map(|written| {
            let site = written
                .split_once("://")
                .map_or(written, |(_, rest)| rest)
                .split(['/', ':', '?', '#'])
                .next()
                .unwrap_or_default();
            let site = site.strip_prefix("*.").unwrap_or(site);
            let site = site.strip_prefix('.').unwrap_or(site);
            // Cookies are kept under a name's ASCII form.
            let site = Host::parse(site)
                .ok()
                .map(|host| host.to_string())
                // One that ends every address of a country or kind is no site.
                .filter(|host| host == "localhost" || host.contains('.'));
            site.with_context(|| {
                format!(
                    "\u{201c}{written}\u{201d} is not a site. Write sites such as github.com, or \
                     leave the field empty for all of them."
                )
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(if sites.is_empty() {
        SiteFilter::All
    } else {
        SiteFilter::Only(sites)
    })
}

impl Render for CookiesPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut rows = Vec::new();
        for browser in self.browsers.iter().flatten() {
            for (index, profile) in browser.profiles.iter().enumerate() {
                let from = browser.clone();
                rows.push(row(
                    glyph(IconName::Public),
                    Label::new(format!("{} — {}", browser.label, profile.name)).truncate(),
                    profile.account.clone().map(SharedString::from),
                    Button::new(
                        SharedString::from(format!("import-{}-{index}", browser.label)),
                        t("Import"),
                    )
                    .disabled(self.importing)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.import_from_browser(from.clone(), index, window, cx)
                    })),
                ));
            }
        }
        page(
            t("Import Cookies"),
            t("Copies sign-ins from a browser on this computer, so pages here know you. Anyone who \
             has your cookies is signed in as you, and so is an agent that works in this profile."),
            self.problem.as_ref(),
        )
        .when_some(self.outcome.clone(), |page, outcome| {
            page.child(
                Callout::new()
                    .severity(Severity::Info)
                    .icon(IconName::Info)
                    .title(outcome),
            )
        })
        .child(card(
            [form()
                .child(
                    h_flex()
                        .gap_2()
                        .child(Label::new(t("Into the profile")))
                        .child(profile_picker(self, window, cx)),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(Label::new(t("For the sites")))
                        .child(div().flex_1().min_w_0().child(self.sites.clone())),
                )
                .when(self.importing, |form| {
                    form.child(muted(
                        t("Importing… Your system may ask for permission to read the browser's key."),
                    ))
                })],
            cx,
        ))
        .child(
            section(t("From a browser")).child(match &self.browsers {
                None => muted(t("Looking for browsers…")).into_any_element(),
                Some(_) if rows.is_empty() => empty(
                    IconName::Public,
                    t("No browser found"),
                    t("Chrome, Edge, Brave, Vivaldi, Chromium and Firefox are looked for"),
                    cx,
                )
                .into_any_element(),
                Some(_) => card(rows, cx).into_any_element(),
            }),
        )
        .child(
            section(t("From a file")).child(card(
                [row(
                    glyph(IconName::File),
                    Label::new(t("cookies.txt or JSON")),
                    Some(
                        t("What cookie export extensions write. The way in for cookies that newer \
                         versions of Chrome lock to themselves.")
                            .into(),
                    ),
                    Button::new("import-file", t("Choose File…"))
                        .disabled(self.importing)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.import_from_file(window, cx)),
                        ),
                )],
                cx,
            )),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sites_are_read_from_whatever_is_pasted() {
        assert_eq!(sites_in("  ").unwrap(), SiteFilter::All);
        assert_eq!(
            sites_in("*.github.com, https://x.com/home?a  localhost:3000").unwrap(),
            SiteFilter::Only(vec![
                "github.com".into(),
                "x.com".into(),
                "localhost".into()
            ])
        );
        assert_eq!(
            sites_in("m\u{fc}nchen.de .x.com").unwrap(),
            SiteFilter::Only(vec!["xn--mnchen-3ya.de".into(), "x.com".into()])
        );
        for unreadable in [
            ",https://",
            "github.com, *",
            "https://me@x.com/",
            "/",
            "com",
        ] {
            assert!(sites_in(unreadable).is_err(), "{unreadable}");
        }
    }

    #[test]
    fn the_outcome_says_what_went_in_and_why_the_rest_did_not() {
        assert_eq!(
            outcome(2, 1, &["3 cookies had already expired.".into()], "Work"),
            "2 cookies are now in Work. The browser refused 1. 3 cookies had already expired. \
             Reload a page to be signed in there."
        );
        assert_eq!(outcome(0, 0, &[], "Work"), "No cookies were added.");
    }
}
