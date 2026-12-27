use anyhow::{Context as _, Result, anyhow};
use db::kvp::KeyValueStore;
use gpui::{
    App, AppContext as _, AsyncApp, BackgroundExecutor, Context, Entity, FutureExt as _, Global,
    Task, Window, actions,
};
use http_client::github::ensure_release_host_is_trusted;
use http_client::{HttpClient, HttpRequestExt as _, RedirectPolicy, Request};
use i18n::t;
use release_channel::{RELEASE_REPO, ReleaseChannel};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use smol::fs::File;
use smol::{fs, io::AsyncReadExt, stream::StreamExt as _};
use std::mem;
use std::{
    env::{
        self,
        consts::{ARCH, OS},
    },
    path::{Path, PathBuf},
    sync::Arc,
};
use util::command::new_command;
use workspace::Workspace;

const SHOULD_SHOW_UPDATE_NOTIFICATION_KEY: &str = "auto-updater-should-show-updated-notification";

// Only Linux reports a missing dependency this way -- it is the one platform where the
// installer shells out to a tool (`rsync`) that may simply not be present.
#[cfg(target_os = "linux")]
#[derive(Debug)]
struct MissingDependencyError(String);

#[cfg(target_os = "linux")]
impl std::fmt::Display for MissingDependencyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[cfg(target_os = "linux")]
impl std::error::Error for MissingDependencyError {}

#[cfg(target_os = "linux")]
fn linux_rsync_install_hint() -> &'static str {
    let os_release = match std::fs::read_to_string("/etc/os-release") {
        Ok(os_release) => os_release,
        Err(_) => return "Please install rsync using your package manager",
    };

    let mut distribution_ids = Vec::new();
    for line in os_release.lines() {
        let trimmed = line.trim();
        if let Some(value) = trimmed.strip_prefix("ID=") {
            distribution_ids.push(value.trim_matches('"').to_ascii_lowercase());
        } else if let Some(value) = trimmed.strip_prefix("ID_LIKE=") {
            for id in value.trim_matches('"').split_whitespace() {
                distribution_ids.push(id.to_ascii_lowercase());
            }
        }
    }

    let package_manager_hint = if distribution_ids
        .iter()
        .any(|distribution_id| distribution_id == "arch")
    {
        Some("Install it with: sudo pacman -S rsync")
    } else if distribution_ids
        .iter()
        .any(|distribution_id| distribution_id == "debian" || distribution_id == "ubuntu")
    {
        Some("Install it with: sudo apt install rsync")
    } else if distribution_ids.iter().any(|distribution_id| {
        distribution_id == "fedora"
            || distribution_id == "rhel"
            || distribution_id == "centos"
            || distribution_id == "rocky"
            || distribution_id == "almalinux"
    }) {
        Some("Install it with: sudo dnf install rsync")
    } else {
        None
    };

    package_manager_hint.unwrap_or("Please install rsync using your package manager")
}

actions!(
    auto_update,
    [
        /// Checks for available updates.
        Check,
        /// Dismisses the update error message.
        DismissMessage,
        /// Opens the release notes for the current version in a browser.
        ViewReleaseNotes,
    ]
);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VersionCheckType {
    Semantic(Version),
}

#[derive(Clone, Debug)]
pub enum AutoUpdateStatus {
    Idle,
    Checking,
    /// A newer release was found, and nothing has been fetched yet. The download is over a
    /// hundred megabytes and replaces the running application, so it waits here until
    /// someone asks for it via [`AutoUpdater::download_update`].
    UpdateAvailable {
        version: VersionCheckType,
    },
    Downloading {
        version: VersionCheckType,
    },
    Installing {
        version: VersionCheckType,
    },
    Updated {
        version: VersionCheckType,
    },
    Errored {
        error: Arc<anyhow::Error>,
    },
}

impl PartialEq for AutoUpdateStatus {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (AutoUpdateStatus::Idle, AutoUpdateStatus::Idle) => true,
            (AutoUpdateStatus::Checking, AutoUpdateStatus::Checking) => true,
            (
                AutoUpdateStatus::UpdateAvailable { version: v1 },
                AutoUpdateStatus::UpdateAvailable { version: v2 },
            ) => v1 == v2,
            (
                AutoUpdateStatus::Downloading { version: v1 },
                AutoUpdateStatus::Downloading { version: v2 },
            ) => v1 == v2,
            (
                AutoUpdateStatus::Installing { version: v1 },
                AutoUpdateStatus::Installing { version: v2 },
            ) => v1 == v2,
            (
                AutoUpdateStatus::Updated { version: v1 },
                AutoUpdateStatus::Updated { version: v2 },
            ) => v1 == v2,
            (AutoUpdateStatus::Errored { error: e1 }, AutoUpdateStatus::Errored { error: e2 }) => {
                e1.to_string() == e2.to_string()
            }
            _ => false,
        }
    }
}

impl AutoUpdateStatus {
    pub fn is_updated(&self) -> bool {
        matches!(self, Self::Updated { .. })
    }
}

pub struct AutoUpdater {
    status: AutoUpdateStatus,
    current_version: Version,
    http_client: Arc<dyn HttpClient>,
    pending_poll: Option<Task<Option<()>>>,
    quit_subscription: Option<gpui::Subscription>,
    /// The asset [`AutoUpdateStatus::UpdateAvailable`] is offering, held between the check
    /// that found it and the confirmation that installs it.
    pending_release: Option<ReleaseAsset>,
    /// Whether the running step is a check nobody asked for, whose failure is only logged.
    /// A check requested while it runs clears this, so the failure reaches that person.
    running_quietly: bool,
}

/// Which half of the update the spawned task runs: finding a release, or fetching and
/// installing the one already found. They are separate so that nothing is downloaded
/// before the person has said yes.
#[derive(Clone, Copy)]
enum UpdateStep {
    /// `quiet` for a check nobody asked for: its failure is logged, not shown.
    Check {
        quiet: bool,
    },
    DownloadAndInstall,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct ReleaseAsset {
    pub version: String,
    pub url: String,
    /// Lowercase hex SHA-256 the download must hash to, taken from the `digest` GitHub
    /// reports for the asset. Required, not optional: an update whose bytes cannot be
    /// checked is refused rather than installed, so there is no state in which this is
    /// absent and the install still proceeds.
    pub sha256: String,
    /// The release body, rendered as the release notes. `None` when the release has none.
    pub notes: Option<String>,
}

/// The shape of `GET /repos/{owner}/{repo}/releases/latest` -- only the parts used here.
#[derive(Deserialize)]
struct LatestRelease {
    tag_name: String,
    body: Option<String>,
    assets: Vec<LatestReleaseAsset>,
}

#[derive(Deserialize)]
struct LatestReleaseAsset {
    name: String,
    browser_download_url: String,
    /// GitHub reports this as `"sha256:<hex>"`. Optional in the payload -- assets
    /// uploaded before GitHub began reporting digests carry `null` -- which is why the
    /// absent case has to be a decision rather than a default. See `require_sha256`.
    digest: Option<String>,
}

/// Pulls the lowercase hex SHA-256 out of GitHub's `"sha256:<hex>"` digest field.
///
/// Fails closed. An asset with no digest, or a digest in some other algorithm or shape,
/// means the download cannot be checked against anything -- and an update that cannot be
/// checked is refused, because installing it is the one action that is hard to undo.
fn require_sha256(asset_name: &str, digest: Option<&str>) -> Result<String> {
    let digest = digest.map(str::trim).unwrap_or_default();
    let hex = digest.strip_prefix("sha256:").with_context(|| {
        format!(
            "release asset {asset_name} carries no sha256 digest (got {digest:?}). \
             Refusing to offer an update whose contents cannot be verified."
        )
    })?;
    let hex = hex.to_ascii_lowercase();
    anyhow::ensure!(
        hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()),
        "release asset {asset_name} lists a malformed sha256: {digest:?}"
    );
    Ok(hex)
}

/// Reads a path under this repository's releases API.
///
/// No credential and no identifier is ever attached: the repository is public, and an
/// ambient `GITHUB_TOKEN` would make unpublished drafts visible to whoever happens to have
/// one exported.
async fn github_get(http_client: &Arc<dyn HttpClient>, path: &str) -> Result<Vec<u8>> {
    let url = format!("https://api.github.com/repos/{RELEASE_REPO}/{path}");
    let request = Request::get(&url)
        .header("Accept", "application/vnd.github+json")
        // GitHub refuses API requests that arrive with no User-Agent, and answers with a
        // 403 that reads like an authorization problem rather than a missing header.
        .header("User-Agent", "Zode")
        .follow_redirects(RedirectPolicy::FollowAll)
        .body(Default::default())?;

    let mut response = http_client
        .send(request)
        .await
        .with_context(|| format!("could not reach the GitHub API for {path}"))?;
    let mut body = Vec::new();
    response.body_mut().read_to_end(&mut body).await?;

    anyhow::ensure!(
        response.status().is_success(),
        "GitHub API returned {} for {path}: {:?}",
        response.status().as_u16(),
        String::from_utf8_lossy(&body),
    );

    Ok(body)
}

