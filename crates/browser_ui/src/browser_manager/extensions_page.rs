use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use browser_data::{
    Extension, download_url, install_crx, install_folder, profiles::ProfileId, store_id,
};
use futures::AsyncReadExt as _;
use gpui::{App, Context, Entity, PromptLevel, Render, SharedString, Task, WeakEntity, Window};
use http_client::{AsyncBody, HttpClient};
use i18n::{mark, t, tr, tr_message, translate};
use ui::prelude::*;
use ui_input::{
    InputField,
    manager_parts::{Fallible, card, empty, form, glyph, muted, page, remove_button, row, section},
};
use workspace::Workspace;

use super::{OfProfile, TURNED, ask_for_path, leave_removed_profile, profile_picker};
use crate::{browser_profiles, browser_view_render::extension_page, page_view::page_view_factory};

const EVERY_SITE: &str = mark("every site you visit");
/// The Web Store takes packages of up to 2 GB; the ones people use are far
/// smaller, and this is read into memory.
const MAX_PACKAGE_BYTES: u64 = 200 * 1024 * 1024;
const SITES_SHOWN: usize = 6;

/// An extension that was fetched, for the user to look at before it is added.
pub(super) struct Offered {
    extension: Extension,
    /// Deleted with everything in it when the user decides.
    folder: tempfile::TempDir,
}

pub(super) struct ExtensionsPage {
    workspace: WeakEntity<Workspace>,
    profile: ProfileId,
    pub(super) source: Entity<InputField>,
    pub(super) offered: Option<Offered>,
    busy: bool,
    problem: Option<SharedString>,
}

impl Fallible for ExtensionsPage {
    fn problem(&mut self) -> &mut Option<SharedString> {
        &mut self.problem
    }
}

impl OfProfile for ExtensionsPage {
    fn profile(&self) -> &ProfileId {
        &self.profile
    }

    fn turn_to_profile(&mut self, profile: ProfileId, _: &mut Window, cx: &mut Context<Self>) {
        self.profile = profile;
        self.offered = None;
        self.problem = None;
        self.reload(cx);
        cx.notify();
    }
}

impl ExtensionsPage {
    pub(super) fn new(
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let store = browser_profiles::global(cx);
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        let page = Self {
            workspace,
            profile: store.read(cx).list().default_profile(),
            source: cx.new(|cx| {
                InputField::new(
                    window,
                    cx,
                    t("A Chrome Web Store link or an extension's id"),
                )
            }),
            offered: None,
            busy: false,
            problem: None,
        };
        page.reload(cx);
        leave_removed_profile(window, cx);
        page
    }

    fn reload(&self, cx: &mut Context<Self>) {
        browser_profiles::global(cx)
            .update(cx, |store, cx| store.read_extensions(&self.profile, cx))
            .detach();
    }

