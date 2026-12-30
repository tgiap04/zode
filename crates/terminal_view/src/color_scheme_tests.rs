use std::{
    io::Read as _,
    path::{MAIN_SEPARATOR, PathBuf},
    sync::Arc,
};

use fs::{FakeFs, Fs as _};
use gpui::{App, BorrowAppContext as _, Entity, Hsla, TestAppContext, VisualTestContext};
use project::Project;
use serde_json::json;
use settings::{Settings as _, SettingsStore, TerminalColorScheme};
use terminal::{
    alacritty_terminal::vte::ansi::{Color, NamedColor},
    terminal_settings::TerminalSettings,
    terminal_theme,
};
use theme::{GlobalTheme, ThemeRegistry};
use util::path;
use workspace::{AppState, MultiWorkspace, Workspace, notifications::NotificationId};

use crate::{
    color_scheme_discovery::{
        MAX_WARP_ENTRIES, SchemeLocations, SchemeSource, discover, load_scheme, read_text,
    },
    color_scheme_picker::{
        ColorSchemeImported, ColorSchemePicker, ColorSchemeProblem, ImportColorScheme,
        SelectColorScheme, ensure_schemes_can_be_added, import_color_scheme, import_scheme,
    },
    terminal_element::convert_color,
};

const NIGHT: &str = "background = #101010\nforeground = #eeeeee\npalette = 1=#ff0000\n";

fn home() -> PathBuf {
    PathBuf::from(path!("/home/tester"))
}

fn locations() -> SchemeLocations {
    SchemeLocations {
        home: home(),
        ghostty_configs: vec![home().join("ghostty/config")],
        ghostty_fallback_configs: Vec::new(),
        ghostty_themes: vec![home().join("ghostty/themes"), home().join("bundled")],
        warp_themes: vec![home().join("warp")],
        kitty_configs: Vec::new(),
    }
}

fn some(color: &str) -> Option<String> {
    Some(color.to_string())
}

fn red() -> Hsla {
    gpui::rgb(0xff0000).into()
}

fn draw_with_theme(name: &str, cx: &mut App) {
    let theme = ThemeRegistry::global(cx)
        .get(name)
        .expect("a built-in theme");
    GlobalTheme::update_theme(cx, theme);
}

async fn setup(
    cx: &mut TestAppContext,
) -> (Arc<FakeFs>, Entity<Workspace>, &mut VisualTestContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        crate::init(cx);
        app_state
    });
    let fs = app_state.fs.as_fake();
    fs.create_dir(paths::config_dir())
        .await
        .expect("config folder");
    fs.insert_file(paths::settings_file(), b"{}".to_vec()).await;
    fs.create_dir(&home()).await.expect("home folder");

    let project = Project::test(fs.clone(), [], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    cx.run_until_parked();
    // The test window is light; most of these tests are about the dark slot.
    cx.update(|_, cx| draw_with_theme(theme::DEFAULT_DARK_THEME, cx));
    (fs, workspace, cx)
}

async fn import(workspace: &Entity<Workspace>, source: SchemeSource, cx: &mut VisualTestContext) {
    let task = workspace.update(cx, |workspace, cx| {
        import_scheme(workspace, source, locations(), cx)
    });
    task.await;
    cx.run_until_parked();
}

fn scheme(name: &str, cx: &mut VisualTestContext) -> Option<TerminalColorScheme> {
    cx.update(|_, cx| {
        TerminalSettings::get_global(cx)
            .color_schemes
            .get(name)
            .cloned()
    })
}

/// The names selected for the dark and the light appearance.
fn selection(cx: &mut VisualTestContext) -> (Option<String>, Option<String>) {
    cx.update(|_, cx| {
        let selection = &TerminalSettings::get_global(cx).color_scheme;
        (selection.dark.clone(), selection.light.clone())
    })
}

fn drawn_red(cx: &mut VisualTestContext) -> Hsla {
    cx.update(|_, cx| convert_color(&Color::Named(NamedColor::Red), &terminal_theme(cx)))
}

fn add_schemes(names: &[&str], cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        cx.update_global(|store: &mut SettingsStore, cx| {
            store.update_user_settings(cx, |content| {
                let schemes = content
                    .terminal
                    .get_or_insert_default()
                    .color_schemes
                    .get_or_insert_default();
                for name in names {
                    schemes.insert(name.to_string(), TerminalColorScheme::default());
                }
            });
        });
    });
}

