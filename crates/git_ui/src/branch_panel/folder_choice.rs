//! "Only these folders" of the "Create worktree" form: the folders of the
//! repository to check out, and the sets chosen for it before.

use std::collections::BTreeSet;
use std::path::PathBuf;

use db::kvp::KeyValueStore;
use git::repository::{EMPTY_TREE_OID, RepoPath};
use git::status::DiffTreeType;
use gpui::{Entity, Subscription, Task, Window, prelude::*};
use i18n::{error_text, t, tr};
use project::git_store::Repository;
use ui::{Checkbox, FieldColors, SwitchField, ToggleState, Tooltip, prelude::*};
use ui_input::{ErasedEditorEvent, InputField};
use util::ResultExt as _;

/// How many sets of folders are kept for a repository.
const RECENT_SETS: usize = 5;
/// How many folders the list draws; the rest are reached by typing.
const LISTED_FOLDERS: usize = 100;

enum Listing {
    Loading,
    Loaded(Folders),
    Failed(SharedString),
}

struct Folder {
    name: SharedString,
    lowercase: String,
}

/// The folders of a repository, and those of them the filter leaves.
struct Folders {
    all: Vec<Folder>,
    listed: Vec<SharedString>,
    /// How many more the filter leaves.
    more: usize,
}

impl Folders {
    fn new<'a>(files: impl Iterator<Item = &'a RepoPath>) -> Self {
        let all = folders_of(files)
            .into_iter()
            .map(|name| Folder {
                lowercase: name.to_lowercase(),
                name,
            })
            .collect();
        Self {
            all,
            listed: Vec::new(),
            more: 0,
        }
    }

    fn filter(&mut self, query: &str) {
        let query = query.trim().to_lowercase();
        let mut matching = self
            .all
            .iter()
            .filter(|folder| folder.lowercase.contains(&query));
        self.listed = matching
            .by_ref()
            .take(LISTED_FOLDERS)
            .map(|folder| folder.name.clone())
            .collect();
        self.more = matching.count();
    }
}

/// Where the folders are listed from.
#[derive(Clone, PartialEq, Eq)]
struct Source {
    repository: PathBuf,
    revision: String,
}

pub(crate) struct FolderChoice {
    enabled: bool,
    pub(crate) filter: Entity<InputField>,
    source: Option<Source>,
    listing: Listing,
    selected: BTreeSet<SharedString>,
    recent: Vec<Vec<String>>,
    load: Task<()>,
    _subscription: Subscription,
}

fn recent_key(repository: &std::path::Path) -> String {
    format!("git-sparse-folders:{}", repository.to_string_lossy())
}

/// Every folder that holds one of `files`, at any depth.
fn folders_of<'a>(files: impl Iterator<Item = &'a RepoPath>) -> Vec<SharedString> {
    let mut folders = BTreeSet::new();
    for file in files {
        let path = file.as_unix_str();
        for (end, _) in path.match_indices('/') {
            if let Some(folder) = path.get(..end) {
                folders.insert(folder);
            }
        }
    }
    folders
        .into_iter()
        .map(|folder| SharedString::from(folder.to_string()))
        .collect()
}

/// `sets` with `folders` first, without it twice.
fn with_recent_set(mut sets: Vec<Vec<String>>, folders: &[String]) -> Vec<Vec<String>> {
    sets.retain(|set| set != folders);
    sets.insert(0, folders.to_vec());
    sets.truncate(RECENT_SETS);
    sets
}