/// The asset each platform installs from. These names come out of the bundling scripts
/// and are asserted by the `validate_release_assets` job in the release workflow; if that
/// list ever changes, this one has to change with it or updates stop resolving.
fn asset_name(os: &str, arch: &str) -> Option<&'static str> {
    Some(match (os, arch) {
        ("macos", "aarch64") => "Zode-aarch64.dmg",
        ("macos", "x86_64") => "Zode-x86_64.dmg",
        ("linux", "aarch64") => "zode-linux-aarch64.tar.gz",
        ("linux", "x86_64") => "zode-linux-x86_64.tar.gz",
        ("windows", "aarch64") => "Zode-aarch64.exe",
        ("windows", "x86_64") => "Zode-x86_64.exe",
        _ => return None,
    })
}

struct MacOsUnmounter<'a> {
    mount_path: PathBuf,
    background_executor: &'a BackgroundExecutor,
}

impl Drop for MacOsUnmounter<'_> {
    fn drop(&mut self) {
        let mount_path = mem::take(&mut self.mount_path);
        self.background_executor
            .spawn(async move {
                let unmount_output = new_command("hdiutil")
                    .args(["detach", "-force"])
                    .arg(&mount_path)
                    .output()
                    .await;
                match unmount_output {
                    Ok(output) if output.status.success() => {
                        log::info!("Successfully unmounted the disk image");
                    }
                    Ok(output) => {
                        log::error!(
                            "Failed to unmount disk image: {:?}",
                            String::from_utf8_lossy(&output.stderr)
                        );
                    }
                    Err(error) => {
                        log::error!("Error while trying to unmount disk image: {:?}", error);
                    }
                }
            })
            .detach();
    }
}

#[derive(Default)]
struct GlobalAutoUpdate(Option<Entity<AutoUpdater>>);

impl Global for GlobalAutoUpdate {}

pub fn init(http_client: Arc<dyn HttpClient>, cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        workspace.register_action(|_, action, window, cx| check(action, window, cx));

        workspace.register_action(|_, action, _, cx| {
            view_release_notes(action, cx);
        });
    })
    .detach();

    // Leftovers from a previous update on Windows: the helper cannot delete the directories
    // it is running out of, so they are cleared on the next start instead. Upstream did this
    // at the head of its hourly polling loop; there is no loop here to hang it off.
    #[cfg(target_os = "windows")]
    cx.spawn(async move |_| {
        use util::ResultExt as _;
        cleanup_windows()
            .await
            .context("failed to clean up old update directories")
            .log_err();
    })
    .detach();

    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    {
        let app_id = ReleaseChannel::global(cx).app_id();
        cx.background_spawn(async move {
            use util::ResultExt as _;
            let home_dir = PathBuf::from(env::var("HOME").context("no HOME env var set")?);
            // Where script/install.sh writes the entry.
            let desktop_entry = home_dir
                .join(".local/share/applications")
                .join(format!("{app_id}.desktop"));
            refresh_desktop_entry_after_icon_change(&desktop_entry)
                .context("failed to refresh the desktop entry's icon")
                .log_err();
            anyhow::Ok(())
        })
        .detach();
    }

    let version = release_channel::AppVersion::global(cx);
    let auto_updater = cx.new(|cx| AutoUpdater::new(version, http_client, cx));
    cx.set_global(GlobalAutoUpdate(Some(auto_updater)));
}

/// Set when a package manager installed Zode: it owns updates, so the app never fetches one.
fn package_manager_explanation() -> Option<String> {
    option_env!("ZODE_UPDATE_EXPLANATION")
        .map(ToOwned::to_owned)
        .or_else(|| env::var("ZODE_UPDATE_EXPLANATION").ok())
}

/// Whether a build looks for a newer release by itself when it starts: only the builds the
/// menu's own check would act for.
fn checks_on_launch(channel: ReleaseChannel, installed_by_package_manager: bool) -> bool {
    // The release feed only knows stable releases; offering one to Preview or Nightly at
    // launch would move them off their own channel without anyone asking.
    channel == ReleaseChannel::Stable && channel.poll_for_updates() && !installed_by_package_manager
}

/// How long the check at launch may take. The HTTP client only times out connecting, so a
/// server that accepts and then stalls would otherwise hold the updater busy for the whole
/// session and swallow the menu's check.
const LAUNCH_CHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Looks for a newer release once, as the app starts. Finding one only reports it, the same
/// as the menu's check; nothing is downloaded until someone accepts the offer.
pub fn check_on_launch(cx: &mut App) {
    let Some(channel) = ReleaseChannel::try_global(cx) else {
        return;
    };
    if !checks_on_launch(channel, package_manager_explanation().is_some()) {
        return;
    }
    if let Some(updater) = AutoUpdater::get(cx) {
        updater.update(cx, |updater, cx| updater.poll_quietly(cx));
    }
}

pub fn check(_: &Check, window: &mut Window, cx: &mut App) {
    if let Some(message) = package_manager_explanation() {
        drop(window.prompt(
            gpui::PromptLevel::Info,
            t("Zode was installed via a package manager."),
            Some(&message),
            &[gpui::PromptButton::ok(t("Ok"))],
            cx,
        ));
        return;
    }

    if !ReleaseChannel::try_global(cx)
        .map(|channel| channel.poll_for_updates())
        .unwrap_or(false)
    {
        return;
    }

    if let Some(updater) = AutoUpdater::get(cx) {
        updater.update(cx, |updater, cx| updater.poll(cx));
    } else {
        drop(window.prompt(
            gpui::PromptLevel::Info,
            t("Could not check for updates"),
            Some(t("Auto-updates disabled for non-bundled app.")),
            &[gpui::PromptButton::ok(t("Ok"))],
            cx,
        ));
    }
}

/// Where a stable release's hand-written notes live (docs/changelog, published by the website).
const CHANGELOG_URL: &str = "https://zodekit.com/changelog";

/// The web page for the running version's release. Used as the fallback when the notes
/// cannot be shown inside the app.
pub fn release_notes_url(cx: &mut App) -> Option<String> {
    let auto_updater = AutoUpdater::get(cx)?;
    let version = auto_updater.read(cx).current_version.clone();
    let channel = ReleaseChannel::try_global(cx).unwrap_or_default();
    Some(release_notes_url_for(&version, channel))
}

/// A stable release has an entry on the changelog page; nightly, preview and dev builds have
/// no hand-written notes, so they keep the GitHub release they were built from.
fn release_notes_url_for(version: &Version, channel: ReleaseChannel) -> String {
    // A built binary carries channel and commit in the build metadata; the release it came
    // from is tagged with the bare version.
    let mut version = version.clone();
    version.pre = semver::Prerelease::EMPTY;
    version.build = semver::BuildMetadata::EMPTY;
    match channel {
        ReleaseChannel::Stable => format!("{CHANGELOG_URL}#v{version}"),
        _ => format!("https://github.com/{RELEASE_REPO}/releases/tag/v{version}"),
    }
}

pub fn view_release_notes(_: &ViewReleaseNotes, cx: &mut App) -> Option<()> {
    let url = release_notes_url(cx)?;
    cx.open_url(&url);
    None
}

#[cfg(not(target_os = "windows"))]
struct InstallerDir(tempfile::TempDir);

#[cfg(not(target_os = "windows"))]
impl InstallerDir {
    async fn new() -> Result<Self> {
        Ok(Self(
            tempfile::Builder::new()
                .prefix("zed-auto-update")
                .tempdir()?,
        ))
    }

    fn path(&self) -> &Path {
        self.0.path()
    }
}

#[cfg(target_os = "windows")]
struct InstallerDir(PathBuf);

#[cfg(target_os = "windows")]
impl InstallerDir {
    async fn new() -> Result<Self> {
        let installer_dir = std::env::current_exe()?
            .parent()
            .context("No parent dir for Zode.exe")?
            .join("updates");
        if smol::fs::metadata(&installer_dir).await.is_ok() {
            smol::fs::remove_dir_all(&installer_dir).await?;
        }
        smol::fs::create_dir(&installer_dir).await?;
        Ok(Self(installer_dir))
    }

    fn path(&self) -> &Path {
        self.0.as_path()
    }
}

impl AutoUpdater {
    pub fn get(cx: &mut App) -> Option<Entity<Self>> {
        cx.default_global::<GlobalAutoUpdate>().0.clone()
    }

    fn new(
        current_version: Version,
        http_client: Arc<dyn HttpClient>,
        cx: &mut Context<Self>,
    ) -> Self {
        // On windows, executable files cannot be overwritten while they are
        // running, so we must wait to overwrite the application until quitting
        // or restarting. When quitting the app, we spawn the auto update helper
        // to finish the auto update process after Zode exits. When restarting
        // the app after an update, we use `set_restart_path` to run the auto
        // update helper instead of the app, so that it can overwrite the app
        // and then spawn the new binary.
        #[cfg(target_os = "windows")]
        let quit_subscription = Some(cx.on_app_quit(|_, _| finalize_auto_update_on_quit()));
        #[cfg(not(target_os = "windows"))]
        let quit_subscription = None;

        cx.on_app_restart(|this, _| {
            this.quit_subscription.take();
        })
        .detach();

        Self {
            status: AutoUpdateStatus::Idle,
            current_version,
            http_client,
            pending_poll: None,
            quit_subscription,
            pending_release: None,
            running_quietly: false,
        }
    }

