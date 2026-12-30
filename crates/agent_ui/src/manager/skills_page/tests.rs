//! The page over a home, a record file and a repository in a temporary folder.
//! `git` is run on that repository; no network.

use std::path::Path;

use fs::FakeFs;
use gpui::{TestAppContext, VisualTestContext};
use project::Project;
use settings::SettingsStore;
use util::path;
use workspace::MultiWorkspace;

use super::*;
use crate::skill_sources::commit_all;

const SKILL: &str = "---\nname: review\n---\n";

struct Fixture {
    directory: tempfile::TempDir,
    places: Places,
    workspace: Entity<Workspace>,
}

impl Fixture {
    async fn new(cx: &mut TestAppContext) -> (Self, &mut VisualTestContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            let settings = SettingsStore::test(cx);
            cx.set_global(settings);
            cx.set_global(db::AppDatabase::test_new());
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
        });
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/w"), serde_json::json!({})).await;
        let project = Project::test(fs, [path!("/w").as_ref()], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());

        let directory = tempfile::tempdir().unwrap();
        let repository = directory.path().join("repository");
        let url = repository.to_string_lossy().into_owned();
        let places = Places {
            home: directory.path().join("home"),
            records: directory.path().join("agent_skills.json"),
            url_of: Arc::new(move |_: &str| Ok(url.clone())),
        };
        let fixture = Self {
            directory,
            places,
            workspace,
        };
        fixture.publish("v1");
        (fixture, cx)
    }

    /// Commits the skill with `script` upstream, and gives the commit.
    fn publish(&self, script: &str) -> String {
        let skill = self.directory.path().join("repository/skills/review");
        std::fs::create_dir_all(skill.join("scripts")).unwrap();
        std::fs::write(skill.join("SKILL.md"), SKILL).unwrap();
        std::fs::write(skill.join("scripts/run.sh"), script).unwrap();
        commit_all(&self.directory.path().join("repository"))
    }

    fn page(&self, cx: &mut VisualTestContext) -> Entity<SkillsPage> {
        let places = self.places.clone();
        let page = cx.update(|window, cx| cx.new(|cx| SkillsPage::over(places, window, cx)));
        cx.run_until_parked();
        page
    }

    fn copy(&self, agent_folder: &str) -> PathBuf {
        self.places.home.join(agent_folder).join("review")
    }

    fn script(&self, agent_folder: &str) -> String {
        std::fs::read_to_string(self.copy(agent_folder).join("scripts/run.sh")).unwrap_or_default()
    }

    fn records(&self) -> Records {
        agent_toolkit::store::load(&self.places.records).unwrap()
    }

    fn commit(&self, agent: &str) -> Option<String> {
        self.records().0.get(agent)?.get("review")?.commit.clone()
    }
}

const CLAUDE: &str = ".claude/skills";
const CODEX: &str = ".codex/skills";

async fn fetched(page: &Entity<SkillsPage>, cx: &mut VisualTestContext) {
    cx.condition(page, |page, _| {
        page.fetching.is_none() || page.problem.is_some()
    })
    .await;
    cx.run_until_parked();
}

async fn find(page: &Entity<SkillsPage>, cx: &mut VisualTestContext) {
    page.update_in(cx, |page, window, cx| {
        page.source
            .update(cx, |field, cx| field.set_text("me/repo", window, cx));
        page.fetch(cx);
    });
    fetched(page, cx).await;
    page.read_with(cx, |page, _| assert_eq!(page.problem, None));
}

fn candidate(page: &Entity<SkillsPage>, cx: &mut VisualTestContext) -> Candidate {
    page.read_with(cx, |page, _| {
        let fetched = page.draft.fetched.as_ref().expect("something was fetched");
        fetched.candidates[0].clone()
    })
}