impl FolderChoice {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputField::new(window, cx, t("Filter folders")));
        let this = cx.entity().downgrade();
        let subscription = filter.read(cx).editor().clone().subscribe(
            Box::new(move |event, _window, cx| {
                if event == ErasedEditorEvent::BufferEdited {
                    this.update(cx, |this, cx| this.apply_filter(cx)).ok();
                }
            }),
            window,
            cx,
        );
        Self {
            enabled: false,
            filter,
            source: None,
            listing: Listing::Loading,
            selected: BTreeSet::new(),
            recent: Vec::new(),
            load: Task::ready(()),
            _subscription: subscription,
        }
    }

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        if let Listing::Loaded(folders) = &mut self.listing {
            folders.filter(&self.filter.read(cx).text(cx));
        }
        cx.notify();
    }

    pub(crate) fn enabled(&self) -> bool {
        self.enabled
    }

    pub(crate) fn set_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.enabled = enabled;
        cx.notify();
    }

    /// The folders to check out, when only some are.
    pub(crate) fn chosen(&self) -> Option<Vec<String>> {
        self.enabled.then(|| {
            self.selected
                .iter()
                .map(|folder| folder.to_string())
                .collect()
        })
    }

    pub(crate) fn set_selected(&mut self, folder: SharedString, on: bool, cx: &mut Context<Self>) {
        if on {
            self.selected.insert(folder);
        } else {
            self.selected.remove(&folder);
        }
        cx.notify();
    }

    /// Lists the folders `repository` has at `revision`, once for each.
    pub(crate) fn list(
        &mut self,
        repository: &Entity<Repository>,
        revision: String,
        cx: &mut Context<Self>,
    ) {
        if !self.enabled {
            return;
        }
        let directory = repository.read(cx).work_directory_abs_path.to_path_buf();
        let source = Source {
            repository: directory.clone(),
            revision: revision.clone(),
        };
        if self.source.as_ref() == Some(&source) {
            return;
        }
        let other_repository = self
            .source
            .as_ref()
            .is_none_or(|previous| previous.repository != directory);
        if other_repository {
            self.selected.clear();
            self.recent.clear();
        }
        self.source = Some(source);
        self.listing = Listing::Loading;

        let files = repository.update(cx, |repository, cx| {
            repository.diff_tree(
                DiffTreeType::Since {
                    base: EMPTY_TREE_OID.into(),
                    head: revision.into(),
                },
                cx,
            )
        });
        let store = KeyValueStore::global(cx);
        let key = recent_key(&directory);
        self.load = cx.spawn(async move |this, cx| {
            let recent = cx
                .background_spawn(async move { store.read_kvp(&key) })
                .await
                .log_err()
                .flatten()
                .and_then(|sets| serde_json::from_str::<Vec<Vec<String>>>(&sets).log_err())
                .unwrap_or_default();
            let listing = match files.await {
                Ok(Ok(tree)) => {
                    cx.background_spawn(async move {
                        Listing::Loaded(Folders::new(tree.entries.keys()))
                    })
                    .await
                }
                Ok(Err(error)) => Listing::Failed(error_text(&error).into()),
                Err(_) => Listing::Failed(t("The repository went away").into()),
            };
            this.update(cx, |this, cx| {
                this.recent = recent;
                this.listing = listing;
                this.apply_filter(cx);
            })
            .ok();
        });
        cx.notify();
    }

    /// Keeps the folders just used, to be offered again.
    pub(crate) fn remember(&mut self, cx: &mut Context<Self>) {
        let (Some(source), Some(folders)) = (&self.source, self.chosen()) else {
            return;
        };
        if folders.is_empty() {
            return;
        }
        self.recent = with_recent_set(std::mem::take(&mut self.recent), &folders);
        let Some(value) = serde_json::to_string(&self.recent).log_err() else {
            return;
        };
        let key = recent_key(&source.repository);
        let store = KeyValueStore::global(cx);
        db::write_and_log(cx, move || async move { store.write_kvp(key, value).await });
    }

    #[cfg(test)]
    pub(crate) fn listed(&self) -> Vec<SharedString> {
        match &self.listing {
            Listing::Loaded(folders) => folders.listed.clone(),
            Listing::Loading | Listing::Failed(_) => Vec::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn recent(&self) -> &[Vec<String>] {
        &self.recent
    }

    fn render_folders(&self, cx: &mut Context<Self>) -> AnyElement {
        let folders = match &self.listing {
            Listing::Loading => return small(t("Reading the folders\u{2026}"), Color::Muted),
            Listing::Failed(reason) => return small(reason.clone(), Color::Error),
            Listing::Loaded(folders) => folders,
        };
        if folders.all.is_empty() {
            return small(t("The repository has no folders"), Color::Muted);
        }
        let more = folders.more;
        let field = FieldColors::resolve(false, cx);

        v_flex()
            .id("sparse-folders")
            .debug_selector(|| "create-worktree-folders".into())
            .w_full()
            .max_h(rems(8.))
            .overflow_y_scroll()
            .p_1()
            .gap_0p5()
            .rounded_md()
            .border_1()
            .border_color(field.border)
            .bg(field.background)
            .children(
                folders
                    .listed
                    .iter()
                    .cloned()
                    .enumerate()
                    .map(|(index, folder)| {
                        let selected = self.selected.contains(&folder);
                        let chosen = folder.clone();
                        div().flex_none().child(
                            Checkbox::new(("sparse-folder", index), selected.into())
                                .label(folder)
                                .on_click(cx.listener(move |this, state: &ToggleState, _, cx| {
                                    let on = *state == ToggleState::Selected;
                                    this.set_selected(chosen.clone(), on, cx);
                                })),
                        )
                    }),
            )
            .when(more > 0, |this| {
                this.child(small(
                    tr!("{more} more \u{2014} filter to find them", more),
                    Color::Muted,
                ))
            })
            .into_any_element()
    }
}

fn small(text: impl Into<SharedString>, color: Color) -> AnyElement {
    Label::new(text.into())
        .size(LabelSize::Small)
        .color(color)
        .into_any_element()
}

impl Render for FolderChoice {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let switch = div()
            .debug_selector(|| "create-worktree-only-folders".into())
            .child(SwitchField::new(
                "only-folders",
                Some(t("Only these folders")),
                None,
                self.enabled,
                cx.listener(|this, state: &ToggleState, _, cx| {
                    this.set_enabled(*state == ToggleState::Selected, cx)
                }),
            ));
        let column = v_flex().w_full().gap_1().child(switch);
        if !self.enabled {
            return column;
        }

        let chosen =
            h_flex()
                .w_full()
                .flex_wrap()
                .gap_1()
                .children(self.selected.iter().enumerate().map(|(index, folder)| {
                    let folder = folder.clone();
                    Button::new(("sparse-chosen", index), folder.clone())
                        .style(ButtonStyle::Filled)
                        .label_size(LabelSize::Small)
                        .end_icon(Icon::new(IconName::Close).size(IconSize::XSmall))
                        .tooltip(Tooltip::text(t("Leave This Folder Out")))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_selected(folder.clone(), false, cx)
                        }))
                }));
        let recent = h_flex()
            .w_full()
            .flex_wrap()
            .gap_1()
            .child(small(t("Used before:"), Color::Muted))
            .children(self.recent.iter().enumerate().map(|(index, set)| {
                let folders = set.clone();
                Button::new(("sparse-recent", index), set.join(", "))
                    .style(ButtonStyle::Outlined)
                    .label_size(LabelSize::Small)
                    .truncate(true)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = folders
                            .iter()
                            .map(|folder| SharedString::from(folder.clone()))
                            .collect();
                        cx.notify();
                    }))
            }));

        column
            .when(!self.recent.is_empty(), |this| this.child(recent))
            .child(self.filter.clone())
            .child(self.render_folders(cx))
            .when(!self.selected.is_empty(), |this| this.child(chosen))
            .child(small(
                if self.selected.is_empty() {
                    t("Choose at least one folder. Files at the root are always checked out")
                } else {
                    t("Files at the root are checked out as well")
                },
                Color::Muted,
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use git::repository::repo_path;

    #[test]
    fn folders_are_every_parent_of_a_file() {
        let files = ["app/src/main.rs", "app/readme", "docs/a", "root"].map(repo_path);
        assert_eq!(folders_of(files.iter()), ["app", "app/src", "docs"]);
        assert!(folders_of(std::iter::empty()).is_empty());
    }

    #[test]
    fn the_filter_ignores_case_and_counts_what_is_not_listed() {
        let files: Vec<_> = (0..LISTED_FOLDERS + 2)
            .map(|index| repo_path(&format!("App{index}/file")))
            .chain([repo_path("docs/a")])
            .collect();
        let mut folders = Folders::new(files.iter());
        folders.filter(" DOCS ");
        assert_eq!(folders.listed, ["docs"]);
        assert_eq!(folders.more, 0);
        folders.filter("app");
        assert_eq!(folders.listed.len(), LISTED_FOLDERS);
        assert_eq!(folders.more, 2);
        folders.filter("nothing");
        assert!(folders.listed.is_empty());
    }

    #[test]
    fn the_newest_set_of_folders_comes_first_once() {
        let set = |names: &[&str]| {
            names
                .iter()
                .map(|name| name.to_string())
                .collect::<Vec<_>>()
        };
        let mut sets = Vec::new();
        for name in ["a", "b", "c", "d", "e", "f", "c"] {
            sets = with_recent_set(sets, &set(&[name]));
        }
        assert_eq!(
            sets,
            [
                set(&["c"]),
                set(&["f"]),
                set(&["e"]),
                set(&["d"]),
                set(&["b"])
            ]
        );
    }
}
