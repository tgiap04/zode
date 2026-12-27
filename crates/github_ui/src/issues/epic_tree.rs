//! The list's issue tree: a parent row shows how many of its sub-issues are
//! done and opens to show them, read from GitHub only when opened.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use github::{
    GithubBackend, GithubError, GithubResult, Issue, MAX_SUB_ISSUE_DEPTH,
    MAX_SUB_ISSUES_PER_PARENT, RepositoryId, SubIssuesSummary,
};
use gpui::{Context, Task};

use crate::github_view::DetailKey;
use crate::issues::issue_list::IssueList;
use crate::issues::paged_reads::read_pages;
use i18n::{t, tr};

/// Pages read for one parent's sub-issues: GitHub allows 100 of them, so a
/// longer chain of pages means the cursor is not leading anywhere.
const MAX_SUB_ISSUE_PAGES: usize = 10;

/// The sub-issues under an opened row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChildrenLoad {
    Loading,
    Loaded(Vec<Issue>),
    Failed(GithubError),
}

/// One row of the list as drawn: an issue and how deep it sits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeRow {
    pub depth: usize,
    pub key: DetailKey,
    pub issue: Issue,
    /// Some of its sub-issues are rows of the list itself, drawn under it.
    pub nests_listed: bool,
}

/// One line of the list as drawn, all of one height: an issue, or what an
/// opened row's sub-issues are doing while they are not shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ListEntry {
    Row(TreeRow),
    Status { depth: usize, text: String },
}

/// The opened rows. Forgotten when the list is read again, so a reload never
/// shows sub-issues from before it.
#[derive(Default)]
pub(crate) struct EpicTree {
    opened: HashMap<DetailKey, ChildrenLoad>,
    /// Rows whose listed sub-issues the user folded away; such a row starts
    /// open.
    folded: HashSet<DetailKey>,
    /// Kept so a read is dropped with its row when the row is closed.
    tasks: HashMap<DetailKey, Task<()>>,
}

/// `2/5 done`, or `None` for an issue without sub-issues.
pub fn progress_label(summary: SubIssuesSummary) -> Option<String> {
    (summary.total > 0).then(|| {
        tr!(
            "{completed}/{total} done",
            completed = summary.completed,
            total = summary.total
        )
    })
}

/// The repository an issue belongs to, read from its page address. A
/// sub-issue may live in another repository of the same owner.
pub fn issue_repository(issue: &Issue) -> Option<RepositoryId> {
    let path = issue.html_url.strip_prefix("https://github.com/")?;
    let mut parts = path.split('/');
    let (owner, name, kind) = (parts.next()?, parts.next()?, parts.next()?);
    if kind != "issues" {
        return None;
    }
    RepositoryId::new(owner, name)
}

/// Every sub-issue of one issue, page after page, up to GitHub's limit.
pub(crate) async fn read_sub_issues(
    backend: Arc<dyn GithubBackend>,
    repository: RepositoryId,
    number: u64,
) -> GithubResult<Vec<Issue>> {
    let read = read_pages(
        MAX_SUB_ISSUE_PAGES,
        MAX_SUB_ISSUES_PER_PARENT as usize,
        |cursor| backend.list_sub_issues(&repository, number, cursor),
    )
    .await?;
    Ok(read.items)
}