    /// Shows what `job` comes to, unless the page is at another already.
    fn run<R: 'static>(
        &mut self,
        job: Task<Result<R>>,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, R, &mut Context<Self>) + 'static,
    ) {
        self.busy = true;
        self.problem = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let done = job.await;
            this.update(cx, |this, cx| {
                this.busy = false;
                match done {
                    Ok(done) => then(this, done, cx),
                    Err(error) => this.fail(error, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn fetch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The button is off then, and Enter is not.
        if self.busy {
            return;
        }
        let Some(id) = store_id(&self.source.read(cx).text(cx)) else {
            self.fail(
                anyhow::anyhow!(mark(
                    "That is not a link to an extension in the Chrome Web Store"
                )),
                cx,
            );
            return;
        };
        let client = cx.http_client();
        self.offered = None;
        let profile = self.profile.clone();
        let fetching = cx.spawn_in(window, async move |_, cx| {
            let version = |cx: &mut gpui::AsyncWindowContext| {
                cx.update(|_, cx| page_view_factory(cx)?.chromium_version())
            };
            let version = match version(cx)? {
                Some(version) => Some(version),
                // Some browsers say only once they run, which a page makes one do.
                None => {
                    let page =
                        cx.update(|window, cx| browser_profiles::page_of(profile, window, cx))?;
                    let _page = page.await?;
                    version(cx)?
                }
            };
            let version = version.context(mark("The browser did not say which version it is"))?;
            cx.background_spawn(async move {
                let bytes = download(client.as_ref(), &download_url(&id, &version)).await?;
                offer(|folder| install_crx(&bytes, &id, folder))
            })
            .await
        });
        let profile = self.profile.clone();
        let offering = self.read_installed_after(fetching, cx);
        self.run(offering, cx, move |this, offered, cx| {
            this.offer(profile, offered, cx)
        });
    }

    fn choose_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = ask_for_path(true, t("Choose"), cx);
        let profile = self.profile.clone();
        cx.spawn_in(window, async move |this, cx| {
            let path = path.await;
            this.update(cx, |this, cx| match path {
                Ok(Some(_)) if this.profile != profile => this.fail(anyhow::anyhow!(TURNED), cx),
                Ok(Some(path)) => this.offer_folder(path, cx),
                Ok(None) => {}
                Err(error) => this.fail(error, cx),
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn offer_folder(&mut self, source: PathBuf, cx: &mut Context<Self>) {
        self.offered = None;
        let copying =
            cx.background_spawn(async move { offer(|folder| install_folder(&source, folder)) });
        let profile = self.profile.clone();
        let offering = self.read_installed_after(copying, cx);
        self.run(offering, cx, move |this, offered, cx| {
            this.offer(profile, offered, cx)
        });
    }

    /// Shows what was fetched or copied for `profile`, unless the page is
    /// about another by now: agreed to here, it would go into that one.
    fn offer(&mut self, profile: ProfileId, offered: Offered, cx: &mut Context<Self>) {
        if self.profile == profile {
            self.offered = Some(offered);
        } else {
            self.fail(anyhow::anyhow!(TURNED), cx);
        }
    }

    pub(super) fn add_offered(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(offered) = self.offered.take() else {
            return;
        };
        let store = browser_profiles::global(cx);
        let Some(into) = store.read(cx).extensions_folder(&self.profile) else {
            self.fail(anyhow::anyhow!(mark("Extensions are not kept here")), cx);
            return;
        };
        let profile = self.profile.clone();
        let adding = cx.spawn(async move |_, cx| {
            let there = |cx: &mut gpui::AsyncApp| {
                store.update(cx, |store, cx| store.still_there(&profile, cx))
            };
            anyhow::ensure!(there(cx).await, browser_profiles::REMOVED);
            let kept = into.clone();
            let added = cx
                .background_spawn(async move {
                    let added = install_folder(&offered.extension.folder, &into);
                    drop(offered.folder);
                    added
                })
                .await?;
            if !there(cx).await {
                // Removed while this was copied: what deletes its data may
                // have been here before the copy was.
                cx.background_spawn(async move { browser_profiles::delete(&kept) })
                    .await
                    .context(mark("deleting the extensions of a removed profile"))?;
                anyhow::bail!(browser_profiles::REMOVED);
            }
            cx.update(|cx| browser_profiles::apply_extensions(profile, Some(added.id), cx))
                .await
        });
        self.run(adding, cx, |_, (), _| {});
        self.source.update(cx, |field, cx| field.clear(window, cx));
    }

    pub(super) fn remove(
        &mut self,
        extension: Extension,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let profile = self.profile.clone();
        let answer = window.prompt(
            PromptLevel::Warning,
            &tr!("Remove {name}?", name = extension.name),
            Some(t("What it kept in this profile goes with it.")),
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
                let removing = cx.spawn(async move |_, cx| {
                    cx.background_spawn(async move {
                        std::fs::remove_dir_all(&extension.folder)
                            .context(mark("Its files could not be deleted"))
                    })
                    .await?;
                    cx.update(|cx| browser_profiles::apply_extensions(profile, None, cx))
                        .await
                });
                this.run(removing, cx, |_, (), _| {})
            })
            .ok();
        })
        .detach();
    }

    fn open_page(&self, extension: &Extension, page: &str, window: &mut Window, cx: &mut App) {
        let url = extension_page(extension, page);
        let profile = self.profile.clone();
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.hide_modal(window, cx);
                crate::open_tab_in(profile, workspace, url, window, cx)
            })
            .ok();
    }

    /// Reads the installed ones again once `offering` is done, so that the offer
    /// can tell which it would replace, one another Zode added included.
    fn read_installed_after(
        &self,
        offering: Task<Result<Offered>>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Offered>> {
        let store = browser_profiles::global(cx);
        let profile = self.profile.clone();
        cx.spawn(async move |_, cx| {
            let offered = offering.await?;
            store
                .update(cx, |store, cx| store.read_extensions(&profile, cx))
                .await
                .context(mark("The profile's extensions could not be read."))?;
            Ok(offered)
        })
    }

    /// What the offer says when adding it would take the place of one the
    /// profile has.
    fn replacing(&self, offered: &Offered, cx: &App) -> Option<String> {
        let installed = browser_profiles::global(cx)
            .read(cx)
            .extensions(&self.profile)
            .iter()
            .find(|installed| installed.id == offered.extension.id)?;
        // One whose files cannot be read has no version, and its id for a name.
        Some(if installed.version.is_empty() {
            t(
                "Replaces an installed extension whose files could not be read, and takes over \
                 what it kept.",
            )
            .to_string()
        } else {
            tr!(
                "Replaces {name} {version}, which is installed in this profile, and takes over \
                 what it kept.",
                name = installed.name,
                version = installed.version
            )
        })
    }

    fn render_offered(
        &self,
        offered: &Offered,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let extension = &offered.extension;
        let wants = wanted_by(extension);
        form()
            .child(Label::new(format!(
                "{} {}",
                extension.name, extension.version
            )))
            .when_some(self.replacing(offered, cx), |form, replacing| {
                form.child(Label::new(replacing).color(Color::Warning))
            })
            .when(!extension.description.is_empty(), |form| {
                form.child(muted(extension.description.clone()))
            })
            .child(
                v_flex()
                    .id("extension-wants")
                    .gap_1()
                    .max_h(rems(12.))
                    .overflow_y_scroll()
                    .children(
                        wants
                            .into_iter()
                            .map(|want| Label::new(want).size(LabelSize::Small)),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("add-extension", t("Add Extension"))
                            .style(ButtonStyle::Filled)
                            .disabled(self.busy)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.add_offered(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("drop-extension", t("Cancel")).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.offered = None;
                                cx.notify();
                            },
                        )),
                    ),
            )
    }

    fn render_installed(
        &self,
        extension: Extension,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let key = extension.id.clone();
        let detail = installed_detail(&extension);
        let pages = [
            (t("Open"), extension.popup.clone()),
            (t("Options"), extension.options.clone()),
        ];
        let to_remove = extension.clone();
        row(
            glyph(IconName::Blocks),
            Label::new(extension.name.clone()).truncate(),
            Some(detail.into()),
            h_flex()
                .gap_1()
                .children(pages.into_iter().filter_map(|(label, page)| {
                    let (page, extension) = (page?, extension.clone());
                    Some(
                        Button::new(SharedString::from(format!("{label}-{key}")), label).on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.open_page(&extension, &page, window, cx)
                            }),
                        ),
                    )
                }))
                .child(
                    remove_button(&key)
                        .disabled(self.busy)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.remove(to_remove.clone(), window, cx)
                        })),
                ),
        )
    }
}

