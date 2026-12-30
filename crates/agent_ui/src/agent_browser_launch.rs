//! Starting an agent's MCP servers and handing them to its launch, for an
//! agent on this machine or inside WSL.

use crate::AgentView;
use crate::agent_browser_mcp::{
    CommandLine, McpLaunch, mcp_launch, takes_session_mcp_server, zode_server,
};
use agent_toolkit::mcp_servers::{McpServer, McpTransport};
use gpui::{App, BackgroundExecutor, Context, SharedString, Task, WeakEntity, Window};
use project::{Project, agent_server_store::AgentId};
use remote::{RemoteConnectionOptions, WslConnectionOptions};
use std::{
    fs::File,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};
use util::ResultExt as _;
use workspace::{AgentBrowserToolsServer, AgentDeviceTab, AgentDeviceTools, Workspace};

/// The first word that parses as a version decides: the CLI may print its
/// name before it, or an update notice after it.
pub(crate) fn opencode_version_has_service(output: &str) -> anyhow::Result<bool> {
    output
        .split_whitespace()
        .find_map(|word| semver::Version::parse(word.strip_prefix('v').unwrap_or(word)).ok())
        .map(|version| version.major >= 2)
        .ok_or_else(|| anyhow::anyhow!("no version in OpenCode --version output"))
}

/// A probe that fails keeps the launch the CLI had before v2 rather than
/// failing the tab: the probe only picks how the server is wired.
pub(crate) fn opencode_standalone_from_probe(probe: anyhow::Result<String>) -> bool {
    match probe.and_then(|output| opencode_version_has_service(&output)) {
        Ok(standalone) => standalone,
        Err(error) => {
            log::warn!("assuming OpenCode before v2: {error:#}");
            false
        }
    }
}

/// How long an agent's launch waits for its browser tools.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Where an agent runs, as far as reaching the tools goes.
pub(crate) enum BrowserToolsHost {
    /// On this machine, beside the server.
    Local,
    /// Inside WSL, which runs this machine's `zode.exe` for it: the bridge is
    /// a Windows process, so it reaches the Windows socket, and only the paths
    /// the agent itself reads are turned into WSL ones.
    Wsl(WslConnectionOptions),
}

impl BrowserToolsHost {
    /// `None` where an agent cannot reach a socket on this machine: over SSH,
    /// in a container, or in WSL without Windows interop.
    pub(crate) fn of(project: &Project, cx: &App) -> Option<Self> {
        if project.is_local() {
            return Some(Self::Local);
        }
        if !project.is_via_wsl_with_host_interop(cx) {
            return None;
        }
        match project.remote_connection_options(cx)? {
            RemoteConnectionOptions::Wsl(options) => Some(Self::Wsl(options)),
            _ => None,
        }
    }

    /// `path` on this machine as the agent names it.
    pub(crate) async fn agent_path(&self, path: &Path) -> anyhow::Result<String> {
        match self {
            Self::Local => Ok(path.to_string_lossy().into_owned()),
            Self::Wsl(options) => options.abs_windows_path_to_wsl_path(path).await,
        }
    }
}

