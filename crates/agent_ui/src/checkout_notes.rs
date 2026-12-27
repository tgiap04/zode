//! What a checkout is for: how far its work is, a note, and the issue it was
//! made for. Shown on its card in the Branch panel, set by the user there and
//! by the agent working in it through `zode_agents`.
//!
//! Keyed by host and path, and pruned by repository, as
//! [`crate::PermissionBypassStore`] is and for the same reasons.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context as _;
use collections::{HashMap, HashSet};
use db::kvp::KeyValueStore;
use gpui::{App, AppContext as _, Context, Entity, Global, Task};
use i18n::t;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use util::ResultExt as _;

use crate::permission_bypass::BypassHost;

const NOTES_KEY: &str = "CheckoutNotes";
const WRITE_THROTTLE: Duration = Duration::from_millis(500);
pub const MAX_NOTE_CHARACTERS: usize = 500;

struct GlobalCheckoutNotes(Entity<CheckoutNotesStore>);

impl Global for GlobalCheckoutNotes {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkStatus {
    Todo,
    InProgress,
    InReview,
    Done,
}

impl WorkStatus {
    pub const ALL: [Self; 4] = [Self::Todo, Self::InProgress, Self::InReview, Self::Done];

    pub fn label(self) -> &'static str {
        match self {
            Self::Todo => t("To do"),
            Self::InProgress => t("In progress"),
            Self::InReview => t("In review"),
            Self::Done => t("Done"),
        }
    }
}

/// An issue, without its text: that is read again when it is needed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedIssue {
    #[serde(flatten)]
    pub reference: zode_actions::IssueReference,
    pub title: String,
    pub url: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckoutNotes {
    /// The repository's `original_repo_abs_path`, for pruning alone.
    anchor: String,
    #[serde(default)]
    pub status: Option<WorkStatus>,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub issue: Option<LinkedIssue>,
}

impl CheckoutNotes {
    fn says_nothing(&self) -> bool {
        self.status.is_none() && self.note.is_empty() && self.issue.is_none()
    }

    /// `note` as one paragraph of what can be seen, and no longer than a card
    /// has room for.
    pub fn set_note(&mut self, note: &str) {
        self.note = one_paragraph(note, MAX_NOTE_CHARACTERS);
    }
}

fn one_paragraph(text: &str, max_characters: usize) -> String {
    let cleaned = github::check_log_tail::clean_text(text);
    let joined = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() <= max_characters {
        return joined;
    }
    let mut cut: String = joined
        .chars()
        .take(max_characters.saturating_sub(1))
        .collect();
    cut.push('\u{2026}');
    cut
}

type Checkouts = HashMap<String, CheckoutNotes>;

pub struct CheckoutNotesStore {
    /// Host identity, empty for this machine -> checkout path -> notes.
    hosts: HashMap<String, Checkouts>,
    /// Checkouts written down before Git was seen to list them, which a list
    /// read a moment earlier must not have pruned.
    just_made: HashSet<(String, String)>,
    loaded: bool,
    pending_write: Option<Task<Option<()>>>,
}

/// Git writes `C:/repo` where the rest of the app has `C:\\repo`.
fn checkout_key(host: &BypassHost, checkout: &Path) -> String {
    let checkout = checkout.to_string_lossy();
    if cfg!(windows) && *host == BypassHost::Local {
        checkout.replace('/', "\\")
    } else {
        checkout.into_owned()
    }
}

fn host_key(host: &BypassHost) -> &str {
    match host {
        BypassHost::Local => "",
        BypassHost::Remote(identity) => identity,
    }
}

impl CheckoutNotesStore {
    pub fn global(cx: &mut App) -> Entity<Self> {
        if let Some(global) = cx.try_global::<GlobalCheckoutNotes>() {
            return global.0.clone();
        }
        let store = cx.new(|_| Self::new());
        cx.set_global(GlobalCheckoutNotes(store.clone()));
        store
    }

    fn new() -> Self {
        Self {
            hosts: HashMap::default(),
            just_made: HashSet::default(),
            loaded: false,
            pending_write: None,
        }
    }

    /// Reads the record. Idempotent, so every caller may await it.
    pub fn load(&mut self, cx: &mut Context<Self>) -> Task<()> {
        if self.loaded {
            return Task::ready(());
        }
        let kvp = KeyValueStore::global(cx);
        cx.spawn(async move |this, cx| {
            let raw = cx
                .background_spawn(async move { kvp.read_kvp(NOTES_KEY) })
                .await
                .context("loading the notes of checkouts")
                .log_err()
                .flatten();
            this.update(cx, |this, cx| {
                if this.loaded {
                    return;
                }
                let mut hosts = raw.as_deref().map(parse).unwrap_or_default();
                // What is in memory was written since, so it is the newer.
                for (host, checkouts) in std::mem::take(&mut this.hosts) {
                    hosts.entry(host).or_default().extend(checkouts);
                }
                this.hosts = hosts;
                this.loaded = true;
                cx.notify();
            })
            .ok();
        })
    }