/// Has `install` put an extension in a folder of its own, away from any
/// browser, for the user to say yes or no to.
fn offer(install: impl FnOnce(&Path) -> Result<Extension>) -> Result<Offered> {
    let folder = tempfile::tempdir().context(mark("There is nowhere to put the extension"))?;
    let extension = install(folder.path())?;
    Ok(Offered { extension, folder })
}

async fn download(client: &dyn HttpClient, url: &str) -> Result<Vec<u8>> {
    let mut response = client.get(url, AsyncBody::default(), true).await?;
    anyhow::ensure!(
        response.status().is_success(),
        tr_message!(
            "The Chrome Web Store answered {status}",
            status = response.status()
        )
    );
    let mut bytes = Vec::new();
    response
        .body_mut()
        .take(MAX_PACKAGE_BYTES + 1)
        .read_to_end(&mut bytes)
        .await?;
    anyhow::ensure!(
        !bytes.is_empty(),
        mark("The Chrome Web Store has no such extension")
    );
    anyhow::ensure!(
        bytes.len() as u64 <= MAX_PACKAGE_BYTES,
        mark("This extension is too large")
    );
    Ok(bytes)
}

/// All that `extension` can do, a line each: nothing is cut short here, since
/// this is what the user agrees to.
fn wanted_by(extension: &Extension) -> Vec<String> {
    let mut wants = Vec::new();
    if reads_every_site(extension) {
        wants.push(t("Read and change every site you visit").to_string());
    } else if !extension.sites.is_empty() {
        wants.push(t("Read and change these sites:").to_string());
    }
    if !is_everywhere(&extension.sites) {
        wants.extend(extension.sites.iter().map(|site| format!("    {site}")));
    }
    if !extension.permissions.is_empty() {
        let permissions: Vec<_> = extension
            .permissions
            .iter()
            .map(|name| explained(name))
            .collect();
        wants.push(tr!(
            "Use: {permissions}",
            permissions = permissions.join(", ")
        ));
    }
    if !extension.optional.is_empty() {
        let optional: Vec<_> = extension
            .optional
            .iter()
            .map(|name| explained(name))
            .collect();
        wants.push(tr!(
            "May ask for later: {permissions}",
            permissions = optional.join(", ")
        ));
    }
    if wants.is_empty() {
        wants.push(t("It asks for nothing special.").to_string());
    }
    wants
}

