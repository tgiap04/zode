use std::path::PathBuf;
use std::sync::Arc;

use fs::FakeFs;
use gpui::TestAppContext;
use serde_json::{Value, json};
use util::path;

use super::*;
use crate::color_scheme_discovery::{SchemeLocations, SchemeSource, discover, load_scheme};

fn home() -> PathBuf {
    PathBuf::from(path!("/home/tester"))
}

fn main_config() -> PathBuf {
    home().join("kitty/kitty.conf")
}

fn some(color: &str) -> Option<String> {
    Some(color.to_string())
}

async fn files(tree: Value, cx: &mut TestAppContext) -> Arc<FakeFs> {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(home(), tree).await;
    fs
}

async fn read(fs: &FakeFs) -> KittyConfig {
    read_kitty_config(fs, &main_config(), &home())
        .await
        .expect("a config")
}

fn locations() -> SchemeLocations {
    SchemeLocations {
        home: home(),
        ghostty_configs: vec![home().join("ghostty/config")],
        ghostty_fallback_configs: vec![home().join("fallback/config")],
        ghostty_themes: Vec::new(),
        warp_themes: Vec::new(),
        kitty_configs: vec![home().join("absent/kitty.conf"), main_config()],
    }
}

#[gpui::test]
async fn includes_are_read_in_their_place_from_the_including_folder(cx: &mut TestAppContext) {
    let elsewhere = home().join("elsewhere/absolute.conf");
    let config = format!(
        "background #000000\ninclude themes/night.conf\ncursor #00ff00\n\
         include {}\ninclude ~/tilde.conf\n",
        elsewhere.display()
    );
    let fs = files(
        json!({
            "kitty": {
                "kitty.conf": config,
                "themes": {
                    "night.conf": "background #101010\ninclude more.conf\n",
                    "more.conf": "color1 #ff0000\n",
                },
            },
            "elsewhere": { "absolute.conf": "color2 #00ff00\n" },
            "tilde.conf": "color3 #0000ff\n",
        }),
        cx,
    )
    .await;

    let config = read(&fs).await;

    assert_eq!(config.colors.background, some("#101010"));
    assert_eq!(config.colors.cursor, some("#00ff00"));
    assert_eq!(config.colors.red, some("#ff0000"));
    assert_eq!(config.colors.green, some("#00ff00"));
    assert_eq!(config.colors.yellow, some("#0000ff"));
    assert_eq!(config.problems, Vec::<String>::new());
}

#[gpui::test]
async fn a_relative_include_does_not_lead_out_of_the_config_folder(cx: &mut TestAppContext) {
    let fs = files(
        json!({
            "kitty": {
                "kitty.conf": "include ../secret.conf\ninclude themes/../../secret.conf\n\
                    include $HOME/secret.conf\ncursor #00ff00\n",
                "themes": {},
            },
            "secret.conf": "foreground #abcdef\n",
        }),
        cx,
    )
    .await;

    let config = read(&fs).await;

    assert_eq!(config.colors.foreground, None);
    assert_eq!(config.colors.cursor, some("#00ff00"));
    assert_eq!(config.problems.len(), 3, "{:?}", config.problems);
}

#[gpui::test]
async fn a_theme_included_from_elsewhere_includes_what_lies_beside_it(cx: &mut TestAppContext) {
    let absolute = home().join("shared/theme.conf");
    let fs = files(
        json!({
            "kitty": {
                "kitty.conf": format!(
                    "include ~/themes/current.conf\ninclude {}\n",
                    absolute.display()
                ),
            },
            "themes": {
                "current.conf": "include colors.conf\ninclude more/deep.conf\n\
                    include ../outside.conf\n",
                "colors.conf": "color1 #ff0000\n",
                // Still inside the folder of the file named outright.
                "more": { "deep.conf": "include ../last.conf\n" },
                "last.conf": "color2 #00ff00\n",
            },
            "shared": {
                "theme.conf": "include beside.conf\n",
                "beside.conf": "color3 #0000ff\n",
            },
            "outside.conf": "foreground #abcdef\n",
        }),
        cx,
    )
    .await;

    let config = read(&fs).await;

    assert_eq!(config.colors.red, some("#ff0000"));
    assert_eq!(config.colors.green, some("#00ff00"));
    assert_eq!(config.colors.yellow, some("#0000ff"));
    assert_eq!(config.colors.foreground, None);
    assert!(
        matches!(
            config.problems.as_slice(),
            [problem] if problem.contains("outside.conf") && problem.contains("leads out")
        ),
        "{:?}",
        config.problems
    );
}