fn picker_labels(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<String> {
    cx.run_until_parked();
    workspace.update(cx, |workspace, cx| {
        workspace
            .active_modal::<ColorSchemePicker>(cx)
            .map(|modal| modal.read(cx).labels(cx))
            .unwrap_or_default()
    })
}

#[gpui::test]
async fn discovery_lists_the_config_then_every_theme(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        home(),
        json!({
            "ghostty": {
                "config": "theme = light:Paper,dark:Night\nfont-size = 14\n",
                "themes": { "Night": NIGHT, ".DS_Store": "" },
            },
            "bundled": { "Night": "", "Paper": "background = #ffffff" },
            "warp": {
                "one.yaml": "",
                "notes.txt": "",
                "a": {
                    "two.yml": "",
                    "b": { "three.yaml": "", "c": { "too-deep.yaml": "" } },
                },
            },
        }),
    )
    .await;

    let discovery = discover(fs.as_ref(), &locations()).await;

    let labels: Vec<&str> = discovery
        .entries
        .iter()
        .map(|entry| entry.label.as_str())
        .collect();
    let separator = MAIN_SEPARATOR;
    assert_eq!(
        labels,
        [
            "Ghostty: current config (light: Paper)",
            "Ghostty: current config (dark: Night)",
            "Ghostty: Night",
            "Ghostty: Paper",
            &format!("Warp: a{separator}b{separator}three"),
            &format!("Warp: a{separator}two"),
            "Warp: one",
        ]
    );
    assert_eq!(discovery.problems, Vec::<String>::new());
    // The user's own theme shadows the bundled one of the same name.
    assert!(discovery.entries.iter().any(|entry| {
        entry.source == SchemeSource::GhosttyFile(home().join("ghostty/themes").join("Night"))
    }));
}

#[gpui::test]
async fn a_config_that_sets_no_colour_is_not_offered(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        home(),
        json!({ "ghostty": { "config": "font-size = 14\n" } }),
    )
    .await;
    assert!(discover(fs.as_ref(), &locations()).await.entries.is_empty());

    let oversized = "#".repeat(1024 * 1024 + 1);
    fs.insert_tree(home(), json!({ "ghostty": { "config": oversized } }))
        .await;
    let discovery = discover(fs.as_ref(), &locations()).await;
    assert!(discovery.entries.is_empty());
    assert!(
        matches!(discovery.problems.as_slice(), [problem] if problem.contains("larger than 1 MB")),
        "{:?}",
        discovery.problems
    );
}

#[test]
fn locations_follow_the_configured_folders() {
    let locations = SchemeLocations::new(home(), None, None, None);
    assert_eq!(
        locations.ghostty_configs.first(),
        Some(&home().join(".config").join("ghostty").join("config"))
    );

    let config_home = home().join("xdg");
    let locations = SchemeLocations::new(home(), Some(config_home.clone()), None, None);
    assert_eq!(
        locations.ghostty_themes.first(),
        Some(&config_home.join("ghostty").join("themes"))
    );
}

#[test]
fn a_chosen_file_is_warp_only_when_it_is_yaml() {
    for name in ["a.yaml", "a.YML"] {
        assert!(matches!(
            SchemeSource::for_file(name.into()),
            SchemeSource::WarpFile(_)
        ));
    }
    for name in ["Nord", "config", "a.conf"] {
        assert!(matches!(
            SchemeSource::for_file(name.into()),
            SchemeSource::GhosttyFile(_)
        ));
    }
}

#[gpui::test]
async fn the_config_is_laid_over_its_theme(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(home(), json!({ "bundled": { "Night": NIGHT } }))
        .await;
    let source = |theme: &str| SchemeSource::GhosttyConfig {
        name: "Ghostty config",
        colors: TerminalColorScheme {
            foreground: some("#123456"),
            ..Default::default()
        },
        theme: some(theme),
    };

    let loaded = load_scheme(
        fs.as_ref(),
        &locations(),
        source("Night"),
        false,
        &mut Vec::new(),
    )
    .await
    .expect("a theme in the bundled folder");
    assert_eq!(loaded.name, "Ghostty config");
    assert_eq!(loaded.colors.background, some("#101010"));
    assert_eq!(loaded.colors.foreground, some("#123456"));

    for (theme, reason) in [
        ("Missing", "was not found"),
        ("../bundled/Night", "not a theme name"),
    ] {
        let error = load_scheme(
            fs.as_ref(),
            &locations(),
            source(theme),
            false,
            &mut Vec::new(),
        )
        .await
        .expect_err("no such theme");
        assert!(format!("{error:#}").contains(reason), "{error:#}");
    }
}

