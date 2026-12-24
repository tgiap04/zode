use super::*;

fn line(name: &str) -> String {
    format!("{name}\n")
}

fn fold(agent: HookedAgent, asking: bool, text: &str) -> bool {
    let (events, _) = parse_events(agent, text.as_bytes());
    events
        .iter()
        .fold(asking, |_, event| *event == HookEvent::PermissionRequested)
}

fn append(events: &Path, bytes: &[u8]) {
    use std::io::Write as _;
    std::fs::OpenOptions::new()
        .append(true)
        .open(events)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}

#[test]
fn a_permission_request_asks_until_the_tool_runs_or_the_turn_ends() {
    let text = [line("UserPromptSubmit"), line("PermissionRequest")].concat();
    let (_, consumed) = parse_events(HookedAgent::Claude, text.as_bytes());
    assert_eq!(consumed, text.len());
    assert!(fold(HookedAgent::Claude, false, &text));

    for settles in [
        "PostToolUse",
        "PostToolUseFailure",
        "Stop",
        "UserPromptSubmit",
    ] {
        assert!(
            !fold(HookedAgent::Claude, true, &line(settles)),
            "{settles} settles the dialog"
        );
    }
}

#[test]
fn a_line_still_being_written_waits_for_the_next_read() {
    let whole = line("PermissionRequest");
    let text = format!("{whole}PostTool");
    let (events, consumed) = parse_events(HookedAgent::Claude, text.as_bytes());
    assert_eq!(events, [HookEvent::PermissionRequested]);
    assert_eq!(consumed, whole.len());
}

#[test]
fn events_it_does_not_follow_and_garbage_change_nothing() {
    let (events, consumed) = parse_events(HookedAgent::Claude, line("SessionStart").as_bytes());
    assert!(events.is_empty());
    assert_eq!(consumed, line("SessionStart").len());
    let (events, consumed) = parse_events(HookedAgent::Claude, b"not json at all\n");
    assert!(events.is_empty());
    assert_eq!(consumed, "not json at all\n".len());
}

#[test]
fn a_garbage_line_does_not_hide_the_events_after_it() {
    let text = format!("{{\"half\": \n{}", line("PermissionRequest"));
    let (events, consumed) = parse_events(HookedAgent::Claude, text.as_bytes());
    assert_eq!(events, [HookEvent::PermissionRequested]);
    assert_eq!(consumed, text.len());
}

#[test]
fn invalid_utf8_does_not_wedge_the_reader() {
    let mut bytes = b"\xff\xfe\n".to_vec();
    bytes.extend_from_slice(line("PermissionRequest").as_bytes());
    let (events, consumed) = parse_events(HookedAgent::Claude, &bytes);
    assert_eq!(events, [HookEvent::PermissionRequested]);
    assert_eq!(consumed, bytes.len());
}