fn install(page: &Entity<SkillsPage>, agents: &[&str], cx: &mut VisualTestContext) {
    let candidate = candidate(page, cx);
    page.update(cx, |page, cx| {
        page.agents = agents.iter().map(|agent| agent.to_string()).collect();
        page.install(candidate, cx);
    });
    cx.run_until_parked();
    page.read_with(cx, |page, _| assert_eq!(page.problem, None));
}

/// Presses Update on the first installed skill and waits for what it brings.
async fn update(page: &Entity<SkillsPage>, cx: &mut VisualTestContext) {
    page.update(cx, |page, cx| {
        let skill = page.installed[0].clone();
        page.update_skill(skill, cx);
    });
    fetched(page, cx).await;
}

#[gpui::test]
async fn a_file_of_a_candidate_is_read_before_anything_is_installed(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::new(cx).await;
    let page = fixture.page(cx);
    find(&page, cx).await;
    page.update(cx, |page, cx| page.toggle_files("skills/review".into(), cx));
    cx.run_until_parked();
    page.read_with(cx, |page, _| {
        let listing = page.draft.shown.get("skills/review").expect("listed");
        let files: Vec<_> = listing
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.bytes))
            .collect();
        assert_eq!(
            files,
            [("SKILL.md", SKILL.len() as u64), ("scripts/run.sh", 2)]
        );
    });

    page.update_in(cx, |page, window, cx| {
        let fetched = page.draft.fetched.clone().unwrap();
        let path = "scripts/run.sh".into();
        page.open_file(fetched, "skills/review".into(), path, window, cx);
    });
    cx.run_until_parked();
    let editor = fixture.workspace.read_with(cx, |workspace, cx| {
        workspace.active_item_as::<Editor>(cx).expect("it is open")
    });
    editor.update(cx, |editor, cx| {
        assert_eq!(editor.text(cx), "v1");
        assert!(editor.read_only(cx));
        let buffer = editor.buffer().read(cx).as_singleton().unwrap();
        assert!(!buffer.read(cx).is_dirty(), "closing it asks nothing");
        assert!(buffer.read(cx).file().is_none(), "no tool is run on it");
    });
    assert!(!fixture.places.home.exists(), "looking installs nothing");

    page.update(cx, |page, cx| page.toggle_files("skills/review".into(), cx));
    page.read_with(cx, |page, _| assert!(page.draft.shown.is_empty()));
}

#[gpui::test]
async fn what_was_fetched_is_what_is_installed_after_the_window_was_closed(
    cx: &mut TestAppContext,
) {
    let (fixture, cx) = Fixture::new(cx).await;
    let first = fixture.publish("v1");
    let page = fixture.page(cx);
    find(&page, cx).await;
    // Reading a file closes the window, and the page goes with it.
    drop(page);
    fixture.publish("v2");

    let page = fixture.page(cx);
    page.read_with(cx, |page, _| {
        assert!(page.draft.fetched.is_some(), "the checkout is kept");
    });
    install(&page, &["claude-acp"], cx);
    assert_eq!(fixture.script(CLAUDE), "v1");
    assert_eq!(fixture.commit("claude-acp"), Some(first));
}

#[gpui::test]
async fn files_put_away_are_still_what_was_shown(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::new(cx).await;
    let page = fixture.page(cx);
    // A folder is installed as it is on the disk, so it can change between the
    // look at it and the install.
    let folder = fixture.directory.path().join("repository");
    let source = folder.to_string_lossy().into_owned();
    page.update_in(cx, |page, window, cx| {
        page.source
            .update(cx, |field, cx| field.set_text(&source, window, cx));
        page.fetch(cx);
    });
    fetched(&page, cx).await;
    let toggle = |cx: &mut VisualTestContext| {
        page.update(cx, |page, cx| page.toggle_files("skills/review".into(), cx));
        cx.run_until_parked();
    };
    toggle(cx);
    toggle(cx);
    fixture.publish("v2");

    let candidate = candidate(&page, cx);
    page.update(cx, |page, cx| page.install(candidate, cx));
    cx.run_until_parked();
    page.read_with(cx, |page, _| {
        let problem = page.problem.as_ref().expect("it is refused");
        assert!(
            problem.contains("changed after they were shown"),
            "{problem}"
        );
    });
    assert!(!fixture.places.home.exists(), "nothing unread is installed");

    // Looked at again, it is what gets installed.
    toggle(cx);
    install(&page, &["claude-acp"], cx);
    assert_eq!(fixture.script(CLAUDE), "v2");
}