#[gpui::test]
async fn a_file_that_was_picked_names_a_theme_by_name_only(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    let elsewhere = home().join("elsewhere").join("Night");
    fs.insert_tree(
        home(),
        json!({
            "bundled": { "Night": NIGHT },
            "elsewhere": { "Night": NIGHT },
            "picked": {
                "by-name": "theme = Night\nforeground = #123456\n",
                "in-home": "theme = ~/elsewhere/Night\nforeground = #123456\n",
                "absolute": format!("theme = {}\nforeground = #123456\n", elsewhere.display()),
                "other-machine":
                    "theme = \\\\attacker.example\\share\\Night\nforeground = #123456\n",
            },
        }),
    )
    .await;
    async fn picked(fs: &FakeFs, name: &str) -> anyhow::Result<TerminalColorScheme> {
        let source = SchemeSource::GhosttyFile(home().join("picked").join(name));
        let loaded = load_scheme(fs, &locations(), source, false, &mut Vec::new()).await?;
        Ok(loaded.colors)
    }

    let colors = picked(&fs, "by-name").await.expect("a theme in a folder");
    assert_eq!(colors.background, some("#101010"));
    assert_eq!(colors.foreground, some("#123456"));

    // The file can come from anywhere, so it does not say which file is read.
    for name in ["in-home", "absolute", "other-machine"] {
        let error = picked(&fs, name).await.expect_err(name);
        assert!(
            format!("{error:#}").contains("a theme in a theme folder"),
            "{name}: {error:#}"
        );
    }
}

#[gpui::test]
async fn the_users_own_config_names_a_file_on_this_machine_only(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    let elsewhere = home().join("elsewhere").join("Night");
    fs.insert_tree(home(), json!({ "elsewhere": { "Night": NIGHT } }))
        .await;
    async fn own(fs: &FakeFs, theme: &str) -> anyhow::Result<TerminalColorScheme> {
        let source = SchemeSource::GhosttyConfig {
            name: "Ghostty config",
            colors: TerminalColorScheme::default(),
            theme: some(theme),
        };
        let loaded = load_scheme(fs, &locations(), source, false, &mut Vec::new()).await?;
        Ok(loaded.colors)
    }

    for theme in ["~/elsewhere/Night", &elsewhere.display().to_string()] {
        let colors = own(&fs, theme).await.expect(theme);
        assert_eq!(colors.background, some("#101010"), "{theme}");
    }

    // Windows asks the machine such a path names to sign the user in.
    for theme in [
        r"\\attacker.example\share\Night",
        r"~/\\attacker.example\share\Night",
        r"\\?\UNC\attacker.example\share\Night",
        r"\\.\pipe\Night",
    ] {
        let error = own(&fs, theme).await.expect_err(theme);
        if cfg!(windows) {
            assert!(
                format!("{error:#}").contains("not a file on this machine"),
                "{theme}: {error:#}"
            );
        }
    }
}

#[cfg(windows)]
#[gpui::test]
async fn a_theme_name_is_not_a_path_on_another_drive(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(home(), json!({ "bundled": { "Night": NIGHT } }))
        .await;
    let source = SchemeSource::GhosttyConfig {
        name: "Ghostty config",
        colors: TerminalColorScheme::default(),
        theme: some("C:Night"),
    };
    let error = load_scheme(fs.as_ref(), &locations(), source, false, &mut Vec::new())
        .await
        .expect_err("a path, not a name");
    assert!(
        format!("{error:#}").contains("not a theme name"),
        "{error:#}"
    );
}

