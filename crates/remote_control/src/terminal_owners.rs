//! Which workspace each terminal on screen belongs to, so a terminal's folder
//! is looked for first among its own workspace's.

use std::collections::HashMap;

use agent_ui::AgentView;
use gpui::{App, EntityId};
use terminal_view::{TerminalView, terminal_panel::TerminalPanel};
use workspace::MultiWorkspace;

/// The workspace each terminal on screen is in, by the terminal's entity id:
/// those of its terminal panel, of its centre panes, and of its agent tabs.
pub(crate) fn terminal_workspaces(cx: &App) -> HashMap<EntityId, EntityId> {
    let mut owners = HashMap::new();
    for handle in cx.windows() {
        let Some(window) = handle.downcast::<MultiWorkspace>() else {
            continue;
        };
        let Ok(multi_workspace) = window.read(cx) else {
            continue;
        };
        for workspace in multi_workspace.workspaces() {
            let workspace_id = workspace.entity_id();
            let workspace = workspace.read(cx);
            let in_panel = workspace
                .panel::<TerminalPanel>(cx)
                .into_iter()
                .flat_map(|panel| {
                    panel
                        .read(cx)
                        .panes()
                        .into_iter()
                        .flat_map(|pane| pane.read(cx).items_of_type::<TerminalView>())
                        .collect::<Vec<_>>()
                });
            let views = in_panel
                .chain(workspace.items_of_type::<TerminalView>(cx))
                .chain(
                    workspace
                        .items_of_type::<AgentView>(cx)
                        .filter_map(|tab| tab.read(cx).terminal().cloned()),
                );
            for view in views {
                owners.insert(view.read(cx).terminal().entity_id(), workspace_id);
            }
        }
    }
    owners
}
