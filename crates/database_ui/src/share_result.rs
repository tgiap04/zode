//! Sharing what the result grid shows as a link: what goes into it, and
//! opening the window that makes it.

use std::borrow::Cow;
use std::sync::Arc;

use crate::database_panel::DatabasePanel;
use crate::query::{Page, QueryState};
use crate::row_serializers::every_row;
use chrono::SecondsFormat;
use database::protocol::Cell;
use gpui::{AnyWindowHandle, App, Context, Entity, SharedString, WeakEntity, Window};
use i18n::{t, tr, tr_plural};
use util::ResultExt as _;
use workspace::{MultiWorkspace, Workspace};
use zode_share::{
    MAX_CELL_BYTES, MAX_QUERY_ROWS, QueryColumn, QueryPayload, ShareKind, binary_label,
};
use zode_share_ui::{ShareContent, ShareLinkModal};

/// A cell as the link carries it, borrowed until the payload copies what it
/// keeps. Numbers and JSON keep the driver's text, so that no digit is lost.
fn shared_cell(cell: &Cell) -> Option<Cow<'_, str>> {
    match cell {
        Cell::Null => None,
        Cell::Text { value }
        | Cell::Number { value }
        | Cell::Json { value }
        | Cell::Timestamp { value } => Some(Cow::Borrowed(value)),
        Cell::Bool { value } => Some(Cow::Owned(value.to_string())),
        Cell::Binary { byte_len } => Some(Cow::Owned(binary_label(*byte_len))),
    }
}

/// The selected rows of `page`, or all of it when none are. `None` for a
/// result with no columns, which has nothing to show anybody. `unsaved` says
/// the screen holds changes the rows read from the database do not.
fn shared_content(page: &Page, unsaved: bool) -> Option<ShareContent> {
    if page.result.columns.is_empty() {
        return None;
    }
    let chosen = if page.selection.is_empty() {
        every_row(&page.result)
    } else {
        page.selection.rows()
    };
    let columns: Vec<QueryColumn> = page
        .result
        .columns
        .iter()
        .map(|column| QueryColumn {
            name: column.name.clone(),
            type_name: column.type_name.clone(),
        })
        .collect();

    let total = chosen.len();
    let shared = total.min(MAX_QUERY_ROWS);
    let truncated = page.result.truncated || page.offset > 0 || shared < page.result.rows.len();
    let mut notes: Vec<SharedString> = Vec::new();
    if total > shared {
        notes.push(
            tr!(
                "Only the first {shared} of {total} rows are included.",
                shared,
                total
            )
            .into(),
        );
    } else if truncated {
        notes.push(t("This is part of the result, and the link says so.").into());
    }
    let cut = chosen
        .iter()
        .take(shared)
        .filter_map(|&row| page.result.rows.get(row))
        .flatten()
        .any(|cell| shared_cell(cell).is_some_and(|text| text.len() > MAX_CELL_BYTES));
    if cut {
        notes.push(t("Values longer than 64 KiB are cut, and the link says so.").into());
    }
    if unsaved {
        notes.push(t("Unsaved changes are not included.").into());
    }

    let sql = page.sql.clone();
    let ran_at = page
        .origin
        .ran_at
        .to_rfc3339_opts(SecondsFormat::Millis, true);
    // Copied out now: the grid may show another page before the link is made.
    let payload = QueryPayload::new(
        columns,
        chosen
            .iter()
            .filter_map(|&row| page.result.rows.get(row))
            .map(|row| row.iter().map(shared_cell).collect()),
        ran_at,
        truncated,
    );
    Some(ShareContent {
        kind: ShareKind::Query,
        summary: tr_plural!(shared, "1 row", "{count} rows").into(),
        notes,
        extra: Some(t("Include the SQL statement").into()),
        build: Arc::new(move |include_sql| match &payload {
            Ok(payload) => payload.encode(include_sql.then_some(sql.as_str())),
            Err(refusal) => Err(refusal.clone()),
        }),
    })
}

impl DatabasePanel {
    pub(crate) fn share_result_as_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let QueryState::Done(page) = &self.query else {
            return;
        };
        let unsaved = page.edits.reload_needed || self.has_unsaved_edits(cx);
        let Some(content) = shared_content(page, unsaved) else {
            return;
        };
        let workspace = self.workspace.clone();
        // Opened once every update in progress is over: the panel, its window
        // and perhaps the workspace are borrowed until then.
        window.defer(cx, move |_, cx| {
            cx.defer(move |cx| {
                in_the_workspaces_window(workspace, cx, move |workspace, window, cx| {
                    ShareLinkModal::open(workspace, content, window, cx)
                })
            });
        });
    }
}

/// The window `workspace` is drawn in.
fn window_of(workspace: &Entity<Workspace>, cx: &App) -> Option<AnyWindowHandle> {
    workspace
        .read(cx)
        .app_state()
        .workspace_store
        .read(cx)
        .workspaces_with_windows()
        .find(|(_, other)| other.entity_id() == workspace.entity_id())
        .map(|(window, _)| window)
}