#[gpui::test]
async fn a_file_that_cannot_be_used_is_named_with_the_reason(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        home(),
        json!({
            "empty": "font-size = 14\n",
            "huge": "#".repeat(1024 * 1024 + 1),
            "half.yaml": "background: '#000000'\n",
            "folder": {},
        }),
    )
    .await;
    for (file, reason) in [
        ("empty", "no colour found"),
        ("huge", "larger than 1 MB"),
        ("half.yaml", "no foreground colour"),
        ("folder", "not a file"),
        ("gone", "no such file"),
    ] {
        let source = SchemeSource::for_file(home().join(file));
        let error = load_scheme(fs.as_ref(), &locations(), source, false, &mut Vec::new())
            .await
            .expect_err("an unusable file");
        let message = format!("{error:#}");
        assert!(message.contains(file), "{message}");
        assert!(message.contains(reason), "{message}");
    }
}

#[gpui::test]
async fn an_imported_theme_is_saved_selected_and_drawn_with(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = setup(cx).await;
    fs.insert_tree(home(), json!({ "Night": NIGHT })).await;
    let source = SchemeSource::GhosttyFile(home().join("Night"));

    import(&workspace, source.clone(), cx).await;

    let written = fs
        .load(paths::settings_file())
        .await
        .expect("settings file");
    assert!(written.contains("\"Night\""), "{written}");
    assert_eq!(
        scheme("Night", cx).and_then(|scheme| scheme.red),
        some("#ff0000")
    );
    assert_eq!(selection(cx), (some("Night"), None));
    assert_eq!(drawn_red(cx), red());

    // The same name again, now a light theme without a palette: the entry is
    // replaced whole and goes to the light slot.
    fs.insert_file(home().join("Night"), b"background = #ffffff\n".to_vec())
        .await;
    import(&workspace, source, cx).await;

    assert_eq!(
        scheme("Night", cx),
        Some(TerminalColorScheme {
            background: some("#ffffff"),
            ..Default::default()
        })
    );
    assert_eq!(selection(cx), (some("Night"), some("Night")));
}

#[gpui::test]
async fn a_scheme_without_a_background_goes_to_the_current_appearance(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = setup(cx).await;
    fs.insert_tree(
        home(),
        json!({ "Red": "palette = 1=#ff0000\n", "Blue": "palette = 4=#0000ff\n" }),
    )
    .await;

    let source = SchemeSource::GhosttyFile(home().join("Red"));
    import(&workspace, source, cx).await;
    assert_eq!(selection(cx), (some("Red"), None));

    cx.update(|_, cx| draw_with_theme(theme::DEFAULT_LIGHT_THEME, cx));
    let source = SchemeSource::GhosttyFile(home().join("Blue"));
    import(&workspace, source, cx).await;
    assert_eq!(selection(cx), (some("Red"), some("Blue")));
}

#[gpui::test]
async fn an_unusable_file_writes_nothing_and_says_so(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = setup(cx).await;
    fs.insert_tree(home(), json!({ "empty": "" })).await;

    for file in ["empty", "gone"] {
        workspace.update(cx, |workspace, cx| {
            workspace.clear_all_notifications(cx);
        });
        import(&workspace, SchemeSource::GhosttyFile(home().join(file)), cx).await;

        assert_eq!(
            fs.load(paths::settings_file())
                .await
                .expect("settings file"),
            "{}"
        );
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.notification_ids().len(), 1);
        });
    }
}

#[gpui::test]
async fn selecting_a_scheme_and_going_back_to_the_theme(cx: &mut TestAppContext) {
    let (_fs, workspace, cx) = setup(cx).await;
    add_schemes(&["Beta", "Alpha"], cx);

    cx.dispatch_action(SelectColorScheme);
    assert_eq!(
        picker_labels(&workspace, cx),
        ["Theme colours (no scheme)", "Alpha", "Beta"]
    );
    cx.dispatch_action(menu::SelectNext);
    cx.dispatch_action(menu::SelectNext);
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert_eq!(selection(cx), (some("Beta"), None));

    // The selected scheme is highlighted when the picker opens again.
    cx.dispatch_action(SelectColorScheme);
    cx.run_until_parked();
    cx.dispatch_action(menu::SelectPrevious);
    cx.dispatch_action(menu::SelectPrevious);
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert_eq!(selection(cx), (None, None));
    assert!(picker_labels(&workspace, cx).is_empty(), "picker closes");
}