    /// Looks for a newer release. Finding one only reports it; see [`Self::download_update`].
    pub fn poll(&mut self, cx: &mut Context<Self>) {
        self.spawn_step(UpdateStep::Check { quiet: false }, cx);
    }

    /// [`Self::poll`] for a check nobody asked for, such as the one at launch: a failure
    /// is logged and the updater goes back to idle instead of showing an error.
    pub fn poll_quietly(&mut self, cx: &mut Context<Self>) {
        self.spawn_step(UpdateStep::Check { quiet: true }, cx);
    }

    /// Accepts the release [`Self::poll`] found and installs it. Does nothing unless a check
    /// has actually turned one up, so a stray call cannot start a download of its own.
    pub fn download_update(&mut self, cx: &mut Context<Self>) {
        if self.pending_release.is_none() {
            return;
        }
        self.spawn_step(UpdateStep::DownloadAndInstall, cx);
    }

    fn spawn_step(&mut self, step: UpdateStep, cx: &mut Context<Self>) {
        let quiet = matches!(step, UpdateStep::Check { quiet: true });
        if self.pending_poll.is_some() {
            if !quiet {
                self.running_quietly = false;
            }
            return;
        }

        cx.notify();

        self.running_quietly = quiet;
        self.pending_poll = Some(cx.spawn(async move |this, cx| {
            let result = match step {
                UpdateStep::Check { quiet } => {
                    let executor = cx.background_executor().clone();
                    let check = Self::check_for_update(this.upgrade()?, cx);
                    if quiet {
                        check
                            .with_timeout(LAUNCH_CHECK_TIMEOUT, &executor)
                            .await
                            .unwrap_or_else(|_| {
                                Err(anyhow!("no answer within {LAUNCH_CHECK_TIMEOUT:?}"))
                            })
                    } else {
                        check.await
                    }
                }
                UpdateStep::DownloadAndInstall => {
                    Self::download_and_install(this.upgrade()?, cx).await
                }
            };
            this.update(cx, |this, cx| {
                this.pending_poll = None;
                let quiet = std::mem::take(&mut this.running_quietly);
                if let Err(error) = result {
                    if quiet {
                        // The check at launch runs on every start, often before the
                        // network is up. Nobody pressed anything, so nobody is waiting to
                        // hear that it failed; the menu's check is there to ask again.
                        log::warn!("update check at launch failed: {error:#}");
                        if matches!(this.status, AutoUpdateStatus::Checking) {
                            this.status = AutoUpdateStatus::Idle;
                        }
                    } else {
                        // A check or download someone asked for: they are waiting to
                        // hear how it went.
                        log::error!("update failed: error:{:?}", error);
                        this.status = AutoUpdateStatus::Errored {
                            error: Arc::new(error),
                        };
                    }
                    cx.notify();
                }
            })
            .ok()
        }));
    }

    pub fn current_version(&self) -> Version {
        self.current_version.clone()
    }

    pub fn status(&self) -> AutoUpdateStatus {
        self.status.clone()
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        if let AutoUpdateStatus::Idle = self.status {
            return false;
        }
        self.pending_release = None;
        self.status = AutoUpdateStatus::Idle;
        cx.notify();
        true
    }

    /// Reads the newest published release and resolves the asset this platform installs.
    ///
    /// `/releases/latest` is what makes the release flow safe: it skips drafts *and*
    /// prereleases. A tagged release stays invisible to the updater until a person
    /// publishes it, and the rolling `nightly` prerelease is never offered as an update.
    ///
    /// Deliberately not `http_client::github::latest_github_release`: that helper reads the
    /// `/releases` list instead, and attaches an ambient `GITHUB_TOKEN` when one happens to
    /// be exported -- which would make unpublished drafts visible to whoever has a token in
    /// their shell. Nothing here sends a credential or an identifier.
    async fn fetch_latest_release(
        this: &Entity<Self>,
        os: &str,
        arch: &str,
        cx: &mut AsyncApp,
    ) -> Result<ReleaseAsset> {
        let wanted_asset = asset_name(os, arch)
            .with_context(|| format!("no release asset is published for {os} {arch}"))?;
        let http_client = this.read_with(cx, |this, _| this.http_client.clone());

        let body = github_get(&http_client, "releases/latest").await?;

        let release: LatestRelease = serde_json::from_slice(&body).with_context(|| {
            format!(
                "could not read the release payload: {:?}",
                String::from_utf8_lossy(&body)
            )
        })?;

        // Name both sides on a miss. This is the failure mode when the bundling scripts
        // rename an asset and this table is not updated with them, and knowing only one
        // half of the mismatch makes that a guessing game.
        let asset = release
            .assets
            .iter()
            .find(|asset| asset.name == wanted_asset)
            .with_context(|| {
                let published = release
                    .assets
                    .iter()
                    .map(|asset| asset.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "release {} publishes no {wanted_asset}; it has: [{published}]",
                    release.tag_name
                )
            })?;

        // Both checks happen here, before anything is downloaded: an update that could
        // only be rejected after pulling a few hundred megabytes should never be offered
        // as available in the first place.
        ensure_release_host_is_trusted(&asset.browser_download_url)?;
        let sha256 = require_sha256(&asset.name, asset.digest.as_deref())?;

        Ok(ReleaseAsset {
            version: release
                .tag_name
                .strip_prefix('v')
                .unwrap_or(&release.tag_name)
                .to_string(),
            url: asset.browser_download_url.clone(),
            sha256,
            notes: release.body,
        })
    }

    /// The release notes for a specific version, as published on its release.
    ///
    /// Separate from the notes carried by [`ReleaseAsset`]: those belong to the newest
    /// release, while this answers "what changed in the version I am running".
    pub async fn fetch_release_notes(
        this: &Entity<Self>,
        version: &Version,
        cx: &mut AsyncApp,
    ) -> Result<Option<String>> {
        let http_client = this.read_with(cx, |this, _| this.http_client.clone());
        let body = github_get(&http_client, &format!("releases/tags/v{version}")).await?;
        let release: LatestRelease = serde_json::from_slice(&body).with_context(|| {
            format!(
                "could not read the release payload for v{version}: {:?}",
                String::from_utf8_lossy(&body)
            )
        })?;
        Ok(release.body)
    }

    async fn check_for_update(this: Entity<Self>, cx: &mut AsyncApp) -> Result<()> {
        let (installed_version, previous_status) = this.read_with(cx, |this, _| {
            (this.current_version.clone(), this.status.clone())
        });

        Self::check_dependencies()?;

        this.update(cx, |this, cx| {
            this.status = AutoUpdateStatus::Checking;
            log::info!("Auto Update: checking for updates");
            cx.notify();
        });

        let fetched_release_data = Self::fetch_latest_release(&this, OS, ARCH, cx).await?;
        let fetched_version = fetched_release_data.clone().version;
        let newer_version = Self::check_if_fetched_version_is_newer(
            installed_version,
            fetched_version,
            previous_status.clone(),
        )?;

        let Some(newer_version) = newer_version else {
            this.update(cx, |this, cx| {
                let status = match previous_status {
                    AutoUpdateStatus::Updated { .. } => previous_status,
                    _ => AutoUpdateStatus::Idle,
                };
                this.status = status;
                cx.notify();
            });
            return Ok(());
        };

        this.update(cx, |this, cx| {
            this.pending_release = Some(fetched_release_data);
            this.status = AutoUpdateStatus::UpdateAvailable {
                version: newer_version,
            };
            cx.notify();
        });
        Ok(())
    }

    /// Fetches and installs the release a preceding check left in `pending_release`.
    async fn download_and_install(this: Entity<Self>, cx: &mut AsyncApp) -> Result<()> {
        let (client, release, newer_version) = this.read_with(cx, |this, _| {
            let version = match &this.status {
                AutoUpdateStatus::UpdateAvailable { version } => Some(version.clone()),
                _ => None,
            };
            (
                this.http_client.clone(),
                this.pending_release.clone(),
                version,
            )
        });
        let release = release.context("no update has been found to install")?;
        let newer_version = newer_version
            .context("the update that was found is no longer the one being offered")?;

        this.update(cx, |this, cx| {
            this.status = AutoUpdateStatus::Downloading {
                version: newer_version.clone(),
            };
            cx.notify();
        });

        let installer_dir = InstallerDir::new()
            .await
            .context("Failed to create installer dir")?;
        let target_path = Self::target_path(&installer_dir).await?;
        // Hashing the release as it streams in is CPU work over the whole file, so it
        // runs off the main thread rather than in this foreground task.
        cx.background_spawn({
            let target_path = target_path.clone();
            async move { download_release(&target_path, release, client).await }
        })
        .await
        .with_context(|| format!("Failed to download update to {}", target_path.display()))?;

        this.update(cx, |this, cx| {
            this.status = AutoUpdateStatus::Installing {
                version: newer_version.clone(),
            };
            cx.notify();
        });

        let new_binary_path = Self::install_release(installer_dir, &target_path, cx)
            .await
            .with_context(|| format!("Failed to install update at: {}", target_path.display()))?;
        if let Some(new_binary_path) = new_binary_path {
            cx.update(|cx| cx.set_restart_path(new_binary_path));
        }

        this.update(cx, |this, cx| {
            this.pending_release = None;
            this.set_should_show_update_notification(true, cx)
                .detach_and_log_err(cx);
            this.status = AutoUpdateStatus::Updated {
                version: newer_version,
            };
            cx.notify();
        });
        Ok(())
    }