/// Opens a dialog of the workspace from a panel drawn in `window`. When the
/// database has a window of its own, the workspace's is brought forward: a
/// dialog is drawn there, and keys given to it in any other window are lost.
pub(crate) fn open_workspace_dialog(
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
    open: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) {
    let elsewhere = workspace
        .upgrade()
        .and_then(|workspace| window_of(&workspace, cx))
        .is_some_and(|drawn_in| drawn_in != window.window_handle());
    if elsewhere {
        window.defer(cx, move |_, cx| {
            cx.defer(move |cx| in_the_workspaces_window(workspace, cx, open));
        });
        return;
    }
    workspace
        .update(cx, |workspace, cx| open(workspace, window, cx))
        .log_err();
}

/// Runs `open` with the workspace's own window in front, which is not the one
/// the panel is in when the database has a window of its own, and which stays
/// when that one closes.
fn in_the_workspaces_window(
    workspace: WeakEntity<Workspace>,
    cx: &mut App,
    open: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>),
) {
    let Some(workspace) = workspace.upgrade() else {
        log::warn!("no dialog was opened: the workspace of this database view is gone");
        return;
    };
    let Some(window) = window_of(&workspace, cx) else {
        log::warn!("no dialog was opened: the workspace of this database view has no window");
        return;
    };
    window
        .update(cx, |_, window, cx| {
            // Its window may be showing another project just now.
            if let Some(Some(multi_workspace)) = window.root::<MultiWorkspace>() {
                multi_workspace.update(cx, |multi_workspace, cx| {
                    multi_workspace.activate(workspace.clone(), None, window, cx)
                });
            }
            window.activate_window();
            workspace.update(cx, |workspace, cx| open(workspace, window, cx));
        })
        .log_err();
}

#[cfg(test)]
mod tests {
    use super::*;
    use database::protocol::ResultSet;

    fn page(rows: usize, offset: u64, more: bool) -> Page {
        Page {
            result: ResultSet {
                columns: vec![database::protocol::ResultColumn {
                    name: "id".into(),
                    type_name: "int".into(),
                }],
                rows: (0..rows)
                    .map(|row| {
                        vec![database::protocol::Cell::Number {
                            value: row.to_string(),
                        }]
                    })
                    .collect(),
                truncated: more,
                elapsed_ms: 0,
            },
            sql: "select id from t".into(),
            offset,
            limit: 200,
            selected_row: None,
            selection: Default::default(),
            browse: None,
            connection: None,
            origin: Default::default(),
            kind: crate::safe_mode::StatementKind::Read,
            edits: Default::default(),
        }
    }

    fn built(content: &ShareContent) -> serde_json::Value {
        let text = (content.build)(false).expect("builds");
        serde_json::from_slice(&text).expect("JSON")
    }

    #[test]
    fn a_whole_result_is_shared_whole_and_not_called_part() {
        let content = shared_content(&page(2, 0, false), false).expect("has rows");
        assert!(content.summary.contains('2'), "{}", content.summary);
        assert!(content.notes.is_empty(), "{:?}", content.notes);
        assert_eq!(built(&content)["truncated"], false);
    }

    #[test]
    fn a_later_page_or_one_with_more_after_it_is_called_part() {
        for (offset, more) in [(200, false), (0, true)] {
            let content = shared_content(&page(2, offset, more), false).expect("has rows");
            assert_eq!(content.notes.len(), 1, "offset {offset}, more {more}");
            assert_eq!(built(&content)["truncated"], true);
        }
    }

    #[test]
    fn a_page_past_the_cap_is_cut_and_says_so() {
        let content = shared_content(&page(10_001, 0, false), false).expect("has rows");
        assert!(content.summary.contains("10000"), "{}", content.summary);
        let note = content.notes.first().expect("says it was cut");
        assert!(note.contains("10000") && note.contains("10001"), "{note}");
        let json = built(&content);
        assert_eq!(json["rows"].as_array().map(Vec::len), Some(10_000));
        assert_eq!(json["truncated"], true);
    }

    #[test]
    fn a_cell_that_will_be_cut_is_said_to_be() {
        let text = |length: usize| Cell::Text {
            value: "a".repeat(length),
        };
        let most = zode_share::MAX_CELL_BYTES;
        let mut page = page(2, 0, false);
        page.result.rows = vec![vec![text(most)], vec![text(most + 1)]];
        let content = shared_content(&page, false).expect("has rows");
        assert_eq!(content.notes.len(), 1, "{:?}", content.notes);
        assert!(content.notes[0].contains("64 KiB"), "{:?}", content.notes);

        // Only what goes into the link counts.
        page.selection.select_only(0);
        let content = shared_content(&page, false).expect("has rows");
        assert!(
            !content.notes.iter().any(|note| note.contains("64 KiB")),
            "{:?}",
            content.notes
        );
    }

    #[test]
    fn a_statement_with_no_columns_has_nothing_to_share() {
        let mut page = page(0, 0, false);
        page.result.columns.clear();
        assert!(shared_content(&page, false).is_none());
    }

    #[test]
    fn a_page_too_large_for_a_link_is_refused_before_anything_is_encrypted() {
        let mut page = page(500, 0, false);
        page.result.rows = vec![
            vec![Cell::Text {
                value: "a".repeat(zode_share::MAX_CELL_BYTES),
            }];
            500
        ];
        let content = shared_content(&page, false).expect("has rows");
        assert_eq!(
            (content.build)(false).err(),
            Some(zode_share::ShareError::ServiceSizeLimit)
        );
    }
}