/// Starts the MCP server with browser tools for an agent about to launch, when
/// the agent takes a per-session server and the browser and the setting are
/// both on. The caller has already checked the agent can reach it.
pub(crate) fn start_browser_tools(
    agent: &AgentId,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Task<anyhow::Result<AgentBrowserToolsServer>>> {
    let browser = cx.try_global::<workspace::InIdeBrowser>()?;
    if !(browser.available && browser.agent_browser_tools && takes_session_mcp_server(agent)) {
        return None;
    }
    let tools = cx.try_global::<workspace::AgentBrowserTools>()?.clone();
    Some(tools.start(window.window_handle(), workspace, cx))
}

/// Starts the MCP server over simulators and emulators for an agent about to
/// launch, when the agent takes a per-session server and the user has the
/// device tools on. The caller has already checked the agent is on this
/// computer.
pub(crate) fn start_device_tools(
    agent: &AgentId,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut Context<AgentView>,
) -> Option<Task<anyhow::Result<AgentBrowserToolsServer>>> {
    if !takes_session_mcp_server(agent) {
        return None;
    }
    let tools = cx.try_global::<AgentDeviceTools>()?.clone();
    let view = cx.weak_entity();
    let fallback = SharedString::from(agent.as_ref().to_string());
    let tab = AgentDeviceTab {
        window: window.window_handle(),
        workspace,
        name: Rc::new(move |cx| {
            view.upgrade()
                .map_or_else(|| fallback.clone(), |view| view.read(cx).tab_label())
        }),
    };
    tools.start(tab, cx)
}

/// The MCP servers an agent about to launch gets.
#[derive(Default)]
pub(crate) struct McpServers {
    pub(crate) browser: Option<Task<anyhow::Result<AgentBrowserToolsServer>>>,
    /// The tools an agent starts and talks to other agents with.
    pub(crate) agents: Option<Task<anyhow::Result<AgentBrowserToolsServer>>>,
    /// The tools an agent drives simulators and emulators with.
    pub(crate) devices: Option<Task<anyhow::Result<AgentBrowserToolsServer>>>,
    /// The user's own list.
    pub(crate) user: Vec<McpServer>,
}

/// What has to live as long as the agent: Zode's servers, and the directory
/// its config was written to.
pub(crate) struct McpKeepAlive {
    _servers: Vec<AgentBrowserToolsServer>,
    _config_dir: ConfigDirectory,
}

/// Waits for Zode's servers and writes the config the agent reads them and the
/// user's from. A failure leaves the agent without the server that failed
/// rather than without a launch.
pub(crate) async fn connect_mcp_servers(
    agent: &AgentId,
    servers: McpServers,
    host: Option<&BrowserToolsHost>,
    executor: BackgroundExecutor,
    opencode_standalone: bool,
    through_cmd: bool,
) -> Option<(McpLaunch, McpKeepAlive)> {
    let host = host?;
    let start = async |name: &'static str, task: Option<Task<_>>| {
        within(CONNECT_TIMEOUT, &executor, task?)
            .await
            .inspect_err(|error| log::warn!("starting {name} for {agent} failed: {error:#}"))
            .ok()
            .map(|server: AgentBrowserToolsServer| (name, server))
    };
    let (browser, agents, devices) = futures::join!(
        start(workspace::AGENT_BROWSER_MCP_SERVER_NAME, servers.browser),
        start(crate::orchestration::SERVER_NAME, servers.agents),
        start(workspace::AGENT_DEVICES_MCP_SERVER_NAME, servers.devices),
    );
    let own: Vec<_> = browser.into_iter().chain(agents).chain(devices).collect();
    if own.is_empty() && servers.user.is_empty() {
        return None;
    }

    let write = async {
        let config_dir = private_directory()?;
        let agent_config_dir = match host {
            BrowserToolsHost::Local => None,
            BrowserToolsHost::Wsl(_) => Some(host.agent_path(config_dir.path()).await?),
        };
        let mut all = Vec::new();
        let zode = host.agent_path(&std::env::current_exe()?).await?;
        all.extend(
            own.iter()
                .map(|(name, server)| zode_server(name, &zode, &server.socket_path)),
        );
        let local_zode = matches!(host, BrowserToolsHost::Local).then_some(zode.as_str());
        let (user, left_out, files) = behind_sign_ins(servers.user, local_zode, config_dir.path())?;
        all.extend(user);
        let launch = mcp_launch(
            agent,
            &all,
            config_dir.path(),
            agent_config_dir.as_deref(),
            opencode_standalone,
            CommandLine {
                zode: local_zode,
                through_cmd,
            },
        );
        let mut launch = match launch {
            Some(launch) => launch,
            // The launch still tells of them.
            None if !left_out.is_empty() => McpLaunch::default(),
            None => anyhow::bail!("{agent} takes none of them"),
        };
        launch.left_out.extend(left_out);
        launch.files.extend(files);
        for (path, contents) in &launch.files {
            write_private(path, contents)?;
        }
        anyhow::Ok((launch, config_dir))
    };
    // Asking WSL for its paths starts `wsl.exe`, which a restarting distro can
    // hold up for good; the agent starts without servers rather than not at all.
    let (launch, config_dir) = within(CONNECT_TIMEOUT, &executor, write)
        .await
        .inspect_err(|error| log::warn!("handing MCP servers to {agent} failed: {error:#}"))
        .ok()?;
    Some((
        launch,
        McpKeepAlive {
            _servers: own.into_iter().map(|(_, server)| server).collect(),
            _config_dir: config_dir,
        },
    ))
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// What a test that calls `init` has swept in place of the real temporary
    /// folder, which is the developer's own.
    static SWEPT_IN_TESTS: std::cell::RefCell<Option<PathBuf>> = Default::default();
}