impl IssueList {
    /// Opens a parent row, reading its sub-issues the first time, or closes
    /// it.
    pub fn toggle_sub_issues(&mut self, key: DetailKey, cx: &mut Context<Self>) {
        self.rows_changed();
        if self.listed_children().contains_key(&key) {
            if !self.epic_tree.folded.remove(&key) {
                self.epic_tree.folded.insert(key);
            }
            cx.notify();
            return;
        }
        if self.epic_tree.opened.remove(&key).is_some() {
            self.epic_tree.tasks.remove(&key);
            cx.notify();
            return;
        }
        self.epic_tree
            .opened
            .insert(key.clone(), ChildrenLoad::Loading);
        let backend = self.context.backend.clone();
        let task = cx.spawn({
            let key = key.clone();
            async move |this, cx| {
                let read = read_sub_issues(backend, key.repository.clone(), key.number).await;
                this.update(cx, |this, cx| {
                    this.rows_changed();
                    if let Some(load) = this.epic_tree.opened.get_mut(&key) {
                        *load = match read {
                            Ok(sub_issues) => ChildrenLoad::Loaded(sub_issues),
                            Err(error) => ChildrenLoad::Failed(error),
                        };
                    }
                    cx.notify();
                })
                .ok();
            }
        });
        self.epic_tree.tasks.insert(key, task);
        cx.notify();
    }

    pub fn sub_issues_of(&self, key: &DetailKey) -> Option<&ChildrenLoad> {
        self.epic_tree.opened.get(key)
    }

    /// Whether a row shows what is under it.
    pub fn is_open(&self, row: &TreeRow) -> bool {
        if row.nests_listed {
            !self.epic_tree.folded.contains(&row.key)
        } else {
            self.epic_tree.opened.contains_key(&row.key)
        }
    }

    /// The visible rows that are sub-issues of other visible rows, by parent,
    /// in the list's order.
    fn listed_children(&self) -> HashMap<DetailKey, Vec<&Issue>> {
        let rows = self.visible_rows();
        let keys = rows
            .iter()
            .map(|issue| self.row_key(issue))
            .collect::<HashSet<_>>();
        let mut children: HashMap<DetailKey, Vec<&Issue>> = HashMap::new();
        for issue in rows {
            if let Some((repository, number)) = &issue.parent {
                let parent = DetailKey {
                    repository: repository.clone(),
                    number: *number,
                };
                if keys.contains(&parent) && parent != self.row_key(issue) {
                    children.entry(parent).or_default().push(issue);
                }
            }
        }
        children
    }

    pub(crate) fn forget_opened_rows(&mut self) {
        self.epic_tree = EpicTree::default();
        self.rows_changed();
    }

    /// The key a row is found and opened by: its own repository, which for a
    /// sub-issue may not be the list's.
    pub(crate) fn row_key(&self, issue: &Issue) -> DetailKey {
        DetailKey {
            repository: issue_repository(issue).unwrap_or_else(|| self.context.repository.clone()),
            number: issue.number,
        }
    }

    /// The visible rows with the sub-issues of every opened row under it.
    pub fn tree_rows(&self) -> Vec<TreeRow> {
        self.build_entries()
            .into_iter()
            .filter_map(|entry| match entry {
                ListEntry::Row(row) => Some(row),
                ListEntry::Status { .. } => None,
            })
            .collect()
    }

    /// The list as a tree: an issue whose parent is also listed sits under
    /// it rather than at the top.
    pub(crate) fn build_entries(&self) -> Vec<ListEntry> {
        let children = self.listed_children();
        let nested = children
            .values()
            .flatten()
            .map(|issue| issue.node_id.as_str())
            .collect::<HashSet<_>>();
        let mut entries = Vec::new();
        let mut placed = HashSet::new();
        let rows = self.visible_rows();
        for issue in &rows {
            if !nested.contains(issue.node_id.as_str()) {
                self.push_entries(issue, 0, &children, &mut placed, &mut entries);
            }
        }
        // Parents that are sub-issues of each other have no top to hang
        // from; they are listed rather than lost. A row folded away under
        // its parent is not one of them.
        let by_key = rows
            .iter()
            .map(|issue| (self.row_key(issue), *issue))
            .collect::<HashMap<_, _>>();
        let hangs_from_a_top = |issue: &Issue| {
            let mut seen = HashSet::new();
            let mut current = issue;
            while nested.contains(current.node_id.as_str()) {
                if !seen.insert(current.node_id.as_str()) {
                    return false;
                }
                let Some(parent) = current.parent.as_ref().and_then(|(repository, number)| {
                    by_key.get(&DetailKey {
                        repository: repository.clone(),
                        number: *number,
                    })
                }) else {
                    return true;
                };
                current = parent;
            }
            true
        };
        for issue in &rows {
            if !placed.contains(issue.node_id.as_str()) && !hangs_from_a_top(issue) {
                self.push_entries(issue, 0, &children, &mut placed, &mut entries);
            }
        }
        entries
    }

