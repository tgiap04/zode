//! Panels and file views that extensions draw as a tree of plain parts.
//!
//! An extension never touches the window. It is asked for a tree, the tree is
//! checked, and Zode draws it in its own style; what the user does goes back
//! as events, one call at a time, each with a time limit.

mod clean_text;
mod dock_panel;
mod drawn;
mod file_view;
mod links;
mod registry;
mod storage;
mod surface;
mod surface_render;
#[cfg(test)]
mod tests;

use gpui::{App, AppContext as _, actions};
use workspace::Workspace;

use dock_panel::{Bottom, ExtensionPanels, Left, Right, Side};

actions!(
    zode,
    [
        /// Toggles focus on the panels extensions add to the left dock.
        ToggleLeftExtensionPanels,
        /// Toggles focus on the panels extensions add to the right dock.
        ToggleRightExtensionPanels,
        /// Toggles focus on the panels extensions add to the bottom dock.
        ToggleBottomExtensionPanels,
    ]
);

/// Needs the editor and the extension host's proxy to be there already. A file
/// view is asked about a file before the views registered earlier are.
pub fn init(cx: &mut App) {
    registry::init(cx);
    workspace::register_project_item::<file_view::ExtensionFileView>(cx);
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        add_panel::<Left>(workspace, window, cx);
        add_panel::<Right>(workspace, window, cx);
        add_panel::<Bottom>(workspace, window, cx);
        workspace
            .register_action(|workspace, _: &ToggleLeftExtensionPanels, window, cx| {
                workspace.toggle_panel_focus::<ExtensionPanels<Left>>(window, cx);
            })
            .register_action(|workspace, _: &ToggleRightExtensionPanels, window, cx| {
                workspace.toggle_panel_focus::<ExtensionPanels<Right>>(window, cx);
            })
            .register_action(|workspace, _: &ToggleBottomExtensionPanels, window, cx| {
                workspace.toggle_panel_focus::<ExtensionPanels<Bottom>>(window, cx);
            });
    })
    .detach();
}

fn add_panel<S: Side>(
    workspace: &mut Workspace,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<Workspace>,
) {
    let project = workspace.project().downgrade();
    let panel = cx.new(|cx| ExtensionPanels::<S>::new(project, cx));
    workspace.add_panel(panel, window, cx);
}