const DIRECTORY_PREFIX: &str = "zode-mcp-";
/// Locked for as long as the directory it is in is in use, and written to once
/// it is locked.
const IN_USE_FILE: &str = "zode-in-use.lock";

struct ConfigDirectory {
    // Before the directory, so that it is closed by the time that is removed.
    _in_use: Option<File>,
    directory: tempfile::TempDir,
}

impl ConfigDirectory {
    fn path(&self) -> &Path {
        self.directory.path()
    }
}

/// What a test has swept when it is asked to sweep the real temporary folder:
/// nothing, unless it named a folder of its own.
#[cfg(any(test, feature = "test-support"))]
fn swept_in_tests(temporary: &Path) -> Option<PathBuf> {
    if temporary == std::env::temp_dir() {
        SWEPT_IN_TESTS.with_borrow(Clone::clone)
    } else {
        Some(temporary.to_path_buf())
    }
}

/// Removes the MCP config directories in `temporary`, keys and all, whose Zode
/// ended without removing them. One whose owner cannot be told is left. Blocking.
pub(crate) fn delete_abandoned_config_directories(temporary: &Path) {
    // Tests call `init`, which passes the real temporary folder.
    #[cfg(any(test, feature = "test-support"))]
    let Some(temporary) = &swept_in_tests(temporary) else {
        return;
    };
    let entries = match std::fs::read_dir(temporary) {
        Ok(entries) => entries,
        Err(error) => {
            log::warn!(
                "looking for old MCP config in {}: {error}",
                temporary.display()
            );
            return;
        }
    };
    for entry in entries.flatten() {
        let is_ours = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(DIRECTORY_PREFIX))
            // The entry's own type: a link to a directory is none.
            && entry.file_type().is_ok_and(|kind| kind.is_dir());
        let path = entry.path();
        if is_ours
            && is_abandoned(&path)
            && let Err(error) = std::fs::remove_dir_all(&path)
            // Another Zode starting now may have been first.
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("removing old MCP config {}: {error}", path.display());
        }
    }
}

/// Whether the Zode that made `directory` is gone: the lock it took is free.
fn is_abandoned(directory: &Path) -> bool {
    let in_use = directory.join(IN_USE_FILE);
    if !std::fs::symlink_metadata(&in_use).is_ok_and(|metadata| metadata.is_file()) {
        return false;
    }
    // Never created here: a directory without one is to stay without one.
    let Ok(file) = File::options().read(true).write(true).open(&in_use) else {
        return false;
    };
    // It is empty from being made until it has been locked.
    file.try_lock().is_ok() && file.metadata().is_ok_and(|metadata| metadata.len() > 0)
}

fn mark_in_use(directory: &Path) -> anyhow::Result<File> {
    let file = agent_toolkit::store::lock(&directory.join(IN_USE_FILE))?;
    std::io::Write::write_all(&mut &file, b"in use")?;
    Ok(file)
}

/// A temporary directory of this user's only: their servers come with keys.
/// Windows and macOS keep each user's temporary files apart. Linux has one
/// `/tmp` for all, and `tempfile` leaves the mode to the umask unless told.
fn private_directory() -> std::io::Result<ConfigDirectory> {
    private_directory_in(&std::env::temp_dir())
}

fn private_directory_in(temporary: &Path) -> std::io::Result<ConfigDirectory> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(DIRECTORY_PREFIX);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let directory = builder.tempdir_in(temporary)?;
    // Without the lock the agent has its servers all the same; only a Zode that
    // is killed leaves the directory behind.
    let in_use = mark_in_use(directory.path()).log_err();
    Ok(ConfigDirectory {
        _in_use: in_use,
        directory,
    })
}

fn write_private(path: &Path, contents: &str) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    std::io::Write::write_all(&mut options.open(path)?, contents.as_bytes())
}