#[gpui::test]
async fn selecting_a_scheme_leaves_a_terminal_section_that_cannot_be_read(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = setup(cx).await;
    let unreadable = r#"{ "terminal": { "copy_on_select": true, "shell": "zsh" } }"#;
    fs.insert_file(paths::settings_file(), unreadable.as_bytes().to_vec())
        .await;
    cx.run_until_parked();
    add_schemes(&["Alpha"], cx);

    cx.dispatch_action(SelectColorScheme);
    assert_eq!(
        picker_labels(&workspace, cx),
        ["Theme colours (no scheme)", "Alpha"]
    );
    cx.dispatch_action(menu::SelectNext);
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();

    let written = fs.load(paths::settings_file()).await.expect("settings");
    assert_eq!(written, unreadable, "the rest of the section is lost");
    workspace.read_with(cx, |workspace, _| {
        assert_eq!(
            workspace.notification_ids(),
            [NotificationId::unique::<ColorSchemeProblem>()]
        );
    });
}

#[gpui::test]
async fn the_import_action_is_available_in_a_workspace(cx: &mut TestAppContext) {
    let (_fs, workspace, cx) = setup(cx).await;

    cx.dispatch_action(ImportColorScheme);

    assert_eq!(picker_labels(&workspace, cx), ["Choose a file…"]);
}

/// A Warp theme that calls itself `name`.
fn warp_theme(name: &str) -> String {
    format!(
        concat!(
            "name: {}\n",
            "background: '#000000'\n",
            "foreground: '#ffffff'\n",
            "terminal_colors:\n",
            "  normal:\n",
            "    red: '#ff0000'\n",
        ),
        name
    )
}

const SETTINGS_BY_HAND: &str = concat!(
    "// Written by hand.\n",
    "{\n",
    "  \"buffer_font_size\": 17, // larger\n",
    "  \"terminal\": {\n",
    "    // Not the default.\n",
    "    \"font_size\": 14\n",
    "  }\n",
    "}\n",
);

fn keys(value: &serde_json::Value) -> Vec<&str> {
    let mut keys: Vec<&str> = value
        .as_object()
        .into_iter()
        .flat_map(|object| object.keys().map(String::as_str))
        .collect();
    keys.sort();
    keys
}