#[gpui::test]
async fn a_file_named_outright_inside_the_config_folder_is_still_bounded_by_it(
    cx: &mut TestAppContext,
) {
    let inside = home().join("kitty/themes/night.conf");
    let fs = files(
        json!({
            "kitty": {
                "kitty.conf": format!("include {}\n", inside.display()),
                "themes": { "night.conf": "include ../colors.conf\n" },
                "colors.conf": "color1 #ff0000\n",
            },
        }),
        cx,
    )
    .await;

    let config = read(&fs).await;

    assert_eq!(config.colors.red, some("#ff0000"));
    assert_eq!(config.problems, Vec::<String>::new());
}

#[gpui::test]
async fn an_include_that_names_a_network_place_is_not_read(cx: &mut TestAppContext) {
    // Looking at one has Windows send the user's credentials to its host.
    let named = [
        r"\\host\share\x.conf",
        "//host/share/x.conf",
        r"\/host\share\x.conf",
        "~///host/share/x.conf",
        "file:///host/share/x.conf",
        "file:x.conf",
        "https://host/share/x.conf",
    ];
    let config: String = named
        .iter()
        .map(|name| format!("include {name}\n"))
        .collect();
    let fs = files(json!({ "kitty": { "kitty.conf": config } }), cx).await;
    // What would be read, were such a name taken for a file of this machine.
    fs.insert_tree(
        path!("/host"),
        json!({ "share": { "x.conf": "color1 #ff0000\n" } }),
    )
    .await;

    let config = read(&fs).await;

    assert_eq!(config.colors.red, None);
    assert_eq!(config.problems.len(), named.len(), "{:?}", config.problems);
    for (name, problem) in named.iter().zip(&config.problems) {
        assert!(
            problem.contains(&format!("`include {name}` was left out"))
                && problem.contains("network path or a URL"),
            "{problem}"
        );
    }
}

#[gpui::test]
async fn a_cycle_of_includes_ends(cx: &mut TestAppContext) {
    let fs = files(
        json!({
            "kitty": {
                "kitty.conf": "include kitty.conf\ninclude other.conf\ncursor #00ff00\n",
                "other.conf": "include kitty.conf\ninclude ./other.conf\ncolor1 #ff0000\n",
            },
        }),
        cx,
    )
    .await;

    let config = read(&fs).await;

    assert_eq!(config.colors.cursor, some("#00ff00"));
    assert_eq!(config.colors.red, some("#ff0000"));
    assert_eq!(config.problems.len(), 3, "{:?}", config.problems);
}

#[gpui::test]
async fn includes_are_followed_to_a_small_depth_and_number(cx: &mut TestAppContext) {
    let chain: serde_json::Map<String, Value> = (1..=7)
        .map(|depth| {
            let text = format!("color{depth} #ff0000\ninclude {}.conf\n", depth + 1);
            (format!("{depth}.conf"), json!(text))
        })
        .chain([("kitty.conf".to_string(), json!("include 1.conf\n"))])
        .collect();
    let fs = files(json!({ "kitty": chain }), cx).await;

    let config = read(&fs).await;

    assert_eq!(config.colors.magenta, some("#ff0000"), "the fifth");
    assert_eq!(config.colors.cyan, None, "the sixth");
    assert_eq!(config.problems.len(), 1, "{:?}", config.problems);

    let many = "include gone.conf\n".repeat(10_000) + "cursor #00ff00\n";
    let fs = files(json!({ "kitty": { "kitty.conf": many } }), cx).await;
    let config = read(&fs).await;
    assert_eq!(config.colors.cursor, some("#00ff00"));
    assert!(config.problems.len() <= 65, "{}", config.problems.len());
}

#[gpui::test]
async fn a_missing_or_malformed_file_is_a_message(cx: &mut TestAppContext) {
    let fs = files(
        json!({
            "kitty": {
                "kitty.conf": "include gone.conf\ninclude folder\ninclude big.conf\n\
                    cursor #00ff00\n\u{1}\u{2} = [\ncolor1\n",
                "folder": {},
                "big.conf": "#".repeat(1024 * 1024 + 1),
            },
        }),
        cx,
    )
    .await;
    let config = read(&fs).await;
    assert_eq!(config.colors.cursor, some("#00ff00"));
    assert_eq!(config.problems.len(), 3, "{:?}", config.problems);

    let fs = files(json!({ "kitty": {} }), cx).await;
    assert!(
        read_kitty_config(fs.as_ref(), &main_config(), &home())
            .await
            .is_err()
    );
    fs.insert_file(main_config(), vec![0xff, 0xfe, 0x00]).await;
    assert!(
        read_kitty_config(fs.as_ref(), &main_config(), &home())
            .await
            .is_err()
    );
    let discovery = discover(fs.as_ref(), &locations()).await;
    assert!(discovery.entries.is_empty());
    assert_eq!(discovery.problems.len(), 1, "{:?}", discovery.problems);
}

