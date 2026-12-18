//! Which open folder an agent tab or a terminal is in, as a device is told: the
//! `worktree_id` and `project` of its summary.
//!
//! A tab or a terminal is first looked for among the folders of its own
//! workspace, so a folder open in two windows is named by the copy in the
//! window the item is in. Within those, and failing that among every folder
//! open, it is the deepest one that holds the directory the agent's CLI or the
//! terminal's shell runs in, by whole path components, the same rule a
//! session's folder is found by. The folders are gathered without reading
//! what each one's settings hide.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    path::Path,
};

use gpui::{App, Context, EntityId, Subscription};
use project::Project;

use crate::session_history::{
    HostToken, MAX_TEXT_CHARS, RootScope, clip, deepest_root_index, every_open_root, wire_id,
};

/// Calls `changed` on the entity whose context this is, on the next turn,
/// whenever a folder opens or closes in any project or a project goes: the
/// folders a place is found among have changed.
pub(crate) fn observe_folder_changes<T: 'static>(
    changed: fn(&mut T, &mut Context<T>),
    cx: &mut Context<T>,
) -> Subscription {
    // Held weakly: the callback lives as long as the app does, and the
    // subscription that would end it is held by that same entity.
    let this = cx.weak_entity();
    cx.observe_new::<Project>(move |_project, _window, cx| {
        // Deferred: a project closing is in the middle of being released.
        let notify = {
            let this = this.clone();
            move |cx: &mut App| {
                let this = this.clone();
                cx.defer(move |cx| {
                    // Gone with its owner, which then has nothing to tell.
                    this.update(cx, |this, cx| changed(this, cx)).ok();
                })
            }
        };
        let on_event = notify.clone();
        cx.subscribe_self(move |_, event: &project::Event, cx| {
            if matches!(
                event,
                project::Event::WorktreeAdded(_) | project::Event::WorktreeRemoved(_)
            ) {
                on_event(cx);
            }
        })
        .detach();
        cx.on_release(move |_, cx| notify(cx)).detach();
    })
}

/// The id a device knows an open folder by: the one `files_list` gives it at
/// the top level, with its host's token in front for a folder on a remote
/// host, as a session entry's `worktree_id` has it.
pub(crate) fn root_wire_id(root: &RootScope) -> String {
    wire_id(
        root.host.as_ref().map(|host| &host.token),
        &root.worktree_id.to_proto().to_string(),
    )
}

/// What a device is told a folder is called.
pub(crate) fn project_label(root: &RootScope) -> String {
    clip(&root.name, MAX_TEXT_CHARS)
}

/// The index of the folder `wire` names. A folder open twice under one id is
/// the same folder, and the first is taken. `None` when no folder has the id,
/// or when two different ones do -- two remote windows on one host each have a
/// server of their own, which numbers its folders from scratch -- since
/// guessing would start something in a folder nobody asked for.
pub(crate) fn root_named(roots: &[RootScope], wire: &str) -> Option<usize> {
    let mut found: Option<usize> = None;
    for (index, root) in roots.iter().enumerate() {
        if root_wire_id(root) != wire {
            continue;
        }
        match found {
            None => found = Some(index),
            Some(first) => {
                let first = &roots[first];
                if first.host_token() != root.host_token() || first.path != root.path {
                    return None;
                }
            }
        }
    }
    found
}

/// A folder as a summary names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Place {
    pub worktree_id: String,
    pub project: String,
}

/// The folders open in a window, gathered once for a batch of summaries.
#[derive(Default)]
pub(crate) struct Places {
    roots: Vec<RootScope>,
    /// The folders of each workspace, which lie next to each other in `roots`.
    by_workspace: HashMap<EntityId, Range<usize>>,
    /// The ids two different folders share, which no summary is given: a
    /// device groups and opens by them, and opening by one is `not_found`.
    ambiguous: HashSet<String>,
}

impl Places {
    pub(crate) fn gather(cx: &App) -> Self {
        Self::of_roots(
            every_open_root(false, cx)
                .into_iter()
                .map(|root| (root.workspace.entity_id(), root.scope)),
        )
    }

    /// The folders of each workspace, a workspace's next to each other.
    pub(crate) fn of_roots(roots: impl IntoIterator<Item = (EntityId, RootScope)>) -> Self {
        let mut places = Self::default();
        let mut first_with: HashMap<String, usize> = HashMap::new();
        for (workspace, root) in roots {
            let index = places.roots.len();
            let wire = root_wire_id(&root);
            match first_with.get(&wire) {
                Some(&first) => {
                    let first = &places.roots[first];
                    if first.host_token() != root.host_token() || first.path != root.path {
                        places.ambiguous.insert(wire);
                    }
                }
                None => {
                    first_with.insert(wire, index);
                }
            }
            places
                .by_workspace
                .entry(workspace)
                .and_modify(|range| range.end = index + 1)
                .or_insert(index..index + 1);
            places.roots.push(root);
        }
        places
    }

    fn place_at(&self, index: usize) -> Option<Place> {
        let root = &self.roots[index];
        let worktree_id = root_wire_id(root);
        if self.ambiguous.contains(&worktree_id) {
            return None;
        }
        Some(Place {
            worktree_id,
            project: project_label(root),
        })
    }

    /// The folder `directory` on `host` is in, preferring one of `workspace`.
    pub(crate) fn of_directory(
        &self,
        workspace: Option<EntityId>,
        host: Option<&HostToken>,
        directory: &Path,
    ) -> Option<Place> {
        let own = workspace.and_then(|workspace| self.by_workspace.get(&workspace));
        if let Some(range) = own
            && let Some(index) = deepest_root_index(&self.roots[range.clone()], host, directory)
        {
            return self.place_at(range.start + index);
        }
        deepest_root_index(&self.roots, host, directory).and_then(|index| self.place_at(index))
    }

    /// Where an item of `workspace` is: the folder the first of `directories`
    /// that is in one is in. When no directory is known, such as for a shell
    /// on a remote host or one whose directory could not be read, the first folder of `workspace`; a known directory
    /// outside every folder is in none. Nothing for a workspace with no folder
    /// a device is told of, such as a collaboration guest's. An item of no
    /// known workspace is looked for among every folder on this machine.
    pub(crate) fn of_item(
        &self,
        workspace: Option<EntityId>,
        directories: impl IntoIterator<Item = impl AsRef<Path>>,
    ) -> Option<Place> {
        let own = match workspace {
            Some(workspace) => Some(self.by_workspace.get(&workspace)?),
            None => None,
        };
        let host = own.and_then(|range| self.roots[range.start].host_token().cloned());
        // A process whose directory could not be read reports an empty one.
        let mut directories = directories
            .into_iter()
            .filter(|directory| !directory.as_ref().as_os_str().is_empty())
            .peekable();
        if directories.peek().is_none() {
            return own.and_then(|range| self.place_at(range.start));
        }
        directories
            .find_map(|directory| self.of_directory(workspace, host.as_ref(), directory.as_ref()))
    }
}