    /// What the list draws, built again only after something it is built
    /// from changed: drawing happens on every frame, and filtering every row
    /// and copying it each time is the cost of a long list.
    pub(crate) fn ensure_rows(&mut self) -> Rc<Vec<ListEntry>> {
        if let Some(entries) = &self.entries {
            return entries.clone();
        }
        let entries = Rc::new(self.build_entries());
        #[cfg(test)]
        {
            self.rebuilds += 1;
        }
        self.entries = Some(entries.clone());
        entries
    }

    fn push_entries<'a>(
        &self,
        issue: &'a Issue,
        depth: usize,
        children: &HashMap<DetailKey, Vec<&'a Issue>>,
        placed: &mut HashSet<&'a str>,
        entries: &mut Vec<ListEntry>,
    ) {
        if !placed.insert(issue.node_id.as_str()) {
            return;
        }
        let key = self.row_key(issue);
        let listed = children.get(&key);
        let row = TreeRow {
            depth,
            key,
            issue: issue.clone(),
            nests_listed: listed.is_some(),
        };
        let open = self.is_open(&row);
        let key = row.key.clone();
        entries.push(ListEntry::Row(row));
        if let Some(listed) = listed {
            if open && depth + 1 < MAX_SUB_ISSUE_DEPTH {
                for child in listed {
                    self.push_entries(child, depth + 1, children, placed, entries);
                }
            }
            return;
        }
        let opened = self.epic_tree.opened.get(&key);
        let text = match opened {
            Some(ChildrenLoad::Loading) => Some(t("Loading sub-issues…").to_string()),
            Some(ChildrenLoad::Failed(error)) => Some(format!("{error:#}")),
            Some(ChildrenLoad::Loaded(_)) | None => None,
        };
        if let Some(text) = text {
            entries.push(ListEntry::Status { depth, text });
        }
        // GitHub stops nesting at this depth; the bound also keeps a cycle
        // in a broken answer from recursing forever.
        if depth + 1 >= MAX_SUB_ISSUE_DEPTH {
            return;
        }
        if let Some(ChildrenLoad::Loaded(sub_issues)) = opened {
            for sub_issue in sub_issues {
                self.push_read_entries(sub_issue, depth + 1, entries);
            }
        }
    }

    /// A sub-issue read from GitHub under an opened row, and what was read
    /// under it in turn.
    fn push_read_entries(&self, issue: &Issue, depth: usize, entries: &mut Vec<ListEntry>) {
        let key = self.row_key(issue);
        let opened = self.epic_tree.opened.get(&key);
        entries.push(ListEntry::Row(TreeRow {
            depth,
            key,
            issue: issue.clone(),
            nests_listed: false,
        }));
        let text = match opened {
            Some(ChildrenLoad::Loading) => Some(t("Loading sub-issues…").to_string()),
            Some(ChildrenLoad::Failed(error)) => Some(format!("{error:#}")),
            Some(ChildrenLoad::Loaded(_)) | None => None,
        };
        if let Some(text) = text {
            entries.push(ListEntry::Status { depth, text });
        }
        if depth + 1 >= MAX_SUB_ISSUE_DEPTH {
            return;
        }
        if let Some(ChildrenLoad::Loaded(sub_issues)) = opened {
            for sub_issue in sub_issues {
                self.push_read_entries(sub_issue, depth + 1, entries);
            }
        }
    }
}
