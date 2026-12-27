//! What an agent's tools may do to a running simulator or emulator. A physical
//! phone cannot be named here: every command takes a [`VirtualDevice`], which
//! [`find_virtual_device`] makes only from an emulator's serial or the UDID of
//! a simulator `simctl` lists. Nothing here boots, stops, erases or deletes.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail};
use util::ResultExt as _;

use crate::android_devices::{self, AdbState, is_emulator_serial};
use crate::android_sdk::locate_android_sdk;
use crate::host::{HostOs, HostSystem, ToolInvocation, ToolOutput, ToolRunner, is_rooted};
use crate::input_validation::{validate_identifier, validate_udid};
use crate::ios_simulators::{self, XCRUN, run_simctl};
use crate::local_host::MAX_TOOL_OUTPUT_BYTES;
use crate::screen_tree::{ScreenTree, parse_screen_tree};
use crate::{DeviceKey, DeviceState, SectionState};

pub const MAX_SCREENSHOT_BYTES: u64 = 10 * 1024 * 1024;
const MAX_DUMP_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_TYPED_TEXT_CHARS: usize = 1000;
const MAX_COORDINATE: u32 = 100_000;
const MAX_SWIPE_MILLISECONDS: u32 = 10_000;
pub const DEFAULT_LOG_LINES: usize = 200;
pub const MAX_LOG_LINES: usize = 1000;
pub const DEFAULT_LOG_MINUTES: u32 = 2;
pub const MAX_LOG_MINUTES: u32 = 60;
const MAX_LOG_LINE_CHARS: usize = 1000;
const MAX_LOG_BYTES: usize = 64 * 1024;