    fn check_if_fetched_version_is_newer(
        installed_version: Version,
        fetched_version: String,
        status: AutoUpdateStatus,
    ) -> Result<Option<VersionCheckType>> {
        let parsed_fetched_version = fetched_version.parse::<Version>()?;

        // A finished update records the version it installed. Compare against that rather
        // than the running binary: the new build is already on disk while this process is
        // still the old one, so comparing against `installed_version` would keep offering
        // the same update until someone restarts.
        if let AutoUpdateStatus::Updated {
            version: VersionCheckType::Semantic(cached_version),
        } = status
        {
            return Self::check_if_fetched_version_is_newer_non_nightly(
                cached_version,
                parsed_fetched_version,
            );
        }

        Self::check_if_fetched_version_is_newer_non_nightly(
            installed_version,
            parsed_fetched_version,
        )
    }

    fn check_dependencies() -> Result<()> {
        #[cfg(target_os = "linux")]
        if which::which("rsync").is_err() {
            let install_hint = linux_rsync_install_hint();
            return Err(MissingDependencyError(format!(
                "rsync is required for auto-updates but is not installed. {install_hint}"
            ))
            .into());
        }

        #[cfg(target_os = "macos")]
        anyhow::ensure!(
            which::which("rsync").is_ok(),
            "Could not auto-update because the required rsync utility was not found."
        );

        Ok(())
    }

    async fn target_path(installer_dir: &InstallerDir) -> Result<PathBuf> {
        let filename = match OS {
            "macos" => anyhow::Ok("Zode.dmg"),
            "linux" => Ok("zode.tar.gz"),
            "windows" => Ok("Zode.exe"),
            unsupported_os => anyhow::bail!("not supported: {unsupported_os}"),
        }?;

        Ok(installer_dir.path().join(filename))
    }

    async fn install_release(
        installer_dir: InstallerDir,
        target_path: &Path,
        cx: &AsyncApp,
    ) -> Result<Option<PathBuf>> {
        #[cfg(test)]
        if let Some(test_install) =
            cx.try_read_global::<tests::InstallOverride, _>(|g, _| g.0.clone())
        {
            return test_install(target_path, cx);
        }
        match OS {
            "macos" => install_release_macos(&installer_dir, target_path, cx).await,
            "linux" => install_release_linux(&installer_dir, target_path, cx).await,
            // Starting the installer is a synchronous `CreateProcess`, which on Windows waits
            // for antivirus to scan a freshly downloaded executable: seconds, not
            // milliseconds, so it stays off the main thread.
            "windows" => {
                cx.background_spawn(install_release_windows(target_path.to_owned()))
                    .await
            }
            unsupported_os => anyhow::bail!("not supported: {unsupported_os}"),
        }
    }

    fn check_if_fetched_version_is_newer_non_nightly(
        mut installed_version: Version,
        fetched_version: Version,
    ) -> Result<Option<VersionCheckType>> {
        // For non-nightly releases, ignore build and pre-release fields as they're not provided by our endpoints right now.
        installed_version.pre = semver::Prerelease::EMPTY;
        installed_version.build = semver::BuildMetadata::EMPTY;
        let should_download = fetched_version > installed_version;
        let newer_version = should_download.then(|| VersionCheckType::Semantic(fetched_version));
        Ok(newer_version)
    }

    pub fn set_should_show_update_notification(
        &self,
        should_show: bool,
        cx: &App,
    ) -> Task<Result<()>> {
        let kvp = KeyValueStore::global(cx);
        cx.background_spawn(async move {
            if should_show {
                kvp.write_kvp(
                    SHOULD_SHOW_UPDATE_NOTIFICATION_KEY.to_string(),
                    "".to_string(),
                )
                .await?;
            } else {
                kvp.delete_kvp(SHOULD_SHOW_UPDATE_NOTIFICATION_KEY.to_string())
                    .await?;
            }
            Ok(())
        })
    }

    pub fn should_show_update_notification(&self, cx: &App) -> Task<Result<bool>> {
        let kvp = KeyValueStore::global(cx);
        cx.background_spawn(async move {
            Ok(kvp.read_kvp(SHOULD_SHOW_UPDATE_NOTIFICATION_KEY)?.is_some())
        })
    }
}

/// Downloads `release` to `target_path`, refusing it unless the bytes hash to the SHA-256
/// GitHub published for the asset.
///
/// The bytes land in a temp file beside the target and are only renamed into place once
/// the digest matches, so `target_path` never holds an unverified payload -- not even
/// briefly, and not if the process dies mid-download. Everything downstream of this
/// function mounts, extracts or executes what it finds there.
///
/// Redirects are still followed, which is safe precisely because of the digest: wherever
/// the bytes end up being served from, they have to be the bytes GitHub named.
async fn download_release(
    target_path: &Path,
    release: ReleaseAsset,
    client: Arc<dyn HttpClient>,
) -> Result<()> {
    ensure_release_host_is_trusted(&release.url)?;

    let parent = target_path
        .parent()
        .context("update download path has no parent directory")?;
    let temp = tempfile::Builder::new().tempfile_in(parent)?;
    let mut temp_file = File::create(temp.path()).await?;

    let mut response = client.get(&release.url, Default::default(), true).await?;
    anyhow::ensure!(
        response.status().is_success(),
        "failed to download update: {:?}",
        response.status()
    );

    // Hashed while streaming so a release artifact is never held entirely in memory.
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = response.body_mut().read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        smol::io::AsyncWriteExt::write_all(&mut temp_file, &buffer[..read]).await?;
    }
    smol::io::AsyncWriteExt::flush(&mut temp_file).await?;
    drop(temp_file);

    let actual = hex::encode(hasher.finalize());
    anyhow::ensure!(
        actual == release.sha256,
        "checksum mismatch for the {} update: GitHub published {}, the download hashed \
         to {actual}. Refusing to install it.",
        release.version,
        release.sha256
    );

    // Only now does anything appear at the path the installer will read.
    temp.persist(target_path)
        .map_err(|error| error.error)
        .with_context(|| format!("could not move the verified update into {target_path:?}"))?;
    log::info!("downloaded and verified update. path:{:?}", target_path);

    Ok(())
}

/// The entries of `dir`, for error messages about a path that was expected inside it.
///
/// A missing directory inside an archive or a mounted image is the failure mode that
/// hurts most here: the message alone cannot be acted on, and the person seeing it cannot
/// look inside a temporary directory that was already cleaned up. Saying what *was* there
/// turns a support thread into a one-line diagnosis.
async fn describe_directory_contents(dir: &Path) -> String {
    let Ok(mut entries) = fs::read_dir(dir).await else {
        return "could not be read".to_string();
    };
    let mut names = Vec::new();
    while let Some(Ok(entry)) = entries.next().await {
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    if names.is_empty() {
        "is empty".to_string()
    } else {
        format!("holds {}", names.join(", "))
    }
}

async fn install_release_linux(
    temp_dir: &InstallerDir,
    downloaded_tar_gz: &Path,
    cx: &AsyncApp,
) -> Result<Option<PathBuf>> {
    let channel = cx.update(|cx| ReleaseChannel::global(cx).dev_name());
    let home_dir = PathBuf::from(env::var("HOME").context("no HOME env var set")?);
    let running_app_path = cx.update(|cx| cx.app_path())?;

    install_linux_tarball(
        temp_dir.path(),
        downloaded_tar_gz,
        channel,
        &running_app_path,
        &home_dir,
    )
    .await
    .map(Some)
}

/// Marks the desktop entry as modified when the icon it names is newer than the entry, and says
/// whether it did.
///
/// An update rsyncs a new icon over the old one at the same path, but the entry that names it
/// is written once by script/install.sh and never again, so desktop environments that cache
/// icons by entry (KDE's sycoca, GNOME's app list) keep showing the old icon until the next
/// login. A newer modification time on the entry is what makes them read it again. This runs
/// from the new version on start, because the update that ships it is installed by the old
/// version's code.
#[cfg(any(target_os = "linux", target_os = "freebsd", test))]
fn refresh_desktop_entry_after_icon_change(desktop_entry: &Path) -> Result<bool> {
    let contents = match std::fs::read_to_string(desktop_entry) {
        Ok(contents) => contents,
        // No entry: not installed through script/install.sh (a distribution package, flatpak).
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).context("could not read the desktop entry"),
    };
    let Some(icon) = contents
        .lines()
        .find_map(|line| line.strip_prefix("Icon="))
        .map(|icon| Path::new(icon.trim()))
        .filter(|icon| icon.is_absolute())
    else {
        // An icon theme name is looked up by the desktop itself, not cached per entry.
        return Ok(false);
    };
    let icon_modified = match std::fs::metadata(icon) {
        Ok(metadata) => metadata.modified()?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).context("could not read the icon's modification time"),
    };
    let entry_modified = std::fs::metadata(desktop_entry)?.modified()?;
    if icon_modified <= entry_modified {
        return Ok(false);
    }
    std::fs::File::options()
        .write(true)
        .open(desktop_entry)
        .and_then(|entry| entry.set_modified(std::time::SystemTime::now()))
        .context("could not update the desktop entry's modification time")?;
    Ok(true)
}