    pub fn get(&self, host: &BypassHost, checkout: &Path) -> Option<&CheckoutNotes> {
        self.hosts
            .get(host_key(host))?
            .get(&checkout_key(host, checkout))
    }

    /// Changes what is written of `checkout`, in the repository whose
    /// `original_repo_abs_path` is `anchor`.
    pub fn change(
        &mut self,
        host: &BypassHost,
        checkout: &Path,
        anchor: &Path,
        change: impl FnOnce(&mut CheckoutNotes),
        cx: &mut Context<Self>,
    ) {
        let checkout = checkout_key(host, checkout);
        let anchor = checkout_key(host, anchor);
        let host = host_key(host).to_string();
        let checkouts = self.hosts.entry(host.clone()).or_default();
        let before = checkouts.get(&checkout).cloned();
        let mut notes = before.clone().unwrap_or_default();
        change(&mut notes);
        notes.anchor = anchor;
        if notes.says_nothing() {
            checkouts.remove(&checkout);
            if before.is_none() {
                return;
            }
        } else {
            if before.as_ref() == Some(&notes) {
                return;
            }
            checkouts.insert(checkout.clone(), notes);
            if before.is_none() {
                self.just_made.insert((host, checkout));
            }
        }
        self.schedule_write(cx);
        cx.notify();
    }

    /// The same for a checkout that was just made: what may have been written
    /// of one that was at its path before is not about this one.
    pub fn start(
        &mut self,
        host: &BypassHost,
        checkout: &Path,
        anchor: &Path,
        begin: impl FnOnce(&mut CheckoutNotes),
        cx: &mut Context<Self>,
    ) {
        if let Some(checkouts) = self.hosts.get_mut(host_key(host))
            && checkouts.remove(&checkout_key(host, checkout)).is_some()
        {
            self.schedule_write(cx);
            cx.notify();
        }
        self.change(host, checkout, anchor, begin, cx);
    }

    /// Drops what is written of checkouts of `anchor` that are gone.
    pub fn prune(
        &mut self,
        host: &BypassHost,
        anchor: &Path,
        live_checkouts: &[PathBuf],
        cx: &mut Context<Self>,
    ) {
        // Git always lists the main checkout: an empty list was not read yet.
        if live_checkouts.is_empty() {
            return;
        }
        let Some(checkouts) = self.hosts.get_mut(host_key(host)) else {
            return;
        };
        let anchor = checkout_key(host, anchor);
        let live: HashSet<String> = live_checkouts
            .iter()
            .map(|path| checkout_key(host, path))
            .collect();
        let host = host_key(host);
        let just_made = &mut self.just_made;
        let before = checkouts.len();
        checkouts.retain(|checkout, notes| {
            if notes.anchor != anchor {
                return true;
            }
            let key = (host.to_string(), checkout.clone());
            if live.contains(checkout.as_str()) {
                just_made.remove(&key);
                return true;
            }
            just_made.contains(&key)
        });
        if checkouts.len() != before {
            self.schedule_write(cx);
            cx.notify();
        }
    }

    fn schedule_write(&mut self, cx: &mut Context<Self>) {
        let kvp = KeyValueStore::global(cx);
        let loading = self.load(cx);
        // Replacing the task cancels a write that has not fired yet.
        self.pending_write = Some(cx.spawn(async move |this, cx| {
            // A write before the read would put this one entry over all there are.
            loading.await;
            cx.background_executor().timer(WRITE_THROTTLE).await;
            let value = this
                .read_with(cx, |this, _| {
                    let hosts: HashMap<_, _> = this
                        .hosts
                        .iter()
                        .filter(|(_, checkouts)| !checkouts.is_empty())
                        .collect();
                    serde_json::to_string(&hosts)
                })
                .ok()?
                .log_err()?;
            cx.background_spawn(async move { kvp.write_kvp(NOTES_KEY.to_string(), value).await })
                .await
                .context("writing the notes of checkouts")
                .log_err()
        }));
    }
}