#[gpui::test]
async fn a_theme_name_cannot_write_other_settings(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = setup(cx).await;
    fs.insert_file(paths::settings_file(), SETTINGS_BY_HAND.as_bytes().to_vec())
        .await;

    let mut stored: Vec<&str> = Vec::new();
    // Each as the theme file has it, and as it is kept.
    for (written_name, name) in [
        ("Night", "Night"),
        (
            r#"a":{}},"shell":{"program":"/tmp/x"},"z":{"b"#,
            r#"a":{}},"shell":{"program":"/tmp/x"},"z":{"b"#,
        ),
        (r#"Monokai "Pro""#, r#"Monokai "Pro""#),
        (r"back\slash", r"back\slash"),
        // Settings are written by path, where `#` and a number is a place in
        // an array: every scheme saved so far would be replaced by one.
        (r##""#1""##, "1"),
        (r##""#0""##, "0"),
        (r##"" #+3""##, "+3"),
    ] {
        fs.insert_tree(home(), json!({ "theme.yaml": warp_theme(written_name) }))
            .await;
        let source = SchemeSource::WarpFile(home().join("theme.yaml"));
        import(&workspace, source, cx).await;
        stored.push(name);
        stored.sort();

        let written = fs
            .load(paths::settings_file())
            .await
            .expect("settings file");
        let parsed: serde_json::Value = settings::parse_json_with_comments(&written)
            .unwrap_or_else(|error| panic!("{error:#}\n{written}"));
        assert_eq!(keys(&parsed), ["buffer_font_size", "terminal"], "{written}");
        let terminal = &parsed["terminal"];
        assert_eq!(
            keys(terminal),
            ["color_scheme", "color_schemes", "font_size"],
            "{written}"
        );
        assert_eq!(keys(&terminal["color_schemes"]), stored, "{written}");
        assert_eq!(terminal["color_scheme"]["dark"], name, "{written}");
        assert_eq!(parsed["buffer_font_size"], 17);
        assert_eq!(terminal["font_size"], 14);
        for comment in ["// Written by hand.", "// larger", "// Not the default."] {
            assert!(written.contains(comment), "{written}");
        }
        cx.update(|_, cx| {
            assert_eq!(TerminalSettings::get_global(cx).shell, task::Shell::System);
        });
    }
}

#[gpui::test]
async fn a_settings_file_that_cannot_be_written_is_reported(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = setup(cx).await;
    let broken = "{ \"terminal\": ";
    fs.insert_file(paths::settings_file(), broken.as_bytes().to_vec())
        .await;
    fs.insert_tree(home(), json!({ "Night": NIGHT })).await;

    let source = SchemeSource::GhosttyFile(home().join("Night"));
    let task = workspace.update(cx, |workspace, cx| {
        import_scheme(workspace, source, locations(), cx)
    });
    assert_eq!(task.await, None);
    cx.run_until_parked();

    assert_eq!(
        fs.load(paths::settings_file())
            .await
            .expect("settings file"),
        broken
    );
    workspace.read_with(cx, |workspace, _| {
        assert_eq!(
            workspace.notification_ids(),
            [NotificationId::unique::<ColorSchemeProblem>()]
        );
    });
}

#[gpui::test]
async fn saved_schemes_survive_an_import_though_one_of_them_cannot_be_read(
    cx: &mut TestAppContext,
) {
    let (fs, workspace, cx) = setup(cx).await;
    fs.insert_tree(home(), json!({ "Night": NIGHT })).await;
    let import_night = |cx: &mut VisualTestContext| {
        workspace.update(cx, |workspace, cx| {
            let source = SchemeSource::GhosttyFile(home().join("Night"));
            import_scheme(workspace, source, locations(), cx)
        })
    };

    for (unreadable, named) in [
        (
            r##"{
  "terminal": {
    "color_schemes": {
      // Drawn by hand.
      "Mine": { "background": "#101010" },
      "Old": null
    }
  }
}
"##,
            "`Old`",
        ),
        (
            r#"{ "terminal": { "color_schemes": ["Mine"] } }"#,
            "color_schemes",
        ),
        (r#"{ "terminal": ["Mine"] }"#, "terminal"),
        // Nothing saved yet, and the rest of the section to lose.
        (
            r#"{ "terminal": { "copy_on_select": true, "shell": "zsh" } }"#,
            "`terminal`",
        ),
        (
            r##"{ "terminal": { "color_schemes": { "Mine": {} }, "color_schemes": null } }"##,
            "`terminal`",
        ),
    ] {
        fs.insert_file(paths::settings_file(), unreadable.as_bytes().to_vec())
            .await;
        assert_eq!(import_night(cx).await, None);
        cx.run_until_parked();
        let written = fs.load(paths::settings_file()).await.expect("settings");
        assert_eq!(written, unreadable);
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(
                workspace.notification_ids(),
                [NotificationId::unique::<ColorSchemeProblem>()]
            );
        });
        let error = ensure_schemes_can_be_added(unreadable).expect_err("not readable");
        assert!(format!("{error:#}").contains(named), "{error:#}");
    }

    // Once the entry is put right, the import only adds its own.
    let readable = r##"{
  "terminal": {
    "color_schemes": {
      // Drawn by hand.
      "Mine": { "background": "#101010" }
    }
  }
}
"##;
    fs.insert_file(paths::settings_file(), readable.as_bytes().to_vec())
        .await;
    assert!(import_night(cx).await.is_some());
    let written = fs.load(paths::settings_file()).await.expect("settings");
    for kept in [
        "// Drawn by hand.",
        r##""Mine": { "background": "#101010" }"##,
        r#""Night""#,
    ] {
        assert!(written.contains(kept), "{written}");
    }
}

#[gpui::test]
async fn an_import_says_what_it_did(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = setup(cx).await;
    fs.insert_tree(home(), json!({ "Night": NIGHT })).await;
    let source = SchemeSource::GhosttyFile(home().join("Night"));
    let notice = |source: SchemeSource, cx: &mut VisualTestContext| {
        workspace.update(cx, |workspace, cx| {
            import_scheme(workspace, source, locations(), cx)
        })
    };

    assert_eq!(
        notice(source.clone(), cx).await.as_deref(),
        Some("Imported \"Night\" for the dark appearance")
    );
    cx.run_until_parked();
    workspace.read_with(cx, |workspace, _| {
        assert_eq!(
            workspace.notification_ids(),
            [NotificationId::unique::<ColorSchemeImported>()]
        );
    });

    // A light theme while the app is dark changes nothing on screen.
    fs.insert_file(home().join("Night"), b"background = #ffffff\n".to_vec())
        .await;
    assert_eq!(
        notice(source, cx).await.as_deref(),
        Some("Imported \"Night\" for the light appearance (replaced the scheme of that name)")
    );
}

#[gpui::test]
async fn a_byte_order_mark_does_not_hide_a_ghostty_colour(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(home(), json!({ "Night": format!("\u{feff}{NIGHT}") }))
        .await;
    let source = SchemeSource::GhosttyFile(home().join("Night"));

    let loaded = load_scheme(fs.as_ref(), &locations(), source, false, &mut Vec::new())
        .await
        .expect("a theme saved with a byte order mark");

    assert_eq!(loaded.colors.background, some("#101010"));
}

#[gpui::test]
async fn a_byte_order_mark_does_not_hide_a_warp_key(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    let theme = format!("\u{feff}{}", warp_theme("Sunset"));
    fs.insert_tree(home(), json!({ "night.yaml": theme })).await;
    let source = SchemeSource::WarpFile(home().join("night.yaml"));

    let loaded = load_scheme(fs.as_ref(), &locations(), source, false, &mut Vec::new())
        .await
        .expect("a theme saved with a byte order mark");

    assert_eq!(loaded.name, "Sunset");
}

#[gpui::test]
async fn warp_themes_past_the_limit_are_reported(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    let themes: serde_json::Map<String, serde_json::Value> = (0..200)
        .map(|index| (format!("{index:03}.yaml"), json!("")))
        .collect();
    fs.insert_tree(home(), json!({ "warp": themes })).await;
    let discovery = discover(fs.as_ref(), &locations()).await;
    assert_eq!(discovery.entries.len(), 200);
    assert_eq!(discovery.problems, Vec::<String>::new());

    fs.insert_file(home().join("warp/one-too-many.yaml"), Vec::new())
        .await;
    let discovery = discover(fs.as_ref(), &locations()).await;
    assert_eq!(discovery.entries.len(), 200);
    assert!(
        matches!(discovery.problems.as_slice(), [problem] if problem.contains("first 200")),
        "{:?}",
        discovery.problems
    );
}

#[gpui::test]
async fn looking_for_warp_themes_stops_after_so_many_files_and_folders(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    // Sorted after everything else in its folder, so looked at last.
    let mut files: serde_json::Map<String, serde_json::Value> = (0..MAX_WARP_ENTRIES - 1)
        .map(|index| (format!("{index:04}.png"), json!("")))
        .collect();
    files.insert("theme.yaml".to_string(), json!(""));
    fs.insert_tree(home(), json!({ "warp": files })).await;
    let discovery = discover(fs.as_ref(), &locations()).await;
    assert_eq!(discovery.entries.len(), 1);
    assert_eq!(discovery.problems, Vec::<String>::new());

    fs.insert_file(home().join("warp/one-too-many.png"), Vec::new())
        .await;
    let discovery = discover(fs.as_ref(), &locations()).await;
    assert!(
        matches!(discovery.problems.as_slice(), [problem] if problem.contains("first 5000")),
        "{:?}",
        discovery.problems
    );
}

#[gpui::test]
async fn a_link_out_of_the_warp_theme_folder_is_not_walked(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        home(),
        json!({
            "warp": { "own": { "night.yaml": "" }, "inner": {} },
            "elsewhere": { "far.yaml": "", "one.yaml": "" },
        }),
    )
    .await;
    let warp = home().join("warp");
    fs.insert_symlink(warp.join("out"), home().join("elsewhere"))
        .await;
    fs.insert_symlink(warp.join("up"), PathBuf::from("../elsewhere"))
        .await;
    // Inside by its name, and out of the folder by way of another link.
    fs.insert_symlink(warp.join("inner/link"), PathBuf::from("../out/."))
        .await;
    fs.insert_symlink(warp.join("within"), PathBuf::from("own"))
        .await;
    // A theme kept elsewhere and linked to by itself is still a theme.
    fs.insert_symlink(warp.join("linked.yaml"), home().join("elsewhere/one.yaml"))
        .await;

    let discovery = discover(fs.as_ref(), &locations()).await;
    let labels: Vec<String> = discovery
        .entries
        .iter()
        .map(|entry| entry.label.replace(MAIN_SEPARATOR, "/"))
        .collect();
    assert_eq!(
        labels,
        ["Warp: linked", "Warp: own/night", "Warp: within/night"]
    );
    assert!(
        matches!(discovery.problems.as_slice(), [problem] if problem.contains("links out")),
        "{:?}",
        discovery.problems
    );
}