/// Extracts the release tarball under `work_dir` and rsyncs its app folder over the running
/// install's prefix, or into `<home_dir>/.local` when the running binary is not inside one.
async fn install_linux_tarball(
    work_dir: &Path,
    downloaded_tar_gz: &Path,
    channel: &str,
    running_app_path: &Path,
    home_dir: &Path,
) -> Result<PathBuf> {
    let extracted = work_dir.join("zode");
    fs::create_dir_all(&extracted)
        .await
        .context("failed to create directory into which to extract update")?;

    let mut cmd = new_command("tar");
    cmd.arg("-xzf")
        .arg(&downloaded_tar_gz)
        .arg("-C")
        .arg(&extracted);
    let output = cmd
        .output()
        .await
        .with_context(|| "failed to extract: {cmd}")?;

    anyhow::ensure!(
        output.status.success(),
        "failed to extract {:?} to {:?}: {:?}",
        downloaded_tar_gz,
        extracted,
        String::from_utf8_lossy(&output.stderr)
    );

    let suffix = if channel != "stable" {
        format!("-{}", channel)
    } else {
        String::default()
    };
    let app_folder_name = format!("zode{}.app", suffix);

    let from = extracted.join(&app_folder_name);
    anyhow::ensure!(
        fs::metadata(&from).await.is_ok(),
        "the {} update does not contain {app_folder_name}: {:?} {}. \
         The archive layout and this installer disagree about the name.",
        channel,
        extracted,
        describe_directory_contents(&extracted).await,
    );
    let mut to = home_dir.join(".local");

    let expected_suffix = format!("{}/libexec/zode-editor", app_folder_name);

    if let Some(prefix) = running_app_path
        .to_str()
        .and_then(|str| str.strip_suffix(&expected_suffix))
    {
        to = PathBuf::from(prefix);
    }

    let mut cmd = new_command("rsync");
    cmd.args(["-av", "--delete"]).arg(&from).arg(&to);
    let output = cmd
        .output()
        .await
        .with_context(|| "failed to rsync: {cmd}")?;

    anyhow::ensure!(
        output.status.success(),
        "failed to copy Zode update from {:?} to {:?}: {:?}",
        from,
        to,
        String::from_utf8_lossy(&output.stderr)
    );

    Ok(to.join(expected_suffix))
}

/// The one `.app` bundle directly inside `dir`, when there is exactly one.
///
/// `None` when there are none or several, because picking between candidates would be a
/// guess -- and guessing which bundle to install over the running app is the failure this
/// whole path exists to avoid.
async fn sole_app_bundle(dir: &Path) -> Option<PathBuf> {
    let mut entries = fs::read_dir(dir).await.ok()?;
    let mut found = None;
    while let Some(Ok(entry)) = entries.next().await {
        let path = entry.path();
        if path.extension().is_some_and(|extension| extension == "app") {
            if found.is_some() {
                return None;
            }
            found = Some(path);
        }
    }
    found
}

/// Copies the contents of `source_bundle` over the bundle at `running_app_path`, so the
/// running app keeps its own name whichever bundle is the source.
async fn copy_app_bundle_over_running_app(
    source_bundle: &Path,
    running_app_path: &Path,
) -> Result<()> {
    let mut source_contents = source_bundle.as_os_str().to_owned();
    source_contents.push("/");

    let mut cmd = new_command("rsync");
    cmd.args(["-av", "--delete", "--exclude", "Icon?"])
        .arg(&source_contents)
        .arg(running_app_path);
    let output = cmd
        .output()
        .await
        .with_context(|| "failed to rsync: {cmd}")?;

    anyhow::ensure!(
        output.status.success(),
        "failed to copy app: {:?}",
        String::from_utf8_lossy(&output.stderr)
    );

    // `rsync -a` leaves the bundle with the build machine's modification time, older than the
    // copy it replaced, and macOS only drops its cached app icon (Finder, the Dock, Cmd+Tab)
    // when the bundle looks modified. A failure here costs a stale icon, not the update, whose
    // files are already in place.
    match new_command("touch").arg(running_app_path).output().await {
        Ok(output) if output.status.success() => {}
        Ok(output) => log::error!(
            "failed to update the modification time of {running_app_path:?}: {:?}",
            String::from_utf8_lossy(&output.stderr)
        ),
        Err(error) => {
            log::error!("failed to update the modification time of {running_app_path:?}: {error:?}")
        }
    }

    Ok(())
}

async fn install_release_macos(
    temp_dir: &InstallerDir,
    downloaded_dmg: &Path,
    cx: &AsyncApp,
) -> Result<Option<PathBuf>> {
    let running_app_path = cx.update(|cx| cx.app_path())?;
    let running_app_filename = running_app_path
        .file_name()
        .with_context(|| format!("invalid running app path {running_app_path:?}"))?
        .to_owned();

    // `-mountpoint` rather than `-mountroot`: with a mount root, hdiutil picks the
    // directory name itself from the image's volume label, and this end of the code then has
    // to guess that label. It guessed "Zed", the label is "Zode" (see `script/bundle-mac`),
    // and every macOS update failed at the rsync below with a path that did not exist.
    // Naming the mount point outright removes the guess.
    let mount_path = temp_dir.path().join("mount");
    let mut cmd = new_command("hdiutil");
    cmd.args(["attach", "-nobrowse"])
        .arg(&downloaded_dmg)
        .arg("-mountpoint")
        .arg(&mount_path);
    let output = cmd
        .output()
        .await
        .with_context(|| "failed to mount: {cmd}")?;

    anyhow::ensure!(
        output.status.success(),
        "failed to mount: {:?}",
        String::from_utf8_lossy(&output.stderr)
    );

    // Create an MacOsUnmounter that will be dropped (and thus unmount the disk) when this function exits
    let _unmounter = MacOsUnmounter {
        mount_path: mount_path.clone(),
        background_executor: cx.background_executor(),
    };

    // The bundle inside the image is normally named exactly like the running one, and that
    // is the case to prefer -- but the two names come from different places (the running
    // one from wherever the app was installed and possibly renamed, the other from
    // `cargo bundle`), so a mismatch must not be a dead end.
    let expected_bundle = mount_path.join(&running_app_filename);
    let source_bundle = if fs::metadata(&expected_bundle).await.is_ok() {
        expected_bundle
    } else {
        match sole_app_bundle(&mount_path).await {
            Some(bundle) => {
                log::warn!(
                    "the update contains {:?} rather than {running_app_filename:?}; \
                     updating the running app in place from it",
                    bundle.file_name().unwrap_or(bundle.as_os_str()),
                );
                bundle
            }
            None => anyhow::bail!(
                "the mounted update contains neither {running_app_filename:?} nor a single \
                 .app bundle to update from: {mount_path:?} {}",
                describe_directory_contents(&mount_path).await,
            ),
        }
    };

    copy_app_bundle_over_running_app(&source_bundle, &running_app_path).await?;

    Ok(None)
}

#[cfg(target_os = "windows")]
async fn cleanup_windows() -> Result<()> {
    let parent = std::env::current_exe()?
        .parent()
        .context("No parent dir for Zode.exe")?
        .to_owned();

    // keep in sync with crates/auto_update_helper/src/updater.rs
    _ = smol::fs::remove_dir(parent.join("updates")).await;
    _ = smol::fs::remove_dir(parent.join("install")).await;
    _ = smol::fs::remove_dir(parent.join("old")).await;

    Ok(())
}