#[test]
fn the_settings_append_only_the_event_name_to_the_tab_file() {
    let settings: serde_json::Value =
        serde_json::from_str(&settings_json(Path::new("/tmp/it's here/events"), None)).unwrap();
    let hooks = settings["hooks"].as_object().unwrap();
    assert_eq!(hooks.len(), CLAUDE_EVENTS.len());
    let command = hooks["PermissionRequest"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    assert!(!command.starts_with("cat"), "{command}");
    assert!(
        command.ends_with(r" >> '/tmp/it'\''s here/events' 2>/dev/null || true"),
        "{command}"
    );
}

/// The hook command run the way Claude runs it: the payload on stdin, the
/// file getting the event name and none of what the tool read or wrote.
#[test]
#[cfg(unix)]
fn the_hook_keeps_the_event_name_and_drops_the_payload() {
    let dir = tempfile::tempdir().unwrap();
    let events = dir.path().join("it's events");
    let settings: serde_json::Value = serde_json::from_str(&settings_json(&events, None)).unwrap();
    let command = settings["hooks"]["PostToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap()
        .to_string();
    let payload = r#"{"session_id":"s","hook_event_name": "PostToolUse","tool_name":"Bash","tool_response":{"stdout":"SECRET=1 \"hook_event_name\":\"Stop\""}}"#;
    for _ in 0..2 {
        smol::block_on(async {
            use smol::io::AsyncWriteExt as _;

            let mut child = smol::process::Command::new("sh")
                .arg("-c")
                .arg(&command)
                .stdin(smol::process::Stdio::piped())
                .spawn()
                .unwrap();
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(payload.as_bytes()).await.unwrap();
            drop(stdin);
            assert!(child.status().await.unwrap().success());
        });
    }
    assert_eq!(
        std::fs::read_to_string(&events).unwrap(),
        "PostToolUse\nPostToolUse\n"
    );
}

#[test]
fn the_hooks_say_nothing_until_claude_writes_and_then_track_the_dialog() {
    let (mut hooks, launch) = AgentHooks::create(HookedAgent::Claude).unwrap();
    assert_eq!(launch.args.len(), 1);
    assert!(launch.args[0].starts_with("--settings="));
    assert!(launch.env.is_empty());
    assert_eq!(
        hooks.asking(),
        None,
        "silent hooks leave the screen read in charge"
    );

    let events = hooks.events.clone();
    append(&events, line("UserPromptSubmit").as_bytes());
    assert_eq!(hooks.asking(), Some(false));
    append(&events, line("PermissionRequest").as_bytes());
    assert_eq!(hooks.asking(), Some(true));
    assert_eq!(hooks.asking(), Some(true), "nothing new keeps the answer");
    append(&events, b"\xff\n");
    append(&events, line("PostToolUse").as_bytes());
    assert_eq!(hooks.asking(), Some(false));
    append(&events, line("Stop").as_bytes());
    hooks.asking();
    assert!(
        hooks.take_turn_events().is_empty(),
        "Claude's turns come from its transcript"
    );
}

#[test]
fn each_agent_maps_its_own_event_names() {
    use HookEvent::*;
    let cases: [(HookedAgent, &str, Option<HookEvent>); 18] = [
        (HookedAgent::Codex, "UserPromptSubmit", Some(TurnStarted)),
        (HookedAgent::Codex, "PreToolUse", Some(TurnStarted)),
        (
            HookedAgent::Codex,
            "PermissionRequest",
            Some(PermissionRequested),
        ),
        (HookedAgent::Codex, "PostToolUse", Some(PermissionSettled)),
        (HookedAgent::Codex, "Stop", Some(TurnEnded)),
        (HookedAgent::Codex, "Interrupt", Some(TurnInterrupted)),
        (HookedAgent::Copilot, "PreToolUse", Some(TurnStarted)),
        (
            HookedAgent::Copilot,
            "PermissionRequest",
            Some(PermissionRequested),
        ),
        (
            HookedAgent::Copilot,
            "PostToolUseFailure",
            Some(PermissionSettled),
        ),
        (HookedAgent::Copilot, "Stop", Some(TurnEnded)),
        (
            HookedAgent::OpenCode,
            "session.execution.started",
            Some(TurnStarted),
        ),
        (
            HookedAgent::OpenCode,
            "permission.asked",
            Some(PermissionRequested),
        ),
        (
            HookedAgent::OpenCode,
            "form.created",
            Some(PermissionRequested),
        ),
        (
            HookedAgent::OpenCode,
            "permission.replied",
            Some(PermissionSettled),
        ),
        (
            HookedAgent::OpenCode,
            "session.execution.failed",
            Some(TurnEnded),
        ),
        (
            HookedAgent::OpenCode,
            "session.execution.interrupted",
            Some(TurnInterrupted),
        ),
        (HookedAgent::OpenCode, "Stop", None),
        (HookedAgent::Claude, "Interrupt", None),
    ];
    for (agent, name, expected) in cases {
        assert_eq!(agent.event(name), expected, "{agent:?} {name}");
    }
}

#[test]
fn hooks_that_drive_turns_start_ask_and_end_them_once() {
    let (mut hooks, launch) = AgentHooks::create(HookedAgent::Codex).unwrap();
    assert_eq!(
        launch.env,
        [(
            "ZODE_AGENT_HOOK_EVENTS".to_string(),
            hooks.events_path().to_string_lossy().into_owned()
        )]
    );
    let events = hooks.events.clone();

    append(
        &events,
        [
            line("UserPromptSubmit"),
            line("PreToolUse"),
            line("PermissionRequest"),
        ]
        .concat()
        .as_bytes(),
    );
    assert_eq!(hooks.asking(), Some(true));
    assert_eq!(hooks.take_turn_events(), [TurnEvent::Started]);

    append(
        &events,
        [line("PostToolUse"), line("Stop")].concat().as_bytes(),
    );
    assert_eq!(hooks.asking(), Some(false));
    assert!(hooks.just_settled());
    assert_eq!(hooks.take_turn_events(), [TurnEvent::Ended]);

    append(&events, line("Stop").as_bytes());
    hooks.asking();
    assert!(hooks.take_turn_events().is_empty(), "a turn ends once");

    append(
        &events,
        [line("UserPromptSubmit"), line("Interrupt")]
            .concat()
            .as_bytes(),
    );
    hooks.asking();
    assert_eq!(
        hooks.take_turn_events(),
        [TurnEvent::Started, TurnEvent::Ended, TurnEvent::Interrupted]
    );
}

#[test]
fn a_huge_file_is_read_in_bounded_steps() {
    let (mut hooks, _) = AgentHooks::create(HookedAgent::Codex).unwrap();
    let events = hooks.events.clone();
    append(&events, &vec![b'x'; MAX_READ_BYTES as usize * 2]);
    append(&events, line("PermissionRequest").as_bytes());
    hooks.asking();
    assert_eq!(
        hooks.read_to, MAX_READ_BYTES,
        "one read takes one bounded step"
    );
    hooks.asking();
    assert_eq!(
        hooks.asking(),
        Some(true),
        "the event after the junk is reached"
    );
}

#[test]
fn launches_pick_hooks_only_where_the_cli_takes_them() {
    use project::agent_server_store::CLAUDE_CODE_AGENT_ID;
    assert_eq!(
        HookedAgent::for_launch(CLAUDE_CODE_AGENT_ID, false),
        Some(HookedAgent::Claude)
    );
    assert_eq!(
        HookedAgent::for_launch(project::OPENCODE_AGENT_ID, false),
        None
    );
    assert_eq!(
        HookedAgent::for_launch(project::OPENCODE_AGENT_ID, true),
        Some(HookedAgent::OpenCode)
    );
    assert_eq!(
        HookedAgent::for_launch(project::CODEX_AGENT_ID, false).is_some(),
        !cfg!(windows)
    );
    assert_eq!(HookedAgent::for_launch(project::PI_AGENT_ID, true), None);
}
