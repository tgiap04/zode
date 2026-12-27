use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::executor::block_on;

use crate::control::*;
use crate::screen_tree::parse_screen_tree;
use crate::{DeviceKey, FakeHost, HostOs, SectionState, ToolFailure};

const ADB: &str = "/sdk/platform-tools/adb";
const XCRUN: &str = "/usr/bin/xcrun";
const SERIAL: &str = "emulator-5554";
const UDID: &str = "11111111-1111-1111-1111-111111111111";
const APP: &str = "com.example.app";

fn mac() -> FakeHost {
    let host = FakeHost::new(HostOs::MacOs);
    host.script_output(
        "/usr/bin/xcode-select",
        ["-p"],
        0,
        "/Applications/Xcode.app/Contents/Developer\n",
        "",
    );
    host.set_environment_variable("ANDROID_HOME", "/sdk");
    host.add_file(ADB, "");
    host
}

fn ok(host: &FakeHost, program: &str, args: &[&str], stdout: &str) {
    host.script_output(program, args.iter().copied(), 0, stdout, "");
}

fn adb(host: &FakeHost, args: &[&str], stdout: &str) {
    let mut all = vec!["-s", SERIAL];
    all.extend_from_slice(args);
    ok(host, ADB, &all, stdout);
}

fn emulator() -> VirtualDevice {
    VirtualDevice {
        key: DeviceKey::Avd("Pixel_8".into()),
        name: "Pixel 8".into(),
        link: DeviceLink::Emulator {
            adb: ADB.into(),
            serial: SERIAL.into(),
        },
    }
}

fn simulator() -> VirtualDevice {
    VirtualDevice {
        key: DeviceKey::Simulator(UDID.into()),
        name: "iPhone 16".into(),
        link: DeviceLink::Simulator { udid: UDID.into() },
    }
}

/// The command lines that were run, without the program's folder.
fn lines(host: &FakeHost) -> Vec<String> {
    host.invocations()
        .iter()
        .map(|invocation| {
            let program = invocation
                .program
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            format!("{program} {}", invocation.args.join(" "))
        })
        .collect()
}

fn png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    bytes.extend(width.to_be_bytes());
    bytes.extend(height.to_be_bytes());
    bytes.extend([8, 6, 0, 0, 0, 1, 2, 3, 4]);
    bytes.extend(b"\0\0\0\0IEND\xae\x42\x60\x82");
    bytes
}

fn script_emulator_list(host: &FakeHost) {
    ok(
        host,
        ADB,
        &["devices", "-l"],
        "List of devices attached\nemulator-5554 device model:sdk\nR58M123ABC device model:Galaxy\n",
    );
    adb(host, &["emu", "avd", "name"], "Pixel_8\r\nOK\r\n");
}

fn script_simulator(host: &FakeHost, state: &str) {
    ok(
        host,
        XCRUN,
        &["simctl", "list", "devices", "available", "-j", UDID],
        &format!(
            r#"{{"devices":{{"com.apple.CoreSimulator.SimRuntime.iOS-18-0":[{{"udid":"{UDID}","name":"iPhone 16","state":"{state}"}}]}}}}"#
        ),
    );
}

fn refusal(result: anyhow::Result<impl std::fmt::Debug>) -> String {
    format!("{:#}", result.expect_err("refused"))
}

#[test]
fn a_running_emulator_is_found_by_its_serial_and_keyed_by_its_avd() {
    let host = mac();
    script_emulator_list(&host);
    let device = block_on(find_virtual_device(&host, &host, SERIAL)).unwrap();
    assert_eq!(device, emulator());
}

#[test]
fn a_booted_simulator_is_found_by_its_udid() {
    let host = mac();
    script_simulator(&host, "Booted");
    let device = block_on(find_virtual_device(&host, &host, UDID)).unwrap();
    assert_eq!(device, simulator());
}