async fn install_release_windows(downloaded_installer: PathBuf) -> Result<Option<PathBuf>> {
    let mut cmd = new_command(&downloaded_installer);
    cmd.arg("/verysilent")
        .arg("/update=true")
        .arg("!desktopicon")
        .arg("!quicklaunchicon");
    let output = cmd.output().await?;
    anyhow::ensure!(
        output.status.success(),
        "failed to start installer: {:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    // We return the path to the update helper program, because it will
    // perform the final steps of the update process, copying the new binary,
    // deleting the old one, and launching the new binary.
    let helper_path = std::env::current_exe()?
        .parent()
        .context("No parent dir for Zode.exe")?
        .join("tools")
        .join("auto_update_helper.exe");
    Ok(Some(helper_path))
}

pub async fn finalize_auto_update_on_quit() {
    let Some(installer_path) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.join("updates")))
    else {
        return;
    };

    // The installer will create a flag file after it finishes updating
    let flag_file = installer_path.join("versions.txt");
    if flag_file.exists()
        && let Some(helper) = installer_path
            .parent()
            .map(|p| p.join("tools").join("auto_update_helper.exe"))
    {
        let mut command = util::command::new_command(helper);
        command.arg("--launch");
        command.arg("false");
        if let Ok(mut cmd) = command.spawn() {
            _ = cmd.status().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use futures::channel::oneshot;
    use gpui::TestAppContext;
    use http_client::{FakeHttpClient, Response};
    use std::{
        rc::Rc,
        sync::{
            Arc,
            atomic::{self, AtomicBool},
        },
        time::Duration,
    };
    use tempfile::tempdir;

    #[test]
    fn a_stable_build_opens_its_entry_on_the_changelog_page() {
        let version: semver::Version = "0.1.10+stable.abc1234".parse().unwrap();
        assert_eq!(
            release_notes_url_for(&version, ReleaseChannel::Stable),
            "https://zodekit.com/changelog#v0.1.10"
        );
    }

    #[test]
    fn other_channels_open_the_github_release_they_were_built_from() {
        let version: semver::Version = "0.1.11-pre+nightly.abc1234".parse().unwrap();
        for channel in [
            ReleaseChannel::Nightly,
            ReleaseChannel::Preview,
            ReleaseChannel::Dev,
        ] {
            assert_eq!(
                release_notes_url_for(&version, channel),
                format!("https://github.com/{RELEASE_REPO}/releases/tag/v0.1.11"),
                "{channel:?}"
            );
        }
    }

    #[ctor::ctor]
    fn init_logger() {
        zlog::init_test();
    }

    use super::*;

    /// A desktop entry naming `icon`, with the icon and the entry last modified at the given
    /// offsets from now.
    fn desktop_entry_with_icon(
        directory: &Path,
        icon_line: &str,
        icon_age: Option<Duration>,
        entry_age: Duration,
    ) -> PathBuf {
        let now = std::time::SystemTime::now();
        let icon = directory.join("zode.png");
        if let Some(icon_age) = icon_age {
            std::fs::write(&icon, b"png").unwrap();
            std::fs::File::options()
                .write(true)
                .open(&icon)
                .unwrap()
                .set_modified(now - icon_age)
                .unwrap();
        }
        let entry = directory.join("io.github.tgiap04.zode.desktop");
        let icon_line = icon_line.replace("{icon}", &icon.to_string_lossy());
        std::fs::write(&entry, format!("[Desktop Entry]\nName=Zode\n{icon_line}\n")).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&entry)
            .unwrap()
            .set_modified(now - entry_age)
            .unwrap();
        entry
    }

    fn modified(path: &Path) -> std::time::SystemTime {
        std::fs::metadata(path).unwrap().modified().unwrap()
    }

    #[test]
    fn an_icon_newer_than_its_desktop_entry_marks_the_entry_modified() {
        let directory = tempdir().unwrap();
        let entry = desktop_entry_with_icon(
            directory.path(),
            "Icon={icon}",
            Some(Duration::from_secs(60)),
            Duration::from_secs(3600),
        );
        let before = modified(&entry);

        assert!(refresh_desktop_entry_after_icon_change(&entry).unwrap());
        assert!(modified(&entry) > before + Duration::from_secs(3000));
        assert!(
            !refresh_desktop_entry_after_icon_change(&entry).unwrap(),
            "a second start leaves the entry alone"
        );
    }

    #[test]
    fn a_desktop_entry_newer_than_its_icon_is_left_alone() {
        let directory = tempdir().unwrap();
        let entry = desktop_entry_with_icon(
            directory.path(),
            "Icon={icon}",
            Some(Duration::from_secs(3600)),
            Duration::from_secs(60),
        );
        let before = modified(&entry);

        assert!(!refresh_desktop_entry_after_icon_change(&entry).unwrap());
        assert_eq!(modified(&entry), before);
    }

    #[test]
    fn a_desktop_entry_without_a_file_icon_is_left_alone() {
        let directory = tempdir().unwrap();
        for icon_line in ["Icon=zode", "Name[en]=Zode", "Icon={icon}"] {
            // The last case names a file icon that does not exist.
            let entry =
                desktop_entry_with_icon(directory.path(), icon_line, None, Duration::from_secs(60));
            let before = modified(&entry);
            assert!(
                !refresh_desktop_entry_after_icon_change(&entry).unwrap(),
                "{icon_line}"
            );
            assert_eq!(modified(&entry), before, "{icon_line}");
        }
        assert!(
            !refresh_desktop_entry_after_icon_change(&directory.path().join("missing.desktop"))
                .unwrap()
        );
    }

    pub(super) struct InstallOverride(pub Rc<dyn Fn(&Path, &AsyncApp) -> Result<Option<PathBuf>>>);
    impl Global for InstallOverride {}

    /// The body the fake download serves, and its digest. Written out rather than computed
    /// so that a change to the payload has to be a deliberate change to the digest too --
    /// a fixture that hashes itself would keep passing through exactly the tampering these
    /// tests exist to catch.
    const FAKE_UPDATE_BODY: &str = "<fake-zed-update>";
    const FAKE_UPDATE_SHA256: &str =
        "8db332cc94a1b4c638f6a6a30296ed6481ad6f0f187158e23127a27e7807e96c";

    #[gpui::test]
    async fn test_auto_update_downloads(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        zlog::init_test();
        let release_available = Arc::new(AtomicBool::new(false));
        // Hashing and writing a release of a hundred megabytes or more must not run on the
        // thread that draws the UI.
        let downloaded_on_main_thread = Arc::new(parking_lot::Mutex::new(None));

        let (dmg_tx, dmg_rx) = oneshot::channel::<String>();

        // Whichever platform the suite runs on, the updater asks for that platform's asset.
        // Deriving the fixture from the same table the code reads keeps this test honest on
        // macOS and on both Linux architectures in CI.
        let asset = asset_name(OS, ARCH).expect("this platform must have a published asset");
        let latest_path = format!("/repos/{RELEASE_REPO}/releases/latest");

        cx.update(|cx| {
            settings::init(cx);

            let current_version = semver::Version::new(0, 100, 0);
            release_channel::init_test(current_version, ReleaseChannel::Stable, cx);

            let release_available = Arc::clone(&release_available);
            let dmg_rx = Arc::new(parking_lot::Mutex::new(Some(dmg_rx)));
            let executor = cx.background_executor().clone();
            let downloaded_on_main_thread = downloaded_on_main_thread.clone();
            let fake_client_http = FakeHttpClient::create(move |req| {
                let release_available = release_available.load(atomic::Ordering::Relaxed);
                let dmg_rx = dmg_rx.clone();
                let latest_path = latest_path.clone();
                let executor = executor.clone();
                let downloaded_on_main_thread = downloaded_on_main_thread.clone();
                async move {
                    if latest_path == req.uri().path() {
                        // A real GitHub release host, because the updater now refuses to
                        // download from anywhere else. The fake client still routes on
                        // the path alone.
                        let (version, download) = if release_available {
                            (
                                "0.100.1",
                                "https://objects.githubusercontent.com/new-download",
                            )
                        } else {
                            (
                                "0.100.0",
                                "https://objects.githubusercontent.com/old-download",
                            )
                        };
                        let body = format!(
                            r#"{{"tag_name":"v{version}","body":"notes for {version}","assets":[{{"name":"{asset}","browser_download_url":"{download}","digest":"sha256:{FAKE_UPDATE_SHA256}"}}]}}"#
                        );
                        return Ok(Response::builder().status(200).body(body.into()).unwrap());
                    } else if req.uri().path() == "/new-download" {
                        *downloaded_on_main_thread.lock() = Some(executor.is_main_thread());
                        return Ok(Response::builder()
                            .status(200)
                            .body({
                                let dmg_rx = dmg_rx.lock().take().unwrap();
                                dmg_rx.await.unwrap().into()
                            })
                            .unwrap());
                    }
                    Ok(Response::builder().status(404).body("".into()).unwrap())
                }
            });
            crate::init(fake_client_http, cx);
        });

        let auto_updater = cx.update(|cx| AutoUpdater::get(cx).expect("auto updater should exist"));

        cx.background_executor.run_until_parked();

        // Nothing happens until it is asked to: `init` starts no check of its own. The one at
        // launch is `check_on_launch`, which `main` calls separately.
        auto_updater.read_with(cx, |updater, _| {
            assert_eq!(updater.status(), AutoUpdateStatus::Idle);
            assert_eq!(updater.current_version(), semver::Version::new(0, 100, 0));
        });

        // Asked while the newest release is the one already installed: it must come back to
        // Idle rather than offering an update, and must not have downloaded anything.
        auto_updater.update(cx, |updater, cx| updater.poll(cx));
        loop {
            cx.background_executor.timer(Duration::from_millis(0)).await;
            cx.run_until_parked();
            if auto_updater.read_with(cx, |updater, _| updater.pending_poll.is_none()) {
                break;
            }
        }
        auto_updater.read_with(cx, |updater, _| {
            assert_eq!(updater.status(), AutoUpdateStatus::Idle);
        });

        release_available.store(true, atomic::Ordering::SeqCst);
        auto_updater.update(cx, |updater, cx| updater.poll(cx));
        cx.background_executor.run_until_parked();

        loop {
            cx.background_executor.timer(Duration::from_millis(0)).await;
            cx.run_until_parked();
            let status = auto_updater.read_with(cx, |updater, _| updater.status());
            if !matches!(status, AutoUpdateStatus::Idle) {
                break;
            }
        }
        // A newer release only gets reported. Nothing is fetched until it is confirmed.
        let status = auto_updater.read_with(cx, |updater, _| updater.status());
        assert_eq!(
            status,
            AutoUpdateStatus::UpdateAvailable {
                version: VersionCheckType::Semantic(semver::Version::new(0, 100, 1))
            }
        );

        let tmp_dir = Arc::new(tempdir().unwrap());

        cx.update(|cx| {
            let tmp_dir = tmp_dir.clone();
            cx.set_global(InstallOverride(Rc::new(move |target_path, _cx| {
                let tmp_dir = tmp_dir.clone();
                let dest_path = tmp_dir.path().join("zed");
                std::fs::copy(&target_path, &dest_path)?;
                Ok(Some(dest_path))
            })));
        });

        auto_updater.update(cx, |updater, cx| updater.download_update(cx));
        loop {
            cx.background_executor.timer(Duration::from_millis(0)).await;
            cx.run_until_parked();
            let status = auto_updater.read_with(cx, |updater, _| updater.status());
            if matches!(status, AutoUpdateStatus::Downloading { .. }) {
                break;
            }
        }

        dmg_tx.send(FAKE_UPDATE_BODY.to_owned()).unwrap();

        loop {
            cx.background_executor.timer(Duration::from_millis(0)).await;
            cx.run_until_parked();
            let status = auto_updater.read_with(cx, |updater, _| updater.status());
            if !matches!(status, AutoUpdateStatus::Downloading { .. }) {
                break;
            }
        }
        let status = auto_updater.read_with(cx, |updater, _| updater.status());
        assert_eq!(
            status,
            AutoUpdateStatus::Updated {
                version: VersionCheckType::Semantic(semver::Version::new(0, 100, 1))
            }
        );
        let will_restart = cx.expect_restart();
        cx.update(|cx| cx.restart());
        let path = will_restart.await.unwrap().unwrap();
        assert_eq!(path, tmp_dir.path().join("zed"));
        assert_eq!(std::fs::read_to_string(path).unwrap(), FAKE_UPDATE_BODY);
        assert_eq!(
            *downloaded_on_main_thread.lock(),
            Some(false),
            "the release must be downloaded and hashed off the main thread"
        );
    }

    #[test]
    fn only_builds_the_menu_check_acts_for_check_on_launch() {
        assert!(checks_on_launch(ReleaseChannel::Stable, false));
        assert!(
            !checks_on_launch(ReleaseChannel::Preview, false),
            "the feed only holds stable releases"
        );
        assert!(!checks_on_launch(ReleaseChannel::Nightly, false));
        assert!(
            !checks_on_launch(ReleaseChannel::Dev, false),
            "a dev build was never released and has nothing to update to"
        );
        assert!(
            !checks_on_launch(ReleaseChannel::Stable, true),
            "a package manager owns the updates of what it installed"
        );
    }

    /// A check at launch runs on every start, often before the network is up. Its failure
    /// is logged rather than shown: nobody pressed anything, so nobody is waiting to hear.
    /// The menu's check keeps reporting its failures.
    #[gpui::test]
    async fn a_failed_check_at_launch_stays_quiet_but_a_requested_one_reports(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        zlog::init_test();
        cx.update(|cx| {
            settings::init(cx);
            release_channel::init_test(semver::Version::new(0, 100, 0), ReleaseChannel::Stable, cx);
            let unreachable = FakeHttpClient::create(|_| async {
                Ok(Response::builder().status(503).body("".into()).unwrap())
            });
            crate::init(unreachable, cx);
        });
        let auto_updater = cx.update(|cx| AutoUpdater::get(cx).expect("auto updater should exist"));

        let settle = async |cx: &mut TestAppContext| loop {
            cx.background_executor.timer(Duration::from_millis(0)).await;
            cx.run_until_parked();
            if auto_updater.read_with(cx, |updater, _| updater.pending_poll.is_none()) {
                break;
            }
        };

        auto_updater.update(cx, |updater, cx| updater.poll_quietly(cx));
        settle(cx).await;
        assert_eq!(
            auto_updater.read_with(cx, |updater, _| updater.status()),
            AutoUpdateStatus::Idle,
            "a check nobody asked for must not leave an error on screen"
        );

        auto_updater.update(cx, |updater, cx| updater.poll(cx));
        settle(cx).await;
        assert!(
            matches!(
                auto_updater.read_with(cx, |updater, _| updater.status()),
                AutoUpdateStatus::Errored { .. }
            ),
            "a check someone asked for reports its failure"
        );
    }

    /// A server that accepts the request and never answers must not keep the updater busy
    /// for the whole session: the menu's check would be refused until the app restarted.
    #[gpui::test]
    async fn a_stalled_check_at_launch_gives_up_and_frees_the_updater(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        zlog::init_test();
        cx.update(|cx| {
            settings::init(cx);
            release_channel::init_test(semver::Version::new(0, 100, 0), ReleaseChannel::Stable, cx);
            let stalled = FakeHttpClient::create(|_| async {
                futures::future::pending::<()>().await;
                Ok(Response::builder().status(503).body("".into()).unwrap())
            });
            crate::init(stalled, cx);
        });
        let auto_updater = cx.update(|cx| AutoUpdater::get(cx).expect("auto updater should exist"));

        auto_updater.update(cx, |updater, cx| updater.poll_quietly(cx));
        cx.run_until_parked();
        assert!(auto_updater.read_with(cx, |updater, _| updater.pending_poll.is_some()));

        cx.background_executor
            .advance_clock(LAUNCH_CHECK_TIMEOUT + Duration::from_secs(1));
        cx.run_until_parked();

        auto_updater.read_with(cx, |updater, _| {
            assert!(updater.pending_poll.is_none());
            assert_eq!(updater.status(), AutoUpdateStatus::Idle);
        });
    }

    /// Someone who presses the menu's check while the one at launch is still running gets
    /// no check of their own -- one runs at a time -- so the running one has to answer them.
    #[gpui::test]
    async fn a_requested_check_during_the_launch_check_hears_its_failure(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        zlog::init_test();
        let (respond_tx, respond_rx) = oneshot::channel::<()>();
        let respond_rx = Arc::new(parking_lot::Mutex::new(Some(respond_rx)));
        cx.update(|cx| {
            settings::init(cx);
            release_channel::init_test(semver::Version::new(0, 100, 0), ReleaseChannel::Stable, cx);
            let slow_and_unreachable = FakeHttpClient::create(move |_| {
                let respond_rx = respond_rx.clone();
                async move {
                    let pending = respond_rx.lock().take();
                    if let Some(respond_rx) = pending {
                        respond_rx.await.ok();
                    }
                    Ok(Response::builder().status(503).body("".into()).unwrap())
                }
            });
            crate::init(slow_and_unreachable, cx);
        });
        let auto_updater = cx.update(|cx| AutoUpdater::get(cx).expect("auto updater should exist"));

        auto_updater.update(cx, |updater, cx| updater.poll_quietly(cx));
        cx.run_until_parked();
        auto_updater.update(cx, |updater, cx| updater.poll(cx));
        respond_tx.send(()).unwrap();
        loop {
            cx.background_executor.timer(Duration::from_millis(0)).await;
            cx.run_until_parked();
            if auto_updater.read_with(cx, |updater, _| updater.pending_poll.is_none()) {
                break;
            }
        }
        assert!(
            matches!(
                auto_updater.read_with(cx, |updater, _| updater.status()),
                AutoUpdateStatus::Errored { .. }
            ),
            "the person who pressed check is waiting to hear that it failed"
        );
    }

    /// The point of the digest is to reject bytes that are not the published ones, and a
    /// test that only ever feeds it matching bytes would pass just as happily if the
    /// comparison were deleted. This one serves a payload GitHub did not vouch for.
    #[gpui::test]
    async fn a_download_that_does_not_match_its_digest_is_refused_and_left_behind(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        let client = FakeHttpClient::create(|_| async move {
            Ok(Response::builder()
                .status(200)
                .body("<tampered-update>".into())
                .unwrap())
        });

        let dir = tempdir().unwrap();
        let target_path = dir.path().join("Zode.dmg");
        let release = ReleaseAsset {
            version: "0.100.1".to_owned(),
            url: "https://objects.githubusercontent.com/new-download".to_owned(),
            // The digest of the body the updater *expected*, not the one served.
            sha256: FAKE_UPDATE_SHA256.to_owned(),
            notes: None,
        };

        let error = download_release(&target_path, release, client)
            .await
            .expect_err("a payload that does not match its digest must be refused");
        assert!(
            error.to_string().contains("checksum mismatch"),
            "unexpected error: {error}"
        );
        assert!(
            !target_path.exists(),
            "rejected bytes must not be left where the installer would read them"
        );
    }

    /// The digest is the whole defence, so an asset without one must stop the update
    /// rather than fall through to an unchecked install.
    #[test]
    fn an_asset_without_a_digest_is_refused() {
        let error = require_sha256("Zode-aarch64.dmg", None)
            .expect_err("an asset with no digest must not yield a checksum");
        assert!(
            error.to_string().contains("no sha256 digest"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn a_malformed_or_foreign_digest_is_refused() {
        for bad in [
            "sha256:not-hex-at-all",
            "sha256:abc",
            "md5:8db332cc94a1b4c638f6a6a30296ed6481ad6f0f187158e23127a27e7807e96c",
            "8db332cc94a1b4c638f6a6a30296ed6481ad6f0f187158e23127a27e7807e96c",
            "",
        ] {
            assert!(
                require_sha256("asset", Some(bad)).is_err(),
                "should have rejected digest {bad:?}"
            );
        }
    }

    #[test]
    fn a_well_formed_digest_is_normalized() {
        let upper = format!("sha256:{}", FAKE_UPDATE_SHA256.to_ascii_uppercase());
        assert_eq!(
            require_sha256("asset", Some(&upper)).unwrap(),
            FAKE_UPDATE_SHA256
        );
    }

    /// A prefix comparison would accept the first two of these. The parsed host must be
    /// compared whole.
    #[test]
    fn only_github_release_hosts_are_downloaded_from() {
        for bad in [
            "https://github.com.example.test/zode.dmg",
            "https://objects.githubusercontent.com.attacker.test/zode.dmg",
            "http://github.com/zode.dmg",
            "file:///etc/passwd",
            "https://example.test/zode.dmg",
            "not a url",
        ] {
            assert!(
                ensure_release_host_is_trusted(bad).is_err(),
                "should have rejected {bad:?}"
            );
        }

        for good in [
            "https://github.com/tgiap04/zode/releases/download/v0.1.1/Zode-aarch64.dmg",
            "https://objects.githubusercontent.com/anything",
            "https://release-assets.githubusercontent.com/anything",
        ] {
            ensure_release_host_is_trusted(good)
                .unwrap_or_else(|error| panic!("should have accepted {good:?}: {error}"));
        }
    }

    #[test]
    fn asset_name_covers_every_published_platform() {
        // The six names the release workflow's validate_release_assets job asserts.
        for (os, arch, expected) in [
            ("macos", "aarch64", "Zode-aarch64.dmg"),
            ("macos", "x86_64", "Zode-x86_64.dmg"),
            ("linux", "aarch64", "zode-linux-aarch64.tar.gz"),
            ("linux", "x86_64", "zode-linux-x86_64.tar.gz"),
            ("windows", "aarch64", "Zode-aarch64.exe"),
            ("windows", "x86_64", "Zode-x86_64.exe"),
        ] {
            assert_eq!(asset_name(os, arch), Some(expected), "{os} {arch}");
        }
    }

    #[test]
    fn asset_name_is_none_for_a_platform_with_no_release() {
        assert_eq!(asset_name("freebsd", "x86_64"), None);
        assert_eq!(asset_name("macos", "riscv64"), None);
    }

    #[test]
    fn test_stable_does_not_update_when_fetched_version_is_not_higher() {
        let installed_version = semver::Version::new(1, 0, 0);
        let status = AutoUpdateStatus::Idle;
        let fetched_version = semver::Version::new(1, 0, 0);

        let newer_version = AutoUpdater::check_if_fetched_version_is_newer(
            installed_version,
            fetched_version.to_string(),
            status,
        );

        assert_eq!(newer_version.unwrap(), None);
    }

    #[test]
    fn test_stable_does_update_when_fetched_version_is_higher() {
        let installed_version = semver::Version::new(1, 0, 0);
        let status = AutoUpdateStatus::Idle;
        let fetched_version = semver::Version::new(1, 0, 1);

        let newer_version = AutoUpdater::check_if_fetched_version_is_newer(
            installed_version,
            fetched_version.to_string(),
            status,
        );

        assert_eq!(
            newer_version.unwrap(),
            Some(VersionCheckType::Semantic(fetched_version))
        );
    }

    #[test]
    fn test_stable_does_not_update_when_fetched_version_is_not_higher_than_cached() {
        let installed_version = semver::Version::new(1, 0, 0);
        let status = AutoUpdateStatus::Updated {
            version: VersionCheckType::Semantic(semver::Version::new(1, 0, 1)),
        };
        let fetched_version = semver::Version::new(1, 0, 1);

        let newer_version = AutoUpdater::check_if_fetched_version_is_newer(
            installed_version,
            fetched_version.to_string(),
            status,
        );

        assert_eq!(newer_version.unwrap(), None);
    }

    #[test]
    fn test_stable_does_update_when_fetched_version_is_higher_than_cached() {
        let installed_version = semver::Version::new(1, 0, 0);
        let status = AutoUpdateStatus::Updated {
            version: VersionCheckType::Semantic(semver::Version::new(1, 0, 1)),
        };
        let fetched_version = semver::Version::new(1, 0, 2);

        let newer_version = AutoUpdater::check_if_fetched_version_is_newer(
            installed_version,
            fetched_version.to_string(),
            status,
        );

        assert_eq!(
            newer_version.unwrap(),
            Some(VersionCheckType::Semantic(fetched_version))
        );
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    async fn test_copying_an_update_marks_the_running_bundle_modified(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        let temp_dir = tempdir().unwrap();
        let source_bundle = temp_dir.path().join("mount").join("Zode.app");
        let running_app_path = temp_dir.path().join("Applications").join("Zode.app");
        // The contents differ in length: rsync skips a file whose size and mtime already match.
        std::fs::create_dir_all(source_bundle.join("Contents")).unwrap();
        std::fs::write(
            source_bundle.join("Contents").join("Info.plist"),
            "new plist",
        )
        .unwrap();
        std::fs::create_dir_all(running_app_path.join("Contents")).unwrap();
        std::fs::write(running_app_path.join("Contents").join("Info.plist"), "old").unwrap();

        // Set after the children exist: creating them would bump the directory's mtime again.
        let build_time = std::time::UNIX_EPOCH + Duration::from_secs(946_684_800);
        std::fs::File::open(&source_bundle)
            .unwrap()
            .set_modified(build_time)
            .unwrap();

        let install_started = std::time::SystemTime::now();
        copy_app_bundle_over_running_app(&source_bundle, &running_app_path)
            .await
            .unwrap();

        assert_eq!(
            std::fs::read_to_string(running_app_path.join("Contents").join("Info.plist")).unwrap(),
            "new plist"
        );
        let modified = std::fs::metadata(&running_app_path)
            .unwrap()
            .modified()
            .unwrap();
        assert!(
            modified + Duration::from_secs(1) >= install_started,
            "the running bundle kept the update's build-time mtime {modified:?}"
        );
    }

    #[cfg(not(target_os = "windows"))]
    fn write_file(path: &Path, contents: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    /// Packs `<root>/<app_folder>` into `<root>/update.tar.gz`, the layout `bundle-linux` ships.
    #[cfg(not(target_os = "windows"))]
    async fn pack_linux_update(
        root: &Path,
        app_folder: &str,
        editor_binary: &str,
        contents: &str,
    ) -> PathBuf {
        write_file(
            &root
                .join("payload")
                .join(app_folder)
                .join("libexec")
                .join(editor_binary),
            contents,
        );
        let archive = root.join("update.tar.gz");
        let output = new_command("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(root.join("payload"))
            .arg(app_folder)
            .output()
            .await
            .unwrap();
        assert!(output.status.success());
        archive
    }

    #[cfg(not(target_os = "windows"))]
    #[gpui::test]
    async fn a_linux_update_installs_zode_app_under_local_by_default(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        let root = tempdir().unwrap();
        let home = root.path().join("home");
        let zed_editor = home.join(".local/zed.app/libexec/zed-editor");
        let zed_cli = home.join(".local/bin/zed");
        write_file(&zed_editor, "real zed editor");
        write_file(&zed_cli, "real zed cli");
        let archive =
            pack_linux_update(root.path(), "zode.app", "zode-editor", "new zode editor").await;

        let installed = install_linux_tarball(
            &root.path().join("work"),
            &archive,
            "stable",
            &root.path().join("elsewhere/zode-editor"),
            &home,
        )
        .await
        .unwrap();

        assert_eq!(installed, home.join(".local/zode.app/libexec/zode-editor"));
        assert_eq!(
            std::fs::read_to_string(&installed).unwrap(),
            "new zode editor"
        );
        assert_eq!(
            std::fs::read_to_string(&zed_editor).unwrap(),
            "real zed editor"
        );
        assert_eq!(std::fs::read_to_string(&zed_cli).unwrap(), "real zed cli");
    }

    #[cfg(not(target_os = "windows"))]
    #[gpui::test]
    async fn a_linux_update_replaces_the_running_install_in_its_own_prefix(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();
        let root = tempdir().unwrap();
        let home = root.path().join("home");
        let prefix = root.path().join("opt");
        let running = prefix.join("zode-nightly.app/libexec/zode-editor");
        write_file(&running, "old");
        let stray = prefix.join("zode-nightly.app/stray");
        write_file(&stray, "left over");
        let archive = pack_linux_update(
            root.path(),
            "zode-nightly.app",
            "zode-editor",
            "new nightly editor",
        )
        .await;

        let installed = install_linux_tarball(
            &root.path().join("work"),
            &archive,
            "nightly",
            &running,
            &home,
        )
        .await
        .unwrap();

        assert_eq!(installed, running);
        assert_eq!(
            std::fs::read_to_string(&running).unwrap(),
            "new nightly editor"
        );
        assert!(
            !stray.exists(),
            "rsync --delete should drop files the update lacks"
        );
        assert!(!home.join(".local").exists());
    }

    #[cfg(not(target_os = "windows"))]
    #[gpui::test]
    async fn a_linux_update_laid_out_as_zed_app_is_refused(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        let root = tempdir().unwrap();
        let home = root.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let archive = pack_linux_update(root.path(), "zed.app", "zed-editor", "old layout").await;

        let error = install_linux_tarball(
            &root.path().join("work"),
            &archive,
            "stable",
            &root.path().join("elsewhere/zode-editor"),
            &home,
        )
        .await
        .unwrap_err();

        let message = format!("{error:#}");
        assert!(message.contains("zode.app"), "{message}");
        assert!(message.contains("zed.app"), "{message}");
        assert!(!home.join(".local").exists());
    }
}
