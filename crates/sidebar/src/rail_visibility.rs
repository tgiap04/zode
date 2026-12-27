//! Which buttons the rail shows, chosen from a menu a right click on the rail
//! opens: every button it can draw, ticked while it is on the rail.

use gpui::{App, Context, DismissEvent, Focusable as _, Pixels, Point, SharedString, Window};
use i18n::{mark, t, translate};
use settings::Settings as _;
use ui::{ContextMenu, IconPosition};
use workspace::WorkspaceSettings;

use crate::Sidebar;

/// The names the settings file knows the fixed buttons by, with what the menu
/// calls them. Panels and agents come and go, so they are listed as they are.
pub(crate) const TOOL_BUTTONS: [(&str, &str); 3] = [
    ("browser", mark("Browser")),
    ("database", mark("Database")),
    ("containers", mark("Containers")),
];
pub(crate) const FOOTER_BUTTONS: [(&str, &str); 2] =
    [("settings", mark("Settings")), ("account", mark("Account"))];

pub(crate) fn rail_button_shown(name: &str, cx: &App) -> bool {
    !WorkspaceSettings::get_global(cx)
        .hidden_rail_buttons
        .iter()
        .any(|hidden| hidden == name)
}

pub(crate) fn panel_button_name(persistent_name: &str) -> String {
    format!("panel:{persistent_name}")
}

pub(crate) fn agent_button_name(agent: &str) -> String {
    format!("agent:{agent}")
}

impl Sidebar {
    /// Every button the rail can draw here, in the order it draws them.
    fn rail_button_choices(&self, window: &mut Window, cx: &App) -> Vec<(String, SharedString)> {
        let mut choices = Vec::new();
        for (name, label) in self.rail_panel_names(window, cx) {
            choices.push((panel_button_name(&name), label));
        }
        choices.extend(
            TOOL_BUTTONS
                .iter()
                .map(|(name, label)| (name.to_string(), SharedString::from(translate(label)))),
        );
        if Self::shows_github_button(cx) {
            choices.push(("github".to_string(), "GitHub".into()));
        }
        if self.shows_issues_button(cx) {
            choices.push(("issues".to_string(), t("Jira and Linear").into()));
        }
        if self.shows_reviews_button(cx) {
            choices.push(("reviews".to_string(), t("Reviews").into()));
        }
        choices.extend(
            agent_ui::agent_marks()
                .map(|(agent, _, label)| (agent_button_name(agent), SharedString::from(label))),
        );
        choices.extend(
            FOOTER_BUTTONS
                .iter()
                .map(|(name, label)| (name.to_string(), SharedString::from(translate(label)))),
        );
        choices
    }

    pub(crate) fn deploy_rail_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let choices = self.rail_button_choices(window, cx);
        let fs = self.multi_workspace.upgrade().map(|multi_workspace| {
            multi_workspace
                .read(cx)
                .workspace()
                .read(cx)
                .app_state()
                .fs
                .clone()
        });
        let panel_open = self.panel_open(cx);
        let menu = ContextMenu::build(window, cx, move |menu, _, cx| {
            // What used to be two buttons in the rail's footer. Dispatched, as the
            // buttons were: showing the panel reaches back into the sidebar.
            let menu = menu
                .entry(
                    if panel_open {
                        t("Hide Project List")
                    } else {
                        t("Show Project List")
                    },
                    Some(Box::new(workspace::ToggleWorkspaceSidebar)),
                    |window, cx| {
                        window.dispatch_action(Box::new(workspace::ToggleWorkspaceSidebar), cx);
                    },
                )
                .entry(
                    t("Open Project"),
                    Some(Box::new(workspace::Open::DEFAULT)),
                    |window, cx| {
                        window.dispatch_action(Box::new(workspace::Open::DEFAULT), cx);
                    },
                )
                .separator();
            choices
                .into_iter()
                .fold(menu.header(t("Show on the Rail")), |menu, (name, label)| {
                    let shown = rail_button_shown(&name, cx);
                    let fs = fs.clone();
                    menu.toggleable_entry(label, shown, IconPosition::Start, None, move |_, cx| {
                        // Read at the click, not when the menu was built.
                        let shown = rail_button_shown(&name, cx);
                        if let Some(fs) = fs.clone() {
                            workspace::set_rail_button_shown(&name, !shown, fs, cx);
                        }
                    })
                })
        });
        window.focus(&menu.focus_handle(cx), cx);
        let subscription = cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, _, cx| {
            this.rail_menu = None;
            cx.notify();
        });
        self.rail_menu = Some((menu, position, subscription));
        cx.notify();
    }
}