#[test]
fn no_more_is_read_than_a_theme_file_may_have_whatever_size_it_reports() {
    let mut endless = std::io::repeat(b'#').take(8 * 1024 * 1024);
    let error = read_text(&mut endless).expect_err("too large");
    assert!(error.to_string().contains("larger than 1 MB"), "{error:#}");
    assert_eq!(endless.limit(), 7 * 1024 * 1024 - 1);

    let largest = read_text(&mut std::io::repeat(b'#').take(1024 * 1024));
    assert_eq!(largest.expect("read").len(), 1024 * 1024);
    assert!(read_text(&mut &b"\xff"[..]).is_err());
}

#[gpui::test]
async fn ghostty_themes_past_the_limit_are_reported(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    let themes: serde_json::Map<String, serde_json::Value> = (0..2000)
        .map(|index| (format!("theme {index:04}"), json!("")))
        .collect();
    // Neither of the bundled files is a theme more: one is hidden, and the
    // user's own shadows the other.
    fs.insert_tree(
        home(),
        json!({
            "ghostty": { "themes": themes },
            "bundled": { ".hidden": "", "theme 0000": "" },
        }),
    )
    .await;
    let discovery = discover(fs.as_ref(), &locations()).await;
    assert_eq!(discovery.entries.len(), 2000);
    assert_eq!(discovery.problems, Vec::<String>::new());

    fs.insert_file(home().join("bundled/one too many"), Vec::new())
        .await;
    fs.insert_file(home().join("bundled/two too many"), Vec::new())
        .await;
    let discovery = discover(fs.as_ref(), &locations()).await;
    assert_eq!(discovery.entries.len(), 2000);
    assert!(
        matches!(discovery.problems.as_slice(), [problem] if problem.contains("first 2000")),
        "{:?}",
        discovery.problems
    );
}