/// The user's servers with each one they signed in to as a command that starts
/// `zode`, which forwards to it: the agent is given no token. The names of
/// those left out, and the files that describe the others, come along.
#[allow(clippy::type_complexity)]
fn behind_sign_ins(
    servers: Vec<McpServer>,
    zode: Option<&str>,
    config_dir: &Path,
) -> anyhow::Result<(Vec<McpServer>, Vec<String>, Vec<(PathBuf, String)>)> {
    let mut reachable = Vec::with_capacity(servers.len());
    let mut left_out = Vec::new();
    let mut files = Vec::new();
    for (index, mut server) in servers.into_iter().enumerate() {
        if let Some(described) = server.behind_sign_in() {
            let Some(zode) = zode else {
                left_out.push(format!(
                    "{} (a sign-in does not reach into WSL)",
                    server.name
                ));
                continue;
            };
            // Not by its name, which the list's file can hold anything as.
            let file = config_dir.join(format!("signed-in-{index}.json"));
            server.transport = McpTransport::Stdio {
                command: zode.to_string(),
                args: vec!["--run-mcp".to_string(), file.to_string_lossy().into_owned()],
                env: Default::default(),
            };
            files.push((file, serde_json::to_string(&described)?));
        }
        reachable.push(server);
    }
    Ok((reachable, left_out, files))
}

async fn within<T>(
    limit: Duration,
    executor: &BackgroundExecutor,
    work: impl Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    let timeout = async {
        executor.timer(limit).await;
        Err(anyhow::anyhow!("gave up after {} seconds", limit.as_secs()))
    };
    futures::future::select(Box::pin(work), Box::pin(timeout))
        .await
        .factor_first()
        .0
}

#[cfg(test)]
mod tests {
    use super::*;
    use project::agent_server_store::CLAUDE_CODE_AGENT_ID;

    fn browser(start: Task<anyhow::Result<AgentBrowserToolsServer>>) -> McpServers {
        McpServers {
            browser: Some(start),
            ..McpServers::default()
        }
    }

    #[gpui::test]
    async fn the_device_tools_are_handed_over_beside_the_others(cx: &mut gpui::TestAppContext) {
        let server = |socket: &str| {
            Some(Task::ready(Ok(AgentBrowserToolsServer {
                socket_path: PathBuf::from(socket),
                config_dir: PathBuf::from("/tmp"),
                keep_alive: Box::new(()),
            })))
        };
        let servers = McpServers {
            browser: server("/tmp/browser.sock"),
            devices: server("/tmp/devices.sock"),
            ..McpServers::default()
        };
        let (launch, _keep_alive) = connect_mcp_servers(
            &claude(),
            servers,
            Some(&BrowserToolsHost::Local),
            cx.background_executor.clone(),
            false,
            false,
        )
        .await
        .unwrap();
        let config = &launch.files[0].1;
        for expected in ["zode_devices", "/tmp/devices.sock", "/tmp/browser.sock"] {
            assert!(config.contains(expected), "{expected} is missing: {config}");
        }
    }