const PICTURE_TIMEOUT: Duration = Duration::from_secs(30);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(180);
const LOG_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceLink {
    Simulator { udid: String },
    Emulator { adb: PathBuf, serial: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VirtualDevice {
    pub key: DeviceKey,
    pub name: String,
    pub link: DeviceLink,
}

impl VirtualDevice {
    /// The `adb` and serial of an emulator, for `action`, which Xcode has no
    /// command for on a simulator.
    fn emulator(&self, action: &str) -> anyhow::Result<(&Path, &str)> {
        match &self.link {
            DeviceLink::Emulator { adb, serial } => Ok((adb, serial)),
            DeviceLink::Simulator { .. } => Err(anyhow!(
                "Xcode has no command to {action} on an iOS simulator, so this works on Android \
                 emulators only. A simulator can be pictured, have an app installed and launched, \
                 and have its log read."
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceButton {
    Home,
    Back,
    Rotate,
}

#[derive(Debug)]
pub struct Screenshot {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// The simulators and the emulators, without ever asking after a phone.
pub async fn discover_virtual(
    host: &dyn HostSystem,
    runner: &dyn ToolRunner,
) -> (SectionState, SectionState) {
    let simulators = async {
        if host.os() != HostOs::MacOs {
            return SectionState::Unsupported {
                reason: "iOS simulators need a Mac with Xcode.".to_string(),
            };
        }
        match ios_simulators::check_xcode(runner).await {
            Ok(()) => ios_simulators::read_simulators(runner).await,
            Err(state) => state,
        }
    };
    // `adb devices` names the phones too; only the emulators are kept.
    let emulators = async { crate::discover_android(host, runner).await.0 };
    futures::join!(simulators, emulators)
}

/// The running simulator or emulator called `id`.
pub async fn find_virtual_device(
    host: &dyn HostSystem,
    runner: &dyn ToolRunner,
    id: &str,
) -> anyhow::Result<VirtualDevice> {
    if is_emulator_serial(id) {
        find_emulator(host, runner, id).await
    } else if validate_udid(id).is_ok() {
        find_simulator(host, runner, id).await
    } else {
        Err(not_virtual(id))
    }
}

fn not_virtual(id: &str) -> anyhow::Error {
    let shown: String = id.chars().take(100).collect();
    anyhow!(
        "{shown:?} is not a simulator or emulator. Zode never drives a physical phone; \
         device_list shows the devices that can be used."
    )
}

async fn find_emulator(
    host: &dyn HostSystem,
    runner: &dyn ToolRunner,
    serial: &str,
) -> anyhow::Result<VirtualDevice> {
    let adb = locate_android_sdk(host)
        .context("The Android SDK was not found.")?
        .adb;
    let entries = android_devices::read_adb_devices(runner, &adb)
        .await
        .map_err(|message| anyhow!(message))?;
    if !entries
        .iter()
        .any(|entry| entry.serial == serial && entry.state == AdbState::Device)
    {
        bail!("{serial} is not running. The user can boot it in the Devices panel.");
    }
    let serials = [serial.to_string()];
    let avd_name = android_devices::emulator_avd_names(runner, &adb, &serials)
        .await
        .remove(serial);
    let (key, name) = match avd_name {
        Some(avd_name) => {
            let name = avd_name.replace('_', " ");
            (DeviceKey::Avd(avd_name), name)
        }
        None => (
            DeviceKey::AndroidSerial(serial.to_string()),
            format!("Emulator ({serial})"),
        ),
    };
    Ok(VirtualDevice {
        key,
        name,
        link: DeviceLink::Emulator {
            adb,
            serial: serial.to_string(),
        },
    })
}

async fn find_simulator(
    host: &dyn HostSystem,
    runner: &dyn ToolRunner,
    udid: &str,
) -> anyhow::Result<VirtualDevice> {
    if host.os() != HostOs::MacOs || ios_simulators::check_xcode(runner).await.is_err() {
        return Err(not_virtual(udid));
    }
    let device = ios_simulators::read_simulator(runner, udid)
        .await
        .map_err(|message| anyhow!(message))?
        .ok_or_else(|| not_virtual(udid))?;
    if device.state != DeviceState::Running {
        bail!(
            "{} is not running. The user can boot it in the Devices panel.",
            device.name
        );
    }
    Ok(VirtualDevice {
        key: device.key,
        name: device.name,
        link: DeviceLink::Simulator {
            udid: udid.to_string(),
        },
    })
}

async fn run(
    runner: &dyn ToolRunner,
    invocation: ToolInvocation,
    failure: &str,
) -> anyhow::Result<ToolOutput> {
    let output = runner.run(invocation).await?;
    if !output.success() {
        bail!("{failure}: {}", output.failure_message());
    }
    Ok(output)
}

fn adb_call(adb: &Path, serial: &str, args: &[&str]) -> ToolInvocation {
    ToolInvocation::new(adb, ["-s", serial].iter().chain(args).copied())
}

async fn simctl(
    runner: &dyn ToolRunner,
    args: &[&str],
    timeout: Duration,
    failure: &str,
) -> anyhow::Result<ToolOutput> {
    let invocation =
        ToolInvocation::new(XCRUN, ["simctl"].iter().chain(args).copied()).with_timeout(timeout);
    let output = run_simctl(runner, invocation).await?;
    if !output.success() {
        bail!("{failure}: {}", output.failure_message());
    }
    Ok(output)
}

fn text_of(path: &Path) -> anyhow::Result<&str> {
    path.to_str()
        .with_context(|| format!("{} is not readable as text", path.display()))
}

/// Has the emulator write a file, with `make` and the file's name on the device
/// as its last word, brings it to `file`, and takes it off the device whatever
/// came of that. Text would not survive the trip through the tool's output.
async fn fetch_from_emulator(
    runner: &dyn ToolRunner,
    adb: &Path,
    serial: &str,
    make: &[&str],
    folder: &Path,
    file: &Path,
) -> anyhow::Result<()> {
    // The temporary folder's name is this run's own, so two agents never share
    // a file on the device.
    let name = folder
        .file_name()
        .and_then(|name| name.to_str())
        .context("the temporary folder has no name")?;
    let extension = file.extension().and_then(|extension| extension.to_str());
    let remote = format!("/data/local/tmp/{name}.{}", extension.unwrap_or("tmp"));
    let mut args = make.to_vec();
    args.push(&remote);
    let fetched = async {
        let made = run(
            runner,
            adb_call(adb, serial, &args).with_timeout(PICTURE_TIMEOUT),
            "the emulator could not do it",
        )
        .await?;
        // `uiautomator` exits 0 when it gives up.
        if let Some(line) = made
            .combined()
            .lines()
            .find(|line| line.starts_with("ERROR:"))
        {
            bail!("the emulator could not do it: {line}");
        }
        run(
            runner,
            adb_call(adb, serial, &["pull", &remote, text_of(file)?]).with_timeout(PICTURE_TIMEOUT),
            "could not fetch the file from the emulator",
        )
        .await?;
        Ok(())
    }
    .await;
    run(
        runner,
        adb_call(adb, serial, &["shell", "rm", "-f", &remote]),
        "could not remove the file from the emulator",
    )
    .await
    .log_err();
    fetched
}

pub async fn screenshot(
    host: &dyn HostSystem,
    runner: &dyn ToolRunner,
    device: &VirtualDevice,
) -> anyhow::Result<Screenshot> {
    let folder = host
        .create_temp_dir("screen")
        .context("could not make a temporary folder")?;
    let file = folder.join("screen.png");
    let taken = async {
        match &device.link {
            DeviceLink::Simulator { udid } => {
                let args = ["io", udid, "screenshot", "--type=png", text_of(&file)?];
                simctl(
                    runner,
                    &args,
                    PICTURE_TIMEOUT,
                    "could not take the screenshot",
                )
                .await?;
            }
            DeviceLink::Emulator { adb, serial } => {
                let make = ["shell", "screencap", "-p"];
                fetch_from_emulator(runner, adb, serial, &make, &folder, &file).await?;
            }
        }
        let png = host
            .read_at_most(&file, MAX_SCREENSHOT_BYTES)
            .context("could not read the screenshot")?;
        let (width, height) = png_size(&png)?;
        Ok(Screenshot { png, width, height })
    }
    .await;
    host.remove_dir_all(&folder).log_err();
    taken
}

fn png_size(png: &[u8]) -> anyhow::Result<(u32, u32)> {
    const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    const END: &[u8] = b"\0\0\0\0IEND\xae\x42\x60\x82";
    if png.is_empty() {
        bail!("the screenshot came back empty");
    }
    if !png.starts_with(SIGNATURE) {
        bail!("the screenshot is not a PNG picture");
    }
    if !png.ends_with(END) {
        bail!("the screenshot is cut off");
    }
    let number = |from: usize| {
        let bytes: [u8; 4] = png.get(from..from + 4)?.try_into().ok()?;
        Some(u32::from_be_bytes(bytes)).filter(|number| *number > 0)
    };
    number(16)
        .zip(number(20))
        .context("the screenshot is not a PNG picture")
}

pub async fn describe_screen(
    host: &dyn HostSystem,
    runner: &dyn ToolRunner,
    device: &VirtualDevice,
) -> anyhow::Result<ScreenTree> {
    let (adb, serial) = device.emulator("read the screen")?;
    let folder = host
        .create_temp_dir("ui")
        .context("could not make a temporary folder")?;
    let file = folder.join("ui.xml");
    let read = async {
        let make = ["shell", "uiautomator", "dump"];
        fetch_from_emulator(runner, adb, serial, &make, &folder, &file).await?;
        let dump = host
            .read_at_most(&file, MAX_DUMP_BYTES)
            .context("could not read the dump of the screen")?;
        parse_screen_tree(&String::from_utf8_lossy(&dump))
    }
    .await;
    host.remove_dir_all(&folder).log_err();
    read
}

async fn input(
    runner: &dyn ToolRunner,
    adb: &Path,
    serial: &str,
    args: &[&str],
) -> anyhow::Result<()> {
    let mut all = vec!["shell", "input"];
    all.extend_from_slice(args);
    run(
        runner,
        adb_call(adb, serial, &all),
        "the input was not taken",
    )
    .await?;
    Ok(())
}

fn check_point((x, y): (u32, u32)) -> anyhow::Result<()> {
    if x > MAX_COORDINATE || y > MAX_COORDINATE {
        bail!("{x},{y} is not on any screen");
    }
    Ok(())
}

pub async fn tap(
    runner: &dyn ToolRunner,
    device: &VirtualDevice,
    x: u32,
    y: u32,
) -> anyhow::Result<()> {
    let (adb, serial) = device.emulator("tap")?;
    check_point((x, y))?;
    input(
        runner,
        adb,
        serial,
        &["tap", &x.to_string(), &y.to_string()],
    )
    .await
}

pub async fn swipe(
    runner: &dyn ToolRunner,
    device: &VirtualDevice,
    from: (u32, u32),
    to: (u32, u32),
    milliseconds: u32,
) -> anyhow::Result<()> {
    let (adb, serial) = device.emulator("swipe")?;
    check_point(from)?;
    check_point(to)?;
    if !(1..=MAX_SWIPE_MILLISECONDS).contains(&milliseconds) {
        bail!("a swipe takes 1 to {MAX_SWIPE_MILLISECONDS} milliseconds");
    }
    let numbers = [from.0, from.1, to.0, to.1, milliseconds].map(|number| number.to_string());
    let mut args = vec!["swipe"];
    args.extend(numbers.iter().map(String::as_str));
    input(runner, adb, serial, &args).await
}

pub async fn type_text(
    runner: &dyn ToolRunner,
    device: &VirtualDevice,
    text: &str,
) -> anyhow::Result<()> {
    let (adb, serial) = device.emulator("type")?;
    if text.is_empty() {
        bail!("there is no text to type");
    }
    if text.chars().count() > MAX_TYPED_TEXT_CHARS {
        bail!("at most {MAX_TYPED_TEXT_CHARS} characters can be typed at once");
    }
    if let Some(character) = text
        .chars()
        .find(|character| !(' '..='~').contains(character))
    {
        bail!(
            "Android's input command cannot type {character:?}: only printable ASCII, without \
             line breaks or tabs"
        );
    }
    for piece in pieces_for_input(text) {
        input(
            runner,
            adb,
            serial,
            &["text", &quoted_for_device_shell(piece)],
        )
        .await?;
    }
    Ok(())
}

/// `input text` types "%s" as a space, so the two are sent apart.
fn pieces_for_input(text: &str) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut start = 0;
    for (index, _) in text.match_indices("%s") {
        pieces.push(&text[start..=index]);
        start = index + 1;
    }
    pieces.push(&text[start..]);
    pieces
}

/// `adb shell` joins its words into one line for the device's `sh`, which
/// takes everything between single quotes as it is.
fn quoted_for_device_shell(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

pub async fn press_button(
    runner: &dyn ToolRunner,
    device: &VirtualDevice,
    button: DeviceButton,
) -> anyhow::Result<()> {
    let (adb, serial) = device.emulator("press a button")?;
    let key = match button {
        DeviceButton::Home => "KEYCODE_HOME",
        DeviceButton::Back => "KEYCODE_BACK",
        DeviceButton::Rotate => {
            let output = run(
                runner,
                adb_call(adb, serial, &["emu", "rotate"]),
                "could not rotate the emulator",
            )
            .await?;
            // The console reports a refused command as "KO" while adb exits 0.
            if output.stdout.trim_start().starts_with("KO") {
                bail!("could not rotate the emulator: {}", output.stdout.trim());
            }
            return Ok(());
        }
    };
    input(runner, adb, serial, &["keyevent", key]).await
}

/// `app` must be rooted: the caller has checked whose it is.
pub async fn install_app(
    runner: &dyn ToolRunner,
    device: &VirtualDevice,
    app: &Path,
) -> anyhow::Result<()> {
    let (extension, what) = match &device.link {
        DeviceLink::Simulator { .. } => ("app", "a .app built for the simulator"),
        DeviceLink::Emulator { .. } => ("apk", "an .apk"),
    };
    if !is_rooted(app) || app.extension().and_then(|found| found.to_str()) != Some(extension) {
        bail!("{} takes {what}, given by its full path", device.name);
    }
    let app = text_of(app)?;
    match &device.link {
        DeviceLink::Simulator { udid } => {
            let args = ["install", udid, app];
            simctl(runner, &args, INSTALL_TIMEOUT, "could not install the app").await?;
        }
        DeviceLink::Emulator { adb, serial } => {
            let output = run(
                runner,
                adb_call(adb, serial, &["install", "-r", app]).with_timeout(INSTALL_TIMEOUT),
                "could not install the app",
            )
            .await?;
            if output.combined().contains("Failure [") {
                bail!("could not install the app: {}", output.failure_message());
            }
        }
    }
    Ok(())
}

/// The process name of the user's app `app_id` on a simulator.
async fn simulator_app_process(
    runner: &dyn ToolRunner,
    udid: &str,
    app_id: &str,
    device: &str,
) -> anyhow::Result<Option<String>> {
    let args = ["appinfo", udid, app_id];
    let output = simctl(runner, &args, PICTURE_TIMEOUT, "could not look the app up").await?;
    let value = |name: &str| {
        output.stdout.lines().find_map(|line| {
            let value = line.trim().strip_prefix(name)?.strip_prefix(" = ")?;
            Some(value.strip_suffix(';')?.trim_matches('"').to_string())
        })
    };
    if value("ApplicationType").as_deref() != Some("User") {
        return Err(not_installed(app_id, device));
    }
    Ok(value("CFBundleExecutable"))
}

/// Refuses anything but an app the user installed on the emulator.
async fn require_users_app(
    runner: &dyn ToolRunner,
    adb: &Path,
    serial: &str,
    app_id: &str,
    device: &str,
) -> anyhow::Result<()> {
    // `-3`: what was installed on the device, not what came with it.
    let installed = run(
        runner,
        adb_call(
            adb,
            serial,
            &["shell", "pm", "list", "packages", "-3", app_id],
        ),
        "could not look the app up",
    )
    .await?;
    let wanted = format!("package:{app_id}");
    if !installed.stdout.lines().any(|line| line.trim() == wanted) {
        return Err(not_installed(app_id, device));
    }
    Ok(())
}

fn not_installed(app_id: &str, device: &str) -> anyhow::Error {
    anyhow!(
        "{app_id} is not an app installed on {device}; install it with device_install. The \
         system's own apps are not used."
    )
}

pub async fn launch_app(
    runner: &dyn ToolRunner,
    device: &VirtualDevice,
    app_id: &str,
) -> anyhow::Result<()> {
    validate_identifier("application id", app_id)?;
    match &device.link {
        DeviceLink::Simulator { udid } => {
            simulator_app_process(runner, udid, app_id, &device.name).await?;
            let args = ["launch", udid, app_id];
            simctl(runner, &args, PICTURE_TIMEOUT, "could not launch the app").await?;
        }
        DeviceLink::Emulator { adb, serial } => {
            require_users_app(runner, adb, serial, app_id, &device.name).await?;
            let category = "android.intent.category.LAUNCHER";
            let args = ["shell", "monkey", "-p", app_id, "-c", category, "1"];
            let output = run(
                runner,
                adb_call(adb, serial, &args),
                "could not launch the app",
            )
            .await?;
            if output.combined().contains("monkey aborted") {
                bail!("{app_id} has nothing to open from the launcher");
            }
        }
    }
    Ok(())
}

pub async fn read_app_log(
    runner: &dyn ToolRunner,
    device: &VirtualDevice,
    app_id: &str,
    lines: usize,
    minutes: u32,
) -> anyhow::Result<String> {
    validate_identifier("application id", app_id)?;
    let lines = lines.clamp(1, MAX_LOG_LINES);
    match &device.link {
        DeviceLink::Simulator { udid } => {
            let process = simulator_app_process(runner, udid, app_id, &device.name)
                .await?
                .filter(|name| !name.contains(|c: char| c.is_control() || c == '\\' || c == '"'))
                .with_context(|| format!("could not tell the process name of {app_id}"))?;
            let last = format!("{}m", minutes.clamp(1, MAX_LOG_MINUTES));
            let predicate = format!("process == \"{process}\"");
            let args = [
                "spawn",
                udid,
                "log",
                "show",
                "--style",
                "compact",
                "--last",
                &last,
                "--predicate",
                &predicate,
            ];
            let output = simctl(runner, &args, LOG_TIMEOUT, "could not read the log").await?;
            Ok(bounded_log(&output.stdout, lines))
        }
        DeviceLink::Emulator { adb, serial } => {
            require_users_app(runner, adb, serial, app_id, &device.name).await?;
            let pid = runner
                .run(adb_call(adb, serial, &["shell", "pidof", app_id]))
                .await?
                .stdout
                .split_whitespace()
                .find_map(|word| word.parse::<u32>().ok());
            let count = lines.to_string();
            let logcat = |args: Vec<&str>| {
                run(
                    runner,
                    adb_call(adb, serial, &args).with_timeout(LOG_TIMEOUT),
                    "could not read the log",
                )
            };
            match pid {
                Some(pid) => {
                    let process = format!("--pid={pid}");
                    let output = logcat(vec!["logcat", "-d", &process, "-t", &count]).await?;
                    Ok(bounded_log(&output.stdout, lines))
                }
                None => {
                    let output = logcat(vec![
                        "logcat",
                        "-d",
                        "-b",
                        "crash",
                        "-v",
                        "threadtime",
                        "-t",
                        "1000",
                    ])
                    .await?;
                    let crash = crashes_of(&output.stdout, app_id);
                    Ok(format!(
                        "{app_id} is not running. What the crash log holds of it:\n{}",
                        bounded_log(&crash, lines)
                    ))
                }
            }
        }
    }
}

/// The lines of the crash log written by processes that were `app_id`'s: the
/// buffer holds every app's crashes.
fn crashes_of(log: &str, app_id: &str) -> String {
    let marker = format!("Process: {app_id}, PID: ");
    let pids: Vec<&str> = log
        .lines()
        .filter(|line| line.contains(&marker))
        .filter_map(|line| line.split_whitespace().nth(2))
        .collect();
    log.lines()
        .filter(|line| {
            line.split_whitespace()
                .nth(2)
                .is_some_and(|pid| pids.contains(&pid))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The newest `lines` lines of `log`, each and all together cut to a size an
/// agent can take.
fn bounded_log(log: &str, lines: usize) -> String {
    let mut newest = Vec::new();
    let mut size = 0;
    for line in log.lines().rev().take(lines) {
        let end = line
            .char_indices()
            .nth(MAX_LOG_LINE_CHARS)
            .map_or(line.len(), |(end, _)| end);
        size += end + 1;
        if size > MAX_LOG_BYTES {
            break;
        }
        newest.push(&line[..end]);
    }
    if newest.is_empty() {
        return "The log has nothing from the app.".to_string();
    }
    newest.reverse();
    let mut text = newest.join("\n");
    // Only the first bytes of a tool's output are kept, so the end is lost.
    if log.len() as u64 >= MAX_TOOL_OUTPUT_BYTES {
        text.push_str("\n(The log was too long and its newest lines are missing: ask for less.)");
    }
    text
}