/// The names of these say too little of what they allow.
fn explained(permission: &str) -> String {
    let allows = match permission {
        "cookies" => t("read your sign-ins for those sites"),
        "debugger" => t("control any page as developer tools do"),
        "devtools_page" => t("read a page you inspect"),
        "history" => t("read which pages you visited"),
        "nativeMessaging" => t("talk to other programs on this computer"),
        "proxy" => t("decide where your traffic goes"),
        _ => return permission.to_string(),
    };
    format!("{permission} ({allows})")
}

/// Whether one of the patterns takes in any host at all, whatever its scheme
/// and path, or all the names under one that anyone can register under.
fn is_everywhere(sites: &[String]) -> bool {
    sites.iter().any(|site| {
        let host = site
            .split_once("://")
            .and_then(|(_, rest)| rest.split('/').next())
            // Without its port. An address in brackets has colons of its own.
            .map(|host| match host.rsplit_once(':') {
                Some((name, _port)) if !host.ends_with(']') => name,
                _ => host,
            });
        site == "<all_urls>"
            || host.is_some_and(|host| {
                host == "*"
                    || host
                        .strip_prefix("*.")
                        .is_some_and(|name| !name.contains('.'))
            })
    })
}

/// The developer tools' own permission needs no site to be named.
fn reads_every_site(extension: &Extension) -> bool {
    is_everywhere(&extension.sites) || extension.permissions.iter().any(|name| name == "debugger")
}

/// What the row of an installed extension says under its name.
fn installed_detail(extension: &Extension) -> String {
    // One whose files cannot be read has no version, and says that instead.
    if extension.version.is_empty() {
        return extension.description.clone();
    }
    let mut detail = extension.version.clone();
    if let Some(sites) = sites_wanted(extension) {
        detail.push_str(&tr!(" · reads and changes {sites}", sites));
    }
    detail
}