    #[gpui::test]
    async fn the_users_servers_are_attached_though_the_browser_tools_failed(
        cx: &mut gpui::TestAppContext,
    ) {
        let executor = cx.background_executor.clone();
        let servers = McpServers {
            browser: Some(Task::ready(Err(anyhow::anyhow!("no socket")))),
            user: agent_toolkit::mcp_servers::parse("https://mcp.example.com").unwrap(),
            ..McpServers::default()
        };
        let (launch, keep_alive) = connect_mcp_servers(
            &claude(),
            servers,
            Some(&BrowserToolsHost::Local),
            executor,
            false,
            false,
        )
        .await
        .unwrap();
        let path = launch.files[0].0.clone();
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("mcp.example.com")
        );
        drop(keep_alive);
        assert!(!path.exists(), "the keys in it go with the tab");
    }

    fn signed_in() -> Vec<McpServer> {
        let mut servers = agent_toolkit::mcp_servers::parse(
            r#"{"far": {"url": "https://mcp.example.com/mcp", "headers": {"X-Key": "s3cret"}},
                "open": {"url": "https://open.example.com/mcp"}}"#,
        )
        .unwrap();
        servers[0].signed_in = true;
        servers
    }

    #[gpui::test]
    async fn a_signed_in_server_is_handed_over_as_a_command_of_zodes(
        cx: &mut gpui::TestAppContext,
    ) {
        for agent in [
            CLAUDE_CODE_AGENT_ID,
            project::agent_server_store::CODEX_AGENT_ID,
            project::agent_server_store::COPILOT_AGENT_ID,
            project::agent_server_store::OPENCODE_AGENT_ID,
        ] {
            let servers = McpServers {
                user: signed_in(),
                ..McpServers::default()
            };
            let (launch, _keep_alive) = connect_mcp_servers(
                &AgentId(agent.into()),
                servers,
                Some(&BrowserToolsHost::Local),
                cx.background_executor.clone(),
                false,
                false,
            )
            .await
            .unwrap();
            assert!(launch.left_out.is_empty());
            let told = format!("{:?} {:?}", launch.args, launch.env);
            assert!(!told.contains("s3cret"), "{agent}: {told}");
            let description = launch
                .files
                .iter()
                .find(|(path, _)| path.ends_with("signed-in-0.json"))
                .unwrap_or_else(|| panic!("{agent} is given no description"));
            assert!(description.0.exists());
            let described: serde_json::Value = serde_json::from_str(&description.1).unwrap();
            assert_eq!(described["type"], "signed_in");
            assert_eq!(described["url"], "https://mcp.example.com/mcp");
            let agents: String = launch
                .files
                .iter()
                .filter(|(path, _)| *path != description.0)
                .map(|(_, contents)| contents.as_str())
                .collect();
            assert!(agents.contains("--run-mcp"), "{agent}: {agents}");
            assert!(!agents.contains("mcp.example.com"), "{agent}: {agents}");
            assert!((agents + &told).contains("open.example.com"));
        }
    }

    #[test]
    fn a_signed_in_server_is_left_out_of_wsl_and_told_of() {
        let (servers, left_out, files) =
            behind_sign_ins(signed_in(), None, Path::new("/tmp/x")).unwrap();
        let names: Vec<_> = servers.iter().map(|server| server.name.as_str()).collect();
        assert_eq!(names, ["open"]);
        assert_eq!(left_out, ["far (a sign-in does not reach into WSL)"]);
        assert!(files.is_empty());
    }

    fn claude() -> AgentId {
        AgentId(CLAUDE_CODE_AGENT_ID.into())
    }

    #[test]
    fn only_opencode_v2_and_newer_need_a_private_server() {
        assert!(!opencode_version_has_service("1.14.20\n").unwrap());
        assert!(opencode_version_has_service("v2.6.4\n").unwrap());
        assert!(opencode_version_has_service("opencode v2.6.4\n").unwrap());
        assert!(opencode_version_has_service("2.0.0-beta.1").unwrap());
        assert!(opencode_version_has_service("unexpected output").is_err());
        assert!(!opencode_version_has_service("opencode version 1.2.3\n").unwrap());
        assert!(
            opencode_version_has_service("2.6.4\nUpdate available: 3.0.0\n").unwrap(),
            "the version comes before any notice the CLI prints after it"
        );
        assert!(!opencode_version_has_service("\n  1.14.20  \n").unwrap());
    }

    #[test]
    fn a_failed_opencode_version_probe_launches_the_shared_server_mode() {
        assert!(!opencode_standalone_from_probe(Err(anyhow::anyhow!(
            "timed out"
        ))));
        assert!(!opencode_standalone_from_probe(Ok("garbled".to_string())));
        assert!(!opencode_standalone_from_probe(Ok("1.14.20".to_string())));
        assert!(opencode_standalone_from_probe(Ok("2.6.4".to_string())));
    }

    #[gpui::test]
    async fn an_agent_launches_without_tools_when_they_cannot_start(cx: &mut gpui::TestAppContext) {
        let executor = cx.background_executor.clone();
        let failed = Task::ready(Err(anyhow::anyhow!("no socket")));
        let connected = connect_mcp_servers(
            &claude(),
            browser(failed),
            Some(&BrowserToolsHost::Local),
            executor,
            false,
            false,
        )
        .await;
        assert!(connected.is_none());
    }

    #[gpui::test]
    async fn an_agent_out_of_reach_launches_without_tools(cx: &mut gpui::TestAppContext) {
        let executor = cx.background_executor.clone();
        let never = cx.foreground_executor.spawn(futures::future::pending());
        assert!(
            connect_mcp_servers(&claude(), browser(never), None, executor, false, false)
                .await
                .is_none()
        );
    }

    #[gpui::test]
    async fn a_server_that_never_starts_holds_the_launch_up_for_ten_seconds_at_most(
        cx: &mut gpui::TestAppContext,
    ) {
        let executor = cx.background_executor.clone();
        let never = cx.foreground_executor.spawn(futures::future::pending());
        let launch = cx.foreground_executor.spawn({
            let executor = executor.clone();
            async move {
                connect_mcp_servers(
                    &claude(),
                    browser(never),
                    Some(&BrowserToolsHost::Local),
                    executor,
                    false,
                    false,
                )
                .await
                .is_none()
            }
        });
        cx.run_until_parked();
        executor.advance_clock(CONNECT_TIMEOUT + Duration::from_secs(1));
        cx.run_until_parked();
        assert!(launch.await, "the agent starts, without tools");
    }

    /// A folder as a Zode that was killed leaves it.
    fn left_behind(temporary: &Path) -> PathBuf {
        let ConfigDirectory { _in_use, directory } = private_directory_in(temporary).unwrap();
        std::fs::write(directory.path().join("claude-mcp.json"), "a key").unwrap();
        drop(_in_use);
        directory.keep()
    }

    #[test]
    fn only_folders_no_running_zode_holds_are_removed() {
        let temporary = tempfile::tempdir().unwrap();
        let temporary = temporary.path();
        let abandoned = left_behind(temporary);
        let in_use = private_directory_in(temporary).unwrap();

        // One of a Zode that keeps no lock file, or not this code's at all.
        let without_lock = temporary.join("zode-mcp-without-lock");
        std::fs::create_dir(&without_lock).unwrap();
        std::fs::write(without_lock.join("claude-mcp.json"), "a key").unwrap();
        // Made, and not locked yet.
        let being_made = temporary.join("zode-mcp-being-made");
        std::fs::create_dir(&being_made).unwrap();
        std::fs::write(being_made.join(IN_USE_FILE), "").unwrap();

        let renamed = |name: &str, parent: &Path| {
            std::fs::create_dir_all(parent).unwrap();
            let to = parent.join(name);
            std::fs::rename(left_behind(temporary), &to).unwrap();
            to
        };
        let another_prefix = renamed("zode-one-off-mcp", temporary);
        let further_down = renamed("zode-mcp-nested", &temporary.join("someone-elses"));
        let file = temporary.join("zode-mcp-file");
        std::fs::write(&file, "").unwrap();

        delete_abandoned_config_directories(temporary);

        assert!(!abandoned.exists(), "no Zode holds it");
        assert!(in_use.path().exists(), "a running Zode holds it");
        for kept in [
            &without_lock,
            &being_made,
            &another_prefix,
            &further_down,
            &file,
        ] {
            assert!(kept.exists(), "{}", kept.display());
        }
        assert!(without_lock.join("claude-mcp.json").exists());
        assert!(
            !without_lock.join(IN_USE_FILE).exists(),
            "judging leaves no trace"
        );

        let path = in_use.path().to_path_buf();
        drop(in_use);
        assert!(!path.exists(), "the keys in it go with the tab");
    }

    #[cfg(unix)]
    fn link_folder(target: &Path, link: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    #[cfg(windows)]
    #[allow(clippy::disallowed_methods, reason = "a test may block")]
    fn link_folder(target: &Path, link: &Path) {
        // A junction, unlike a symbolic link, needs no privilege.
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
    }

    #[test]
    fn a_link_is_not_followed() {
        let temporary = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let target = left_behind(elsewhere.path());
        let link = temporary.path().join("zode-mcp-link");
        link_folder(&target, &link);

        delete_abandoned_config_directories(temporary.path());

        assert!(target.join("claude-mcp.json").exists());
        assert!(std::fs::symlink_metadata(&link).is_ok());
    }

    #[gpui::test]
    async fn starting_zode_removes_what_a_killed_one_left(cx: &mut gpui::TestAppContext) {
        let temporary = tempfile::tempdir().unwrap();
        let abandoned = left_behind(temporary.path());
        SWEPT_IN_TESTS.set(Some(temporary.path().to_path_buf()));
        cx.update(|cx| {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            cx.set_global(db::AppDatabase::test_new());
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            crate::init(cx);
        });
        cx.run_until_parked();
        SWEPT_IN_TESTS.set(None);
        assert!(!abandoned.exists());
        // What every other test that calls `init` gets.
        assert_eq!(swept_in_tests(&std::env::temp_dir()), None);
    }

    #[cfg(unix)]
    #[test]
    fn nobody_else_can_read_the_config() {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let directory = private_directory().unwrap();
        assert_eq!(mode(directory.path()), 0o700);
        let file = directory.path().join("claude-mcp.json");
        write_private(&file, "{}").unwrap();
        assert_eq!(mode(&file), 0o600);
    }
}