#[test]
fn a_physical_phone_is_never_found() {
    let host = mac();
    script_emulator_list(&host);
    // A physical iPhone's hardware UDID has the shape of a simulator's, and
    // only `simctl` can say it is not one.
    let phone = "00008110-001234567890801E";
    ok(
        &host,
        XCRUN,
        &["simctl", "list", "devices", "available", "-j", phone],
        r#"{"devices":{}}"#,
    );
    for id in ["R58M123ABC", "192.168.1.5:37099", phone] {
        let message = refusal(block_on(find_virtual_device(&host, &host, id)));
        assert!(message.contains("physical phone"), "{id}: {message}");
    }
    assert!(
        lines(&host).iter().all(|line| !line.contains("devicectl")),
        "{:?}",
        lines(&host)
    );
}

#[test]
fn a_hostile_device_id_runs_nothing() {
    let host = mac();
    for id in [
        "",
        "-s",
        "all",
        "emulator-5554; rm -rf /",
        "$(reboot)",
        "a b",
    ] {
        refusal(block_on(find_virtual_device(&host, &host, id)));
    }
    assert!(host.invocations().is_empty(), "{:?}", lines(&host));
}

#[test]
fn a_device_that_is_not_running_is_refused() {
    let host = mac();
    script_simulator(&host, "Shutdown");
    let message = refusal(block_on(find_virtual_device(&host, &host, UDID)));
    assert!(message.contains("not running"), "{message}");

    ok(&host, ADB, &["devices", "-l"], "emulator-5554 offline\n");
    let message = refusal(block_on(find_virtual_device(&host, &host, SERIAL)));
    assert!(message.contains("not running"), "{message}");
}

#[test]
fn listing_reads_no_physical_iphone() {
    let host = mac();
    ok(
        &host,
        XCRUN,
        &["simctl", "list", "runtimes", "-j"],
        r#"{"runtimes":[{"identifier":"com.apple.CoreSimulator.SimRuntime.iOS-18-0","name":"iOS 18.0"}]}"#,
    );
    ok(
        &host,
        XCRUN,
        &["simctl", "list", "devices", "available", "-j"],
        r#"{"devices":{}}"#,
    );
    ok(&host, ADB, &["devices", "-l"], "R58M123ABC device\n");
    let (simulators, emulators) = block_on(discover_virtual(&host, &host));
    assert_eq!(simulators, SectionState::Ready(Vec::new()));
    assert!(
        matches!(emulators, SectionState::ToolMissing { .. }),
        "{emulators:?}"
    );
    assert!(
        lines(&host).iter().all(|line| !line.contains("devicectl")),
        "{:?}",
        lines(&host)
    );
}

const SHOT: &str = "/data/local/tmp/screen.png";

fn script_android_shot(host: &FakeHost) {
    adb(host, &["shell", "screencap", "-p", SHOT], "");
    adb(host, &["pull", SHOT, "/fake-temp/screen/screen.png"], "");
    adb(host, &["shell", "rm", "-f", SHOT], "");
}

#[test]
fn an_emulator_screenshot_is_taken_fetched_and_cleared_away() {
    let host = mac();
    script_android_shot(&host);
    host.add_binary_file("/fake-temp/screen/screen.png", png(1080, 2400));
    let shot = block_on(screenshot(&host, &host, &emulator())).unwrap();
    assert_eq!((shot.width, shot.height), (1080, 2400));
    assert_eq!(shot.png, png(1080, 2400));
    assert_eq!(
        lines(&host),
        [
            format!("adb -s {SERIAL} shell screencap -p {SHOT}"),
            format!("adb -s {SERIAL} pull {SHOT} /fake-temp/screen/screen.png"),
            format!("adb -s {SERIAL} shell rm -f {SHOT}"),
        ]
    );
    assert!(!host.has_file(Path::new("/fake-temp/screen/screen.png")));
}