#[gpui::test]
async fn importing_again_before_the_list_is_up_keeps_it_open(cx: &mut TestAppContext) {
    let (_fs, workspace, cx) = setup(cx).await;

    workspace.update_in(cx, |workspace, window, cx| {
        import_color_scheme(workspace, locations(), window, cx);
        import_color_scheme(workspace, locations(), window, cx);
    });

    assert_eq!(picker_labels(&workspace, cx), ["Choose a file…"]);
}

#[gpui::test]
async fn a_theme_found_by_typing_is_the_one_imported(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = setup(cx).await;
    fs.insert_tree(
        home(),
        json!({ "warp": {
            "alpha.yaml": warp_theme("Alpha"),
            "sunset.yaml": warp_theme("Sunset"),
        } }),
    )
    .await;

    workspace.update_in(cx, |workspace, window, cx| {
        import_color_scheme(workspace, locations(), window, cx)
    });
    assert_eq!(
        picker_labels(&workspace, cx),
        ["Warp: alpha", "Warp: sunset", "Choose a file…"]
    );
    cx.simulate_input("sunset");
    assert_eq!(picker_labels(&workspace, cx), ["Warp: sunset"]);
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();

    assert_eq!(selection(cx), (some("Sunset"), None));
}

#[gpui::test]
async fn confirming_a_listed_theme_imports_it(cx: &mut TestAppContext) {
    let (fs, workspace, cx) = setup(cx).await;
    fs.insert_tree(
        home(),
        json!({ "warp": { "sunset.yaml": concat!(
            "name: Sunset\n",
            "background: '#000000'\n",
            "foreground: '#ffffff'\n",
            "terminal_colors:\n",
            "  normal:\n",
            "    red: '#ff0000'\n",
        ) } }),
    )
    .await;

    workspace.update_in(cx, |workspace, window, cx| {
        import_color_scheme(workspace, locations(), window, cx)
    });
    assert_eq!(
        picker_labels(&workspace, cx),
        ["Warp: sunset", "Choose a file…"]
    );
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();

    assert_eq!(selection(cx), (some("Sunset"), None));
    assert_eq!(drawn_red(cx), red());
}