#[gpui::test]
async fn a_copy_removed_while_the_question_was_open_is_named(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::new(cx).await;
    let page = fixture.page(cx);
    find(&page, cx).await;
    install(&page, &["claude-acp", "codex-acp"], cx);

    for (script, gone, kept) in [("v2", CODEX, CLAUDE), ("v3", CLAUDE, CODEX)] {
        if script == "v3" {
            find(&page, cx).await;
            install(&page, &["codex-acp"], cx);
        }
        fixture.publish(script);
        update(&page, cx).await;
        std::fs::remove_dir_all(fixture.copy(gone)).unwrap();
        page.update(cx, |page, cx| page.confirm_update(cx));
        cx.run_until_parked();

        assert!(!fixture.copy(gone).exists(), "it is not put back");
        assert_eq!(fixture.script(kept), script);
        let agent = if gone == CODEX {
            "Codex"
        } else {
            "Claude Code"
        };
        page.read_with(cx, |page, _| {
            assert_eq!(page.problem, None);
            let (_, said) = page.notice.as_ref().expect("it says so");
            assert_eq!(
                said.as_ref(),
                format!(
                    "review was removed from {agent} after the question, so it was not \
                         put back there."
                )
            );
        });
    }
}

#[gpui::test]
async fn an_update_shows_what_would_change_and_waits_for_a_yes(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::new(cx).await;
    let first = fixture.publish("v1");
    let page = fixture.page(cx);
    find(&page, cx).await;
    install(&page, &["claude-acp", "codex-acp"], cx);
    let records = fixture.records();
    let second = fixture.publish("v2");

    update(&page, cx).await;
    page.read_with(cx, |page, _| {
        let pending = page.draft.update.as_ref().expect("it asks first");
        assert_eq!(pending.plan.commit.as_ref(), Some(&second));
        assert_eq!(pending.plan.copies.len(), 2);
        for copy in &pending.plan.copies {
            assert_eq!(copy.commit.as_ref(), Some(&first));
            assert_eq!(copy.changes.changed, ["scripts/run.sh"]);
            assert!(copy.changes.added.is_empty() && copy.changes.removed.is_empty());
        }
        assert_eq!(alike(&pending.plan.copies).len(), 1);
    });
    assert_eq!(fixture.script(CLAUDE), "v1");
    assert_eq!(fixture.script(CODEX), "v1");
    assert_eq!(fixture.records(), records);

    page.update(cx, |page, cx| page.cancel_update(cx));
    cx.run_until_parked();
    page.read_with(cx, |page, _| assert!(page.draft.update.is_none()));
    assert_eq!(fixture.script(CLAUDE), "v1");
    assert_eq!(fixture.records(), records);

    update(&page, cx).await;
    page.update(cx, |page, cx| page.confirm_update(cx));
    cx.run_until_parked();
    page.read_with(cx, |page, _| {
        assert_eq!(page.problem, None);
        assert!(page.draft.update.is_none());
    });
    for (folder, agent) in [(CLAUDE, "claude-acp"), (CODEX, "codex-acp")] {
        assert_eq!(fixture.script(folder), "v2", "{agent}");
        assert_eq!(fixture.commit(agent).as_ref(), Some(&second), "{agent}");
    }
}