/// Entry by entry, so that one a newer version wrote costs only itself.
fn parse(raw: &str) -> HashMap<String, Checkouts> {
    let hosts: HashMap<String, HashMap<String, serde_json::Value>> =
        serde_json::from_str(raw).log_err().unwrap_or_default();
    hosts
        .into_iter()
        .map(|(host, checkouts)| {
            let checkouts = checkouts
                .into_iter()
                .filter_map(|(path, notes)| Some((path, serde_json::from_value(notes).log_err()?)))
                .collect();
            (host, checkouts)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[test]
    fn an_issue_noted_before_other_trackers_were_known_is_read_back() {
        let saved = r#"{"local": {
            "/a": {"anchor": "/r", "issue": {"repository": "o/r", "number": 7, "title": "T", "url": "u"}},
            "/b": {"anchor": "/r", "issue": {"tracker": "Jira", "key": "ABC-7", "title": "T", "url": "u"}}
        }}"#;
        let hosts = parse(saved);
        let reference = |path: &str| {
            let issue = hosts["local"][path].issue.clone().expect("it is noted");
            let written = serde_json::to_value(&issue).expect("it can be written");
            assert_eq!(
                serde_json::from_value::<LinkedIssue>(written).ok(),
                Some(issue.clone())
            );
            (
                issue.reference.place().to_string(),
                issue.reference.to_string(),
            )
        };
        assert_eq!(reference("/a"), ("o/r".to_string(), "#7".to_string()));
        assert_eq!(reference("/b"), ("Jira".to_string(), "ABC-7".to_string()));
    }

    fn store(cx: &mut TestAppContext) -> Entity<CheckoutNotesStore> {
        cx.update(|cx| cx.set_global(db::AppDatabase::test_new()));
        cx.new(|_| CheckoutNotesStore::new())
    }

    fn repository() -> &'static Path {
        Path::new("/repo")
    }

    fn set_status(
        store: &Entity<CheckoutNotesStore>,
        host: &BypassHost,
        checkout: &str,
        status: Option<WorkStatus>,
        cx: &mut TestAppContext,
    ) {
        store.update(cx, |store, cx| {
            store.change(
                host,
                Path::new(checkout),
                repository(),
                |notes| notes.status = status,
                cx,
            )
        });
    }

    fn status(
        store: &Entity<CheckoutNotesStore>,
        host: &BypassHost,
        checkout: &str,
        cx: &mut TestAppContext,
    ) -> Option<WorkStatus> {
        store.read_with(cx, |store, _| store.get(host, Path::new(checkout))?.status)
    }

    #[gpui::test]
    async fn notes_are_there_after_a_restart(cx: &mut TestAppContext) {
        let first = store(cx);
        first.update(cx, |store, cx| {
            store.change(
                &BypassHost::Local,
                Path::new("/repo-a"),
                repository(),
                |notes| {
                    notes.status = Some(WorkStatus::InReview);
                    notes.set_note("waits for the\nserver team");
                    notes.issue = Some(LinkedIssue {
                        reference: zode_actions::IssueReference::GitHub {
                            repository: "o/r".to_string(),
                            number: 7,
                        },
                        title: "Login fails".to_string(),
                        url: "https://github.com/o/r/issues/7".to_string(),
                    });
                },
                cx,
            )
        });
        cx.executor().advance_clock(WRITE_THROTTLE * 2);
        cx.run_until_parked();

        let second = cx.new(|_| CheckoutNotesStore::new());
        second.update(cx, |store, cx| store.load(cx)).await;

        let written = |store: &Entity<CheckoutNotesStore>, cx: &mut TestAppContext| {
            store.read_with(cx, |store, _| {
                store.get(&BypassHost::Local, Path::new("/repo-a")).cloned()
            })
        };
        let notes = written(&second, cx).expect("the notes are read back");
        assert_eq!(notes.note, "waits for the server team");
        assert_eq!(Some(notes), written(&first, cx));
    }

    #[gpui::test]
    async fn a_note_made_before_the_record_was_read_does_not_replace_it(cx: &mut TestAppContext) {
        let first = store(cx);
        set_status(
            &first,
            &BypassHost::Local,
            "/repo-a",
            Some(WorkStatus::Done),
            cx,
        );
        cx.executor().advance_clock(WRITE_THROTTLE * 2);
        cx.run_until_parked();

        let second = cx.new(|_| CheckoutNotesStore::new());
        set_status(
            &second,
            &BypassHost::Local,
            "/repo-b",
            Some(WorkStatus::Todo),
            cx,
        );
        cx.executor().advance_clock(WRITE_THROTTLE * 2);
        cx.run_until_parked();

        let third = cx.new(|_| CheckoutNotesStore::new());
        third.update(cx, |store, cx| store.load(cx)).await;
        let host = BypassHost::Local;
        assert_eq!(status(&third, &host, "/repo-a", cx), Some(WorkStatus::Done));
        assert_eq!(status(&third, &host, "/repo-b", cx), Some(WorkStatus::Todo));
    }

    #[gpui::test]
    fn one_path_on_two_hosts_is_two_checkouts(cx: &mut TestAppContext) {
        let store = store(cx);
        let remote = BypassHost::Remote("wsl:Ubuntu".to_string());
        set_status(&store, &remote, "/repo-a", Some(WorkStatus::Done), cx);
        assert_eq!(status(&store, &BypassHost::Local, "/repo-a", cx), None);
        assert_eq!(
            status(&store, &remote, "/repo-a", cx),
            Some(WorkStatus::Done)
        );
    }

    #[gpui::test]
    fn a_checkout_that_is_gone_takes_its_notes_with_it(cx: &mut TestAppContext) {
        let store = store(cx);
        let host = BypassHost::Local;
        set_status(&store, &host, "/repo-a", Some(WorkStatus::Done), cx);
        let prune = |live: &[&str], cx: &mut TestAppContext| {
            let live: Vec<PathBuf> = live.iter().map(PathBuf::from).collect();
            store.update(cx, |store, cx| store.prune(&host, repository(), &live, cx));
        };

        prune(&["/repo"], cx);
        assert_eq!(
            status(&store, &host, "/repo-a", cx),
            Some(WorkStatus::Done),
            "a list from before the checkout was made"
        );
        prune(&["/repo", "/repo-a"], cx);
        prune(&[], cx);
        assert_eq!(status(&store, &host, "/repo-a", cx), Some(WorkStatus::Done));
        prune(&["/repo"], cx);
        assert_eq!(status(&store, &host, "/repo-a", cx), None);
    }

    #[gpui::test]
    fn a_new_checkout_does_not_inherit_the_notes_of_the_one_before(cx: &mut TestAppContext) {
        let store = store(cx);
        let host = BypassHost::Local;
        set_status(&store, &host, "/repo-a", Some(WorkStatus::Done), cx);
        let live = [PathBuf::from("/repo"), PathBuf::from("/repo-a")];
        store.update(cx, |store, cx| store.prune(&host, repository(), &live, cx));

        store.update(cx, |store, cx| {
            store.start(
                &host,
                Path::new("/repo-a"),
                repository(),
                |notes| notes.set_note("another task"),
                cx,
            )
        });
        assert_eq!(status(&store, &host, "/repo-a", cx), None);
        store.update(cx, |store, cx| {
            store.prune(&host, repository(), &live[..1], cx)
        });
        store.read_with(cx, |store, _| {
            let notes = store.get(&host, Path::new("/repo-a"));
            assert_eq!(
                notes.map(|notes| notes.note.as_str()),
                Some("another task"),
                "a list from before it was made does not take it"
            );
        });
    }

    #[gpui::test]
    fn another_repository_keeps_its_notes(cx: &mut TestAppContext) {
        let store = store(cx);
        let host = BypassHost::Local;
        set_status(&store, &host, "/repo-a", Some(WorkStatus::Done), cx);
        let live = [PathBuf::from("/repo-a")];
        store.update(cx, |store, cx| store.prune(&host, repository(), &live, cx));

        let live = [PathBuf::from("/other")];
        store.update(cx, |store, cx| {
            store.prune(&host, Path::new("/other"), &live, cx)
        });
        assert_eq!(status(&store, &host, "/repo-a", cx), Some(WorkStatus::Done));
    }

    #[cfg(windows)]
    #[gpui::test]
    fn a_path_git_wrote_is_the_same_checkout(cx: &mut TestAppContext) {
        let store = store(cx);
        let host = BypassHost::Local;
        set_status(&store, &host, r"C:\trees\a", Some(WorkStatus::Done), cx);
        assert_eq!(
            status(&store, &host, "C:/trees/a", cx),
            Some(WorkStatus::Done)
        );
    }

    #[test]
    fn a_note_is_one_bounded_paragraph_of_visible_text() {
        let mut notes = CheckoutNotes::default();
        notes.set_note("  red \u{1b}[31mtext\u{1b}[0m\r\n\r\nand\u{202e} more\t ");
        assert_eq!(notes.note, "red text and more");
        notes.set_note(&"é".repeat(MAX_NOTE_CHARACTERS + 1));
        assert_eq!(notes.note.chars().count(), MAX_NOTE_CHARACTERS);
        assert!(notes.note.ends_with('\u{2026}'));
    }

    #[test]
    fn an_entry_this_version_cannot_read_costs_only_itself() {
        let hosts = parse(
            r#"{"": {"/a": {"anchor": "/r", "status": "blocked"}, "/b": {"anchor": "/r", "note": "kept"}}}"#,
        );
        let local = hosts.get("").expect("this machine's checkouts");
        assert_eq!(local.len(), 1);
        assert_eq!(
            local.get("/b").map(|notes| notes.note.as_str()),
            Some("kept")
        );
    }
}