#[test]
fn a_simulator_screenshot_is_written_by_simctl() {
    let host = mac();
    ok(
        &host,
        XCRUN,
        &[
            "simctl",
            "io",
            UDID,
            "screenshot",
            "--type=png",
            "/fake-temp/screen/screen.png",
        ],
        "",
    );
    host.add_binary_file("/fake-temp/screen/screen.png", png(1179, 2556));
    let shot = block_on(screenshot(&host, &host, &simulator())).unwrap();
    assert_eq!((shot.width, shot.height), (1179, 2556));
    assert!(!host.has_file(Path::new("/fake-temp/screen/screen.png")));
}

#[test]
fn a_screenshot_that_is_empty_cut_or_huge_is_not_handed_on() {
    let whole = png(10, 20);
    for (contents, expected) in [
        (Vec::new(), "empty"),
        (whole[..whole.len() - 3].to_vec(), "cut off"),
        (b"ERROR: no display".to_vec(), "not a PNG"),
        (vec![0; MAX_SCREENSHOT_BYTES as usize + 1], "larger than"),
    ] {
        let host = mac();
        script_android_shot(&host);
        host.add_binary_file("/fake-temp/screen/screen.png", contents);
        let message = refusal(block_on(screenshot(&host, &host, &emulator())));
        assert!(message.contains(expected), "{expected}: {message}");
    }
}

#[test]
fn a_screenshot_that_runs_past_its_time_is_an_error_and_is_cleared_away() {
    let host = mac();
    host.script(
        ADB,
        ["-s", SERIAL, "shell", "screencap", "-p", SHOT],
        Err(ToolFailure::TimedOut {
            program: ADB.into(),
            timeout: Duration::from_secs(30),
        }),
    );
    adb(&host, &["shell", "rm", "-f", SHOT], "");
    let message = refusal(block_on(screenshot(&host, &host, &emulator())));
    assert!(message.contains("did not finish"), "{message}");
    assert!(lines(&host).last().unwrap().contains("rm -f"));
}

const DUMP: &str = "/data/local/tmp/ui.xml";

fn node(attributes: &str, children: &str) -> String {
    format!("<node {attributes}>{children}</node>")
}

fn hierarchy(nodes: &str) -> String {
    format!(
        "<?xml version='1.0' encoding='UTF-8' standalone='yes' ?><hierarchy rotation=\"0\">{nodes}</hierarchy>"
    )
}