#[gpui::test]
async fn an_update_with_nothing_new_says_so_and_installs_nothing(cx: &mut TestAppContext) {
    let (fixture, cx) = Fixture::new(cx).await;
    let page = fixture.page(cx);
    find(&page, cx).await;
    install(&page, &["claude-acp"], cx);
    let records = fixture.records();
    // Upstream moved, and the skill did not.
    let repository = fixture.directory.path().join("repository");
    std::fs::write(repository.join("README.md"), "more").unwrap();
    commit_all(&repository);

    update(&page, cx).await;
    page.read_with(cx, |page, _| {
        assert_eq!(page.problem, None);
        assert!(page.draft.update.is_none());
        let (path, said) = page.notice.as_ref().expect("it says so");
        assert_eq!(path, &page.installed[0].path);
        assert_eq!(said.as_ref(), "review is up to date.");
    });
    assert_eq!(fixture.records(), records);
}

#[gpui::test]
async fn an_update_that_cannot_fetch_is_reported_and_replaces_nothing(cx: &mut TestAppContext) {
    let (mut fixture, cx) = Fixture::new(cx).await;
    let page = fixture.page(cx);
    find(&page, cx).await;
    install(&page, &["claude-acp"], cx);
    let records = fixture.records();
    let gone = fixture.directory.path().join("gone");
    let url = gone.to_string_lossy().into_owned();
    fixture.places.url_of = Arc::new(move |_: &str| Ok(url.clone()));
    let page = fixture.page(cx);

    update(&page, cx).await;
    page.read_with(cx, |page, _| {
        assert!(page.problem.is_some());
        assert!(page.draft.update.is_none());
    });
    assert_eq!(fixture.script(CLAUDE), "v1");
    assert_eq!(fixture.records(), records);
}

#[test]
fn a_version_without_a_commit_is_said_to_be_unknown() {
    let commit = "0123456789abcdef";
    assert_eq!(
        versions(Some(commit), Some("fedcba9876543210")),
        "From commit 0123456789ab to commit fedcba987654"
    );
    assert_eq!(
        versions(None, Some(commit)),
        "The installed version is unknown. New commit: 0123456789ab"
    );
    assert_eq!(versions(None, None), "The installed version is unknown");
}

#[test]
fn a_file_that_is_not_text_is_not_opened() {
    assert_eq!(as_text(b"a".to_vec(), "a").unwrap(), "a");
    assert!(as_text(vec![0xff, 0xfe], "a").is_err());
    assert!(as_text(b"a\0b".to_vec(), "a").is_err());
}

fn places(directory: &Path) -> Places {
    Places {
        home: directory.join("home"),
        records: directory.join("agent_skills.json"),
        url_of: Arc::new(skills::clone_url),
    }
}

fn record(records: &mut Records, name: &str) {
    records.0.entry("claude-acp".into()).or_default().insert(
        name.into(),
        skills::Record {
            source: "me/repo".into(),
            subpath: String::new(),
            commit: None,
            hash: String::new(),
        },
    );
}

#[test]
fn two_changes_to_the_installed_list_at_once_both_last() {
    let directory = tempfile::tempdir().unwrap();
    let places = places(directory.path());
    let lock = places.records.with_extension("lock");
    let (inside, entered) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let other = {
            let places = &places;
            scope.spawn(move || {
                entered.recv().unwrap();
                change(places, |records| {
                    record(records, "second");
                    Ok(())
                })
                .unwrap();
            })
        };
        let mut was_free = true;
        change(&places, |records| {
            // What another process would find.
            was_free = agent_toolkit::store::try_lock(&lock).unwrap().is_some();
            inside.send(()).unwrap();
            record(records, "first");
            Ok(())
        })
        .unwrap();
        other.join().unwrap();
        assert!(!was_free, "another process could have changed it");
    });
    let kept = |places: &Places| -> Vec<String> {
        let records: Records = agent_toolkit::store::load(&places.records).unwrap();
        records.0["claude-acp"].keys().cloned().collect()
    };
    assert_eq!(kept(&places), ["first", "second"]);

    // What was done before a failure is still listed.
    let failed = change(&places, |records| {
        record(records, "third");
        anyhow::bail!("the next one failed")
    });
    assert!(failed.is_err());
    assert_eq!(kept(&places), ["first", "second", "third"]);
}