#[gpui::test]
async fn the_kitty_config_is_offered_and_imported(cx: &mut TestAppContext) {
    let fs = files(
        json!({
            "kitty": {
                "kitty.conf": "include theme.conf\ninclude gone.conf\n",
                "theme.conf": "background #101010\n",
            },
        }),
        cx,
    )
    .await;

    let discovery = discover(fs.as_ref(), &locations()).await;
    let [entry] = discovery.entries.as_slice() else {
        panic!("one entry: {:?}", discovery.entries);
    };
    assert_eq!(entry.label, "Kitty: current config");
    assert_eq!(discovery.problems.len(), 1, "{:?}", discovery.problems);

    let mut problems = Vec::new();
    let loaded = load_scheme(
        fs.as_ref(),
        &locations(),
        entry.source.clone(),
        false,
        &mut problems,
    )
    .await
    .expect("the config's colours");
    assert_eq!(loaded.name, "Kitty config");
    assert_eq!(loaded.colors.background, some("#101010"));
}

#[gpui::test]
async fn a_chosen_kitty_file_is_read_with_its_includes(cx: &mut TestAppContext) {
    let fs = files(
        json!({
            "kitty": {
                "kitty.conf": "include theme.conf\ninclude gone.conf\n",
                "theme.conf": "background #101010\n",
            },
            "Nord.conf": "background #2e3440\ncolor1 #bf616a\n",
            "empty": "font_size 12\n",
        }),
        cx,
    )
    .await;
    let mut problems = Vec::new();
    let mut load = async |file: PathBuf| {
        let source = SchemeSource::for_file(file);
        load_scheme(fs.as_ref(), &locations(), source, false, &mut problems).await
    };

    let loaded = load(main_config()).await.expect("a kitty config");
    assert_eq!(loaded.name, "Kitty config");
    assert_eq!(loaded.colors.background, some("#101010"));
    let theme = load(home().join("Nord.conf")).await.expect("a kitty theme");
    assert_eq!(theme.name, "Nord");
    assert_eq!(theme.colors.red, some("#bf616a"));
    let error = load(home().join("empty")).await.expect_err("no colour");
    assert!(
        format!("{error:#}").contains("no colour found"),
        "{error:#}"
    );
    assert!(
        matches!(problems.as_slice(), [problem] if problem.contains("gone.conf")),
        "{problems:?}"
    );
}

#[test]
fn kitty_is_looked_for_where_it_reads_its_config() {
    let config_home = home().join("xdg");
    let locations = SchemeLocations::new(home(), Some(config_home.clone()), None, None);
    if cfg!(windows) {
        assert!(locations.kitty_configs.is_empty());
        return;
    }
    assert_eq!(
        locations.kitty_configs.first(),
        Some(&config_home.join("kitty").join("kitty.conf"))
    );
    assert!(
        locations
            .kitty_configs
            .contains(&home().join(".config").join("kitty").join("kitty.conf"))
    );
    let named = home().join("mine");
    assert_eq!(
        locations
            .clone()
            .with_kitty_config_directory(Some(named.clone()))
            .kitty_configs,
        [named.join("kitty.conf")]
    );
    assert_eq!(
        locations
            .clone()
            .with_kitty_config_directory(None)
            .kitty_configs,
        locations.kitty_configs
    );
}

#[test]
fn ghostty_is_looked_for_in_the_windows_folders_too() {
    let local = home().join("local");
    let roaming = home().join("roaming");
    let locations = SchemeLocations::new(home(), None, None, None)
        .with_windows_folders(Some(local.clone()), Some(roaming.clone()));

    assert!(
        locations
            .ghostty_configs
            .contains(&local.join("ghostty").join("config"))
    );
    assert!(
        locations
            .ghostty_configs
            .iter()
            .all(|path| !path.starts_with(&roaming))
    );
    assert_eq!(
        locations.ghostty_fallback_configs,
        [
            roaming.join("ghostty").join("config"),
            roaming.join("ghostty").join("config.ghostty"),
        ]
    );
    for folder in [local, roaming] {
        assert!(
            locations
                .ghostty_themes
                .contains(&folder.join("ghostty").join("themes"))
        );
    }
}

#[gpui::test]
async fn the_fallback_config_is_read_only_when_there_is_no_other(cx: &mut TestAppContext) {
    let fs = files(
        json!({ "fallback": { "config": "background = #222222\n" } }),
        cx,
    )
    .await;
    let entries = discover(fs.as_ref(), &locations()).await.entries;
    assert!(
        matches!(
            entries.as_slice(),
            [entry] if matches!(
                &entry.source,
                SchemeSource::GhosttyConfig { colors, .. } if colors.background == some("#222222")
            )
        ),
        "{entries:?}"
    );

    fs.insert_tree(
        home(),
        json!({ "ghostty": { "config": "font-size = 1\n" } }),
    )
    .await;
    assert!(discover(fs.as_ref(), &locations()).await.entries.is_empty());
}