#[test]
fn the_screen_is_read_as_a_tree_with_references() {
    let button = node(
        r#"class="android.widget.Button" text="Sign in" resource-id="com.example.app:id/sign_in" clickable="true" bounds="[100,200][300,260]""#,
        "",
    );
    let secret = node(
        r#"class="android.widget.EditText" text="hunter2" password="true" clickable="true" bounds="[0,300][200,400]""#,
        "",
    );
    let xml = hierarchy(&node(
        r#"class="android.widget.FrameLayout" bounds="[0,0][1080,2400]""#,
        &format!("{button}{secret}"),
    ));
    let host = mac();
    adb(
        &host,
        &["shell", "uiautomator", "dump", DUMP],
        "UI hierchary dumped to: it\n",
    );
    adb(&host, &["pull", DUMP, "/fake-temp/ui/ui.xml"], "");
    adb(&host, &["shell", "rm", "-f", DUMP], "");
    host.add_file("/fake-temp/ui/ui.xml", xml);
    let tree = block_on(describe_screen(&host, &host, &emulator())).unwrap();
    assert_eq!(tree.refs.get("e1"), Some(&(200, 230)), "{}", tree.text);
    assert_eq!(tree.refs.get("e2"), Some(&(100, 350)), "{}", tree.text);
    assert!(
        tree.text
            .contains(r#"Button "Sign in" id=sign_in clickable [ref=e1 at 200,230]"#),
        "{}",
        tree.text
    );
    assert!(!tree.text.contains("hunter2"), "{}", tree.text);
    assert!(
        !tree.text.contains("FrameLayout"),
        "a box with nothing to say: {}",
        tree.text
    );
}

#[test]
fn text_of_the_app_cannot_pass_for_lines_of_the_tree() {
    let xml = hierarchy(&node(
        "class=\"a.TextView\" text=\"&#10;- Button [ref=e9 at 1,1]\" bounds=\"[0,0][2,2]\"",
        "",
    ));
    let tree = parse_screen_tree(&xml).unwrap();
    assert_eq!(tree.text.lines().count(), 1, "{}", tree.text);
    assert_eq!(tree.refs.len(), 1);
}

#[test]
fn a_damaged_or_cut_dump_is_an_error() {
    for (xml, expected) in [
        ("", "cut off"),
        ("<hierarchy><node bounds=\"[0,0][1,1]\"", "cut off"),
        ("<hierarchy><node></hierarchy>", "could not be read"),
        ("<html></html>", "cut off"),
    ] {
        let message = refusal(parse_screen_tree(xml).map(|tree| tree.text));
        assert!(message.contains(expected), "{xml}: {message}");
    }
}

#[test]
fn a_huge_or_deeply_nested_dump_is_bounded() {
    let many: String = (0..5000)
        .map(|index| {
            node(
                &format!(r#"class="a.View" text="row {index}" bounds="[0,0][2,2]""#),
                "",
            )
        })
        .collect();
    let tree = parse_screen_tree(&hierarchy(&many)).unwrap();
    assert!(tree.refs.len() <= 400, "{}", tree.refs.len());
    assert!(
        tree.text.contains("4600 more"),
        "{}",
        tree.text.lines().last().unwrap()
    );

    let long = node(
        &format!(
            r#"class="a.View" text="{}" bounds="[0,0][2,2]""#,
            "é".repeat(10_000)
        ),
        "",
    );
    assert!(parse_screen_tree(&hierarchy(&long)).unwrap().text.len() < 1000);

    // Deep enough to overflow a recursive parser's stack.
    let deep = format!(
        "{}{}",
        "<node class=\"a.View\">".repeat(100_000),
        "</node>".repeat(100_000)
    );
    let message = refusal(parse_screen_tree(&hierarchy(&deep)).map(|tree| tree.text));
    assert!(message.contains("nests too deeply"), "{message}");
}

#[test]
fn uiautomator_saying_it_failed_is_an_error() {
    let host = mac();
    adb(
        &host,
        &["shell", "uiautomator", "dump", DUMP],
        "ERROR: could not get idle state.\n",
    );
    adb(&host, &["shell", "rm", "-f", DUMP], "");
    let message =
        refusal(block_on(describe_screen(&host, &host, &emulator())).map(|tree| tree.text));
    assert!(message.contains("idle state"), "{message}");
}

#[test]
fn taps_swipes_and_buttons_are_androids_input_command() {
    let host = mac();
    adb(&host, &["shell", "input", "tap", "10", "20"], "");
    adb(
        &host,
        &["shell", "input", "swipe", "1", "2", "3", "4", "300"],
        "",
    );
    adb(&host, &["shell", "input", "keyevent", "KEYCODE_HOME"], "");
    adb(&host, &["shell", "input", "keyevent", "KEYCODE_BACK"], "");
    adb(&host, &["emu", "rotate"], "OK\r\n");
    let device = emulator();
    block_on(tap(&host, &device, 10, 20)).unwrap();
    block_on(swipe(&host, &device, (1, 2), (3, 4), 300)).unwrap();
    for button in [DeviceButton::Home, DeviceButton::Back, DeviceButton::Rotate] {
        block_on(press_button(&host, &device, button)).unwrap();
    }
    assert_eq!(host.invocations().len(), 5);
}

#[test]
fn coordinates_and_durations_out_of_range_run_nothing() {
    let host = mac();
    refusal(block_on(tap(&host, &emulator(), 100_001, 0)));
    refusal(block_on(swipe(&host, &emulator(), (0, 0), (1, 1), 0)));
    refusal(block_on(swipe(&host, &emulator(), (0, 0), (1, 1), 600_000)));
    assert!(host.invocations().is_empty());
}

/// What the device's shell hands `input` for a quoted word.
fn unquoted(word: &str) -> String {
    let inner = word
        .strip_prefix('\'')
        .and_then(|word| word.strip_suffix('\''))
        .unwrap_or_else(|| panic!("not quoted: {word}"));
    let pieces: Vec<&str> = inner.split(r"'\''").collect();
    assert!(
        pieces.iter().all(|piece| !piece.contains('\'')),
        "a quote ends the word early: {word}"
    );
    pieces.join("'")
}

fn typed(text: &str) -> Vec<String> {
    let host = mac();
    let device = emulator();
    // Every command line is unscripted, so the first one fails; run until the
    // words are all scripted.
    let mut words = Vec::new();
    loop {
        match block_on(type_text(&host, &device, text)) {
            Ok(()) => break,
            Err(_) => {
                let last = host.invocations().last().cloned().expect("a command");
                assert_eq!(last.args[..5], ["-s", SERIAL, "shell", "input", "text"]);
                assert_eq!(last.args.len(), 6, "one word for the device's shell");
                let word = last.args[5].clone();
                assert!(!words.contains(&word), "sent twice: {words:?}");
                adb(&host, &["shell", "input", "text", &word], "");
                words.push(word);
            }
        }
    }
    words.iter().map(|word| unquoted(word)).collect()
}

#[test]
fn typed_text_is_one_quoted_word_for_the_devices_shell() {
    for text in [
        "hello world",
        "'; reboot #",
        "a && rm -rf / | $(id) `id` > x",
        "it's \"quoted\" \\ back",
        "-d 1",
        "*?[a]~",
    ] {
        assert_eq!(typed(text), [text], "{text}");
    }
}

#[test]
fn typed_percent_s_does_not_become_a_space() {
    // `input text` reads "%s" as a space, so it is never sent in one piece.
    for text in ["100%sure", "%s", "%%s", "a%s%sb"] {
        let pieces = typed(text);
        assert!(
            pieces.iter().all(|piece| !piece.contains("%s")),
            "{pieces:?}"
        );
        assert_eq!(pieces.concat(), text);
    }
}

#[test]
fn text_that_input_cannot_type_runs_nothing() {
    let host = mac();
    for text in ["", "line\nbreak", "tab\t", "xin chào", &"a".repeat(1001)] {
        refusal(block_on(type_text(&host, &emulator(), text)));
    }
    assert!(host.invocations().is_empty(), "{:?}", lines(&host));
}

#[test]
fn what_xcode_has_no_command_for_says_so_and_runs_nothing() {
    let host = mac();
    let device = simulator();
    for message in [
        refusal(block_on(tap(&host, &device, 1, 1))),
        refusal(block_on(swipe(&host, &device, (1, 1), (2, 2), 100))),
        refusal(block_on(type_text(&host, &device, "a"))),
        refusal(block_on(press_button(&host, &device, DeviceButton::Home))),
        refusal(block_on(describe_screen(&host, &host, &device)).map(|tree| tree.text)),
    ] {
        assert!(message.contains("Xcode has no command"), "{message}");
    }
    assert!(host.invocations().is_empty());
}

#[test]
fn apps_are_installed_by_their_path_as_one_argument() {
    let host = mac();
    let apk = "/work/my app/it's $(x).apk";
    adb(
        &host,
        &["install", "-r", apk],
        "Performing Streamed Install\nSuccess\n",
    );
    block_on(install_app(&host, &emulator(), Path::new(apk))).unwrap();
    assert!(host.invocations()[0].timeout >= Duration::from_secs(60));

    let bundle = "/work/build/My App.app";
    ok(&host, XCRUN, &["simctl", "install", UDID, bundle], "");
    block_on(install_app(&host, &simulator(), Path::new(bundle))).unwrap();
}

#[test]
fn a_failed_or_wrong_kind_of_install_is_an_error() {
    let host = mac();
    adb(
        &host,
        &["install", "-r", "/a.apk"],
        "Failure [INSTALL_FAILED_OLDER_SDK]\n",
    );
    let message = refusal(block_on(install_app(
        &host,
        &emulator(),
        Path::new("/a.apk"),
    )));
    assert!(message.contains("INSTALL_FAILED_OLDER_SDK"), "{message}");

    let before = host.invocations().len();
    refusal(block_on(install_app(
        &host,
        &emulator(),
        Path::new("/a.app"),
    )));
    refusal(block_on(install_app(
        &host,
        &simulator(),
        Path::new("/a.apk"),
    )));
    refusal(block_on(install_app(
        &host,
        &emulator(),
        Path::new("relative.apk"),
    )));
    assert_eq!(host.invocations().len(), before);
}

#[test]
fn only_an_installed_app_of_the_users_is_launched() {
    let host = mac();
    adb(
        &host,
        &["shell", "pm", "list", "packages", "-3", APP],
        "package:com.example.app.debug\npackage:com.example.app\n",
    );
    adb(
        &host,
        &[
            "shell",
            "monkey",
            "-p",
            APP,
            "-c",
            "android.intent.category.LAUNCHER",
            "1",
        ],
        "Events injected: 1\n",
    );
    block_on(launch_app(&host, &emulator(), APP)).unwrap();

    adb(
        &host,
        &[
            "shell",
            "pm",
            "list",
            "packages",
            "-3",
            "com.android.settings",
        ],
        "",
    );
    let message = refusal(block_on(launch_app(
        &host,
        &emulator(),
        "com.android.settings",
    )));
    assert!(message.contains("not an app installed"), "{message}");
    assert!(
        lines(&host)
            .iter()
            .all(|line| !line.contains("monkey -p com.android"))
    );
}

#[test]
fn a_simulator_launches_only_the_users_apps() {
    let host = mac();
    ok(
        &host,
        XCRUN,
        &["simctl", "appinfo", UDID, APP],
        "{\n    ApplicationType = User;\n    CFBundleExecutable = \"My App\";\n}\n",
    );
    ok(
        &host,
        XCRUN,
        &["simctl", "launch", UDID, APP],
        "com.example.app: 42\n",
    );
    block_on(launch_app(&host, &simulator(), APP)).unwrap();

    ok(
        &host,
        XCRUN,
        &["simctl", "appinfo", UDID, "com.apple.Preferences"],
        "{\n    ApplicationType = System;\n}\n",
    );
    refusal(block_on(launch_app(
        &host,
        &simulator(),
        "com.apple.Preferences",
    )));
    assert!(
        lines(&host)
            .iter()
            .all(|line| !line.contains("launch 11111111-1111-1111-1111-111111111111 com.apple"))
    );
}

fn script_users_app(host: &FakeHost) {
    adb(
        host,
        &["shell", "pm", "list", "packages", "-3", APP],
        "package:com.example.app\n",
    );
}

#[test]
fn the_systems_own_log_is_not_read() {
    let host = mac();
    let system = "com.android.settings";
    adb(
        &host,
        &["shell", "pm", "list", "packages", "-3", system],
        "",
    );
    adb(&host, &["shell", "pidof", system], "77\n");
    adb(
        &host,
        &["logcat", "-d", "--pid=77", "-t", "10"],
        "a secret\n",
    );
    let message = refusal(block_on(read_app_log(&host, &emulator(), system, 10, 1)));
    assert!(message.contains("not an app installed"), "{message}");
    assert!(
        lines(&host).iter().all(|line| !line.contains("logcat")),
        "{:?}",
        lines(&host)
    );
}

#[test]
fn a_hostile_application_id_runs_nothing() {
    let host = mac();
    for id in ["", "-p", "a;reboot", "a b", "$(id)", "a'", "../x", "a\nb"] {
        refusal(block_on(launch_app(&host, &emulator(), id)));
        refusal(block_on(read_app_log(&host, &emulator(), id, 10, 1)));
        refusal(block_on(launch_app(&host, &simulator(), id)));
    }
    assert!(host.invocations().is_empty(), "{:?}", lines(&host));
}

#[test]
fn a_running_apps_log_is_bounded_and_holds_only_its_process() {
    let host = mac();
    script_users_app(&host);
    adb(&host, &["shell", "pidof", APP], "4242\n");
    let long: String = (0..3000).map(|line| format!("line {line}\n")).collect();
    adb(&host, &["logcat", "-d", "--pid=4242", "-t", "1000"], &long);
    let log = block_on(read_app_log(&host, &emulator(), APP, 999_999, 1)).unwrap();
    assert_eq!(log.lines().count(), 1000);
    assert!(log.starts_with("line 2000\n"), "the newest lines are kept");

    adb(
        &host,
        &["logcat", "-d", "--pid=4242", "-t", "200"],
        &"x".repeat(2_000_000),
    );
    let log = block_on(read_app_log(&host, &emulator(), APP, 200, 1)).unwrap();
    assert!(log.len() <= 64 * 1024, "{}", log.len());
}

#[test]
fn a_crashed_apps_log_is_its_own_crash_only() {
    let host = mac();
    script_users_app(&host);
    host.script_output(ADB, ["-s", SERIAL, "shell", "pidof", APP], 1, "", "");
    adb(
        &host,
        &[
            "logcat",
            "-d",
            "-b",
            "crash",
            "-v",
            "threadtime",
            "-t",
            "1000",
        ],
        "12-27 10:00:00.000  900  900 E AndroidRuntime: Process: com.other, PID: 900\n\
         12-27 10:00:01.000  900  900 E AndroidRuntime: other secret\n\
         12-27 10:00:02.000  4242  4242 E AndroidRuntime: Process: com.example.app, PID: 4242\n\
         12-27 10:00:03.000  4242  4242 E AndroidRuntime: java.lang.NullPointerException\n",
    );
    let log = block_on(read_app_log(&host, &emulator(), APP, 200, 1)).unwrap();
    assert!(log.contains("not running"), "{log}");
    assert!(log.contains("NullPointerException"), "{log}");
    assert!(!log.contains("other secret"), "{log}");
}

#[test]
fn a_simulators_log_is_asked_for_by_the_apps_process_name() {
    let host = mac();
    ok(
        &host,
        XCRUN,
        &["simctl", "appinfo", UDID, APP],
        "{\n    ApplicationType = User;\n    CFBundleExecutable = \"My App\";\n}\n",
    );
    ok(
        &host,
        XCRUN,
        &[
            "simctl",
            "spawn",
            UDID,
            "log",
            "show",
            "--style",
            "compact",
            "--last",
            "60m",
            "--predicate",
            "process == \"My App\"",
        ],
        "hello from the app\n",
    );
    let log = block_on(read_app_log(&host, &simulator(), APP, 200, 1000)).unwrap();
    assert!(log.contains("hello from the app"), "{log}");
}

#[test]
fn every_command_has_a_time_limit() {
    let host = mac();
    script_emulator_list(&host);
    adb(&host, &["shell", "input", "tap", "1", "1"], "");
    block_on(find_virtual_device(&host, &host, SERIAL)).unwrap();
    block_on(tap(&host, &emulator(), 1, 1)).unwrap();
    for invocation in host.invocations() {
        assert!(!invocation.timeout.is_zero() && invocation.timeout <= Duration::from_secs(180));
        assert_eq!(invocation.program, PathBuf::from(ADB));
    }
}