fn sites_wanted(extension: &Extension) -> Option<String> {
    let sites = &extension.sites;
    if reads_every_site(extension) {
        return Some(translate(EVERY_SITE).to_string());
    }
    if sites.is_empty() {
        return None;
    }
    let mut said = sites
        .iter()
        .take(SITES_SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if sites.len() > SITES_SHOWN {
        said.push_str(&tr!(" and {count} more", count = sites.len() - SITES_SHOWN));
    }
    Some(said)
}

impl Render for ExtensionsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = page(
            t("Extensions"),
            t(
                "Chrome extensions for browser tabs, kept apart for each profile. One can read and \
             change the pages it is let into, so add only those you trust.",
            ),
            self.problem.as_ref(),
        );
        if !page_view_factory(cx).is_some_and(|factory| factory.supports_extensions()) {
            return page.child(muted(t(
                "The webview macOS gives apps cannot run Chrome extensions.",
            )));
        }
        let extensions = browser_profiles::global(cx)
            .read(cx)
            .extensions(&self.profile)
            .to_vec();
        let count = extensions.len();
        let rows: Vec<_> = extensions
            .into_iter()
            .map(|extension| self.render_installed(extension, cx))
            .collect();
        let offered = self
            .offered
            .as_ref()
            .map(|offered| self.render_offered(offered, cx));
        page.child(
            h_flex()
                .gap_2()
                .child(Label::new(t("In the profile")))
                .child(profile_picker(self, window, cx)),
        )
        .child(
            section(t("Add one")).child(card(
                [form()
                    .child(
                        h_flex()
                            .gap_2()
                            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                                this.fetch(window, cx)
                            }))
                            .child(div().flex_1().min_w_0().child(self.source.clone()))
                            .child(
                                Button::new("fetch-extension", t("Find"))
                                    .style(ButtonStyle::Filled)
                                    .disabled(self.busy)
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.fetch(window, cx)),
                                    ),
                            )
                            .child(
                                Button::new("extension-folder", t("From a Folder…"))
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.choose_folder(window, cx)
                                    })),
                            ),
                    )
                    .when(self.busy, |form| form.child(muted(t("Working…"))))],
                cx,
            )),
        )
        .when_some(offered, |page, offered| {
            page.child(section(t("Add this extension?")).child(card([offered], cx)))
        })
        .child(
            section(tr!("Installed ({count})", count)).child(if rows.is_empty() {
                empty(
                    IconName::Blocks,
                    t("No extensions yet"),
                    t("Open pages have to be reloaded before a new one works in them"),
                    cx,
                )
            } else {
                card(rows, cx)
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser_view_tests::{init_test, test_workspace};
    use gpui::{TestAppContext, VisualTestContext};

    fn sample(permissions: &[&str], sites: &[&str]) -> Extension {
        let owned = |list: &[&str]| list.iter().map(|text| text.to_string()).collect();
        Extension {
            id: "a".repeat(32),
            name: "Sample".into(),
            version: "1".into(),
            description: String::new(),
            permissions: owned(permissions),
            sites: owned(sites),
            optional: vec!["history".into()],
            popup: None,
            options: None,
            folder: PathBuf::new(),
        }
    }

    #[gpui::test]
    async fn the_offer_says_which_installed_extension_it_replaces(cx: &mut TestAppContext) {
        let data = tempfile::tempdir().unwrap();
        init_test(cx, false);
        cx.update(|cx| browser_profiles::init(Some(data.path().to_path_buf()), cx));
        let (workspace, cx) = test_workspace(cx).await;
        let page = cx.update(|window, cx| {
            cx.new(|cx| ExtensionsPage::new(workspace.downgrade(), window, cx))
        });
        cx.run_until_parked();
        let write = |folder: &str, name: &str, version: &str| {
            let source = data.path().join(folder);
            std::fs::create_dir_all(&source).unwrap();
            let manifest = serde_json::json!({
                "manifest_version": 3, "name": name, "version": version,
            });
            std::fs::write(source.join("manifest.json"), manifest.to_string()).unwrap();
            source
        };
        let offer = |source: PathBuf, cx: &mut VisualTestContext| {
            page.update(cx, |page, cx| page.offer_folder(source, cx));
            cx.run_until_parked();
            page.read_with(cx, |page, cx| {
                let offered = page.offered.as_ref().expect("an offer");
                page.replacing(offered, cx)
            })
        };
        let source = write("notes", "Notes", "1.2");
        assert_eq!(offer(source.clone(), cx), None, "none is installed");

        // As another Zode would add it, after this page read the list.
        let profile = page.read_with(cx, |page, _| page.profile.clone());
        let into = data
            .path()
            .join("browser-extensions")
            .join(profile.as_str());
        let installed = install_folder(&source, &into).unwrap();
        write("notes", "Notes Pro", "2.0");
        assert_eq!(
            offer(source.clone(), cx).as_deref(),
            Some(
                "Replaces Notes 1.2, which is installed in this profile, and takes over what it \
                 kept."
            )
        );
        assert_eq!(
            offer(write("other", "Other", "1.0"), cx),
            None,
            "another one is installed"
        );

        std::fs::write(installed.folder.join("manifest.json"), "{").unwrap();
        assert_eq!(
            offer(source, cx).as_deref(),
            Some(
                "Replaces an installed extension whose files could not be read, and takes over \
                 what it kept."
            )
        );
    }

    #[test]
    fn an_extension_that_can_debug_reads_every_site() {
        let mut extension = sample(&["storage"], &["https://a.test/*"]);
        let wants = wanted_by(&extension);
        assert_eq!(wants[0], "Read and change these sites:");
        assert!(wants.contains(&"    https://a.test/*".to_string()));
        assert!(wants.contains(&"Use: storage".to_string()));
        assert!(wants.last().unwrap().contains("which pages you visited"));

        extension.permissions = vec!["debugger".into()];
        assert_eq!(
            wanted_by(&extension)[0],
            "Read and change every site you visit"
        );
    }

    #[test]
    fn what_an_extension_reaches_is_said_briefly() {
        assert_eq!(sites_wanted(&sample(&[], &[])), None);
        for extension in [
            sample(&[], &["https://a.test/*", "<all_urls>"]),
            sample(&["debugger"], &[]),
        ] {
            assert_eq!(
                sites_wanted(&extension).as_deref(),
                Some("every site you visit")
            );
        }
        let mut extension = sample(&[], &[]);
        extension.sites = (0..8)
            .map(|index| format!("https://{index}.test/*"))
            .collect();
        assert!(sites_wanted(&extension).unwrap().ends_with(" and 2 more"));
    }

    /// Any host at all, whatever the scheme and path, and all the names under
    /// one that anyone can register under.
    #[test]
    fn a_pattern_for_any_host_is_every_site() {
        let decoys: Vec<_> = (0..6)
            .map(|index| format!("http://a{index}.test/*"))
            .collect();
        for broad in [
            "https://*/",
            "*://*/",
            "http://*/",
            "https://*/login",
            "*://*.com/*",
            "https://*:*/*",
            "*://*:443/*",
            "https://*.com:8443/*",
        ] {
            let mut sites: Vec<&str> = decoys.iter().map(String::as_str).collect();
            sites.push(broad);
            let extension = sample(&[], &sites);
            assert_eq!(
                wanted_by(&extension)[0],
                "Read and change every site you visit",
                "{broad}"
            );
            assert_eq!(
                sites_wanted(&extension).as_deref(),
                Some("every site you visit"),
                "{broad}"
            );
        }
        for narrow in [
            "https://*.a.test/*",
            "https://a.test/*",
            "file:///*",
            "https://a.test/*/",
            "http://localhost:*/*",
            "http://[::1]:8080/*",
        ] {
            let extension = sample(&[], &[narrow]);
            assert_eq!(sites_wanted(&extension).as_deref(), Some(narrow));
            assert_eq!(wanted_by(&extension)[0], "Read and change these sites:");
        }
    }

    #[test]
    fn the_row_of_an_extension_that_cannot_be_read_says_so() {
        let readable = sample(&[], &["<all_urls>"]);
        assert_eq!(
            installed_detail(&readable),
            "1 · reads and changes every site you visit"
        );
        let mut damaged = sample(&[], &[]);
        damaged.version = String::new();
        damaged.description = "Its files could not be read.".into();
        assert_eq!(installed_detail(&damaged), "Its files could not be read.");
    }
}
