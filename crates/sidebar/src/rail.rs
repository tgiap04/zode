use crate::{
    Sidebar,
    rail_item::{RAIL_ITEM_SIZE, RAIL_ITEM_SIZE_PX},
    rail_visibility::{FOOTER_BUTTONS, rail_button_shown},
};
use gpui::{AnyElement, App, Context, Window, px};
use i18n::t;
use ui::{Tooltip, prelude::*};
use workspace::pane_group::SURFACE_ROUNDING;

/// Width of the always-visible project rail, its right border included.
pub const RAIL_WIDTH: Pixels = px(56.0);

/// What is left of the rail once its right border is taken off: the width the
/// rows and blocks inside it share, and the line their contents centre on.
pub(crate) const RAIL_INNER_WIDTH: Pixels = px(55.0);

/// A panel or tool button: a square of this edge, in pixels, whatever the UI
/// font size, because the column it stands in is fixed in pixels too.
pub(crate) const RAIL_BUTTON_SIZE: f32 = 38.0;
const RAIL_BUTTON_RADIUS: f32 = 10.0;
const RAIL_ICON_SIZE: f32 = 18.0;

/// Between the buttons of a block, and below the last one.
pub(crate) const RAIL_ICON_GAP: Pixels = px(8.0);

/// Above the first project and below the last footer button.
pub(crate) const RAIL_EDGE_PADDING: Pixels = px(10.0);

/// The project list never gives up more than this to the buttons under it: three
/// tiles and the air above them. On a short window the buttons scroll instead of
/// the list collapsing to nothing.
const RAIL_PROJECT_LIST_MIN_HEIGHT: f32 = 3.0 * RAIL_ITEM_SIZE_PX + 10.0;

const RAIL_SEPARATOR_WIDTH: f32 = 24.0;
const RAIL_SEPARATOR_MARGIN: f32 = 6.0;

/// The active-button marker: a tab on the rail's own edge, 3 wide, so it reads as
/// belonging to the rail rather than to the button it points at.
pub(crate) const MARKER_WIDTH: f32 = 3.0;
const BUTTON_MARKER_HEIGHT: f32 = 16.0;
const BUTTON_MARKER_TOP: f32 = 10.0;

pub(crate) const BUTTON_MARKER_SELECTOR: &str = "project-rail-button-marker";

/// How far left of the button's padding box the rail's inner edge lies: half of
/// the air around a centred button, plus the button's own one-pixel border.
fn button_marker_left() -> f32 {
    -((RAIL_INNER_WIDTH.as_f32() - RAIL_BUTTON_SIZE) / 2.0 + 1.0)
}

/// The marker's right corners are rounded and its left ones flush with the rail.
pub(crate) fn edge_marker(
    width: f32,
    height: f32,
    top: f32,
    left: f32,
    colour: gpui::Hsla,
) -> gpui::Div {
    div()
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(width))
        .h(px(height))
        .rounded_r(px(3.0))
        .bg(colour)
}

/// Every glyph in the column is drawn by this, so they cannot drift apart.
///
/// Resting, a button is bare with its icon muted; selected, it is raised with
/// the control border, its icon at full strength, and a marker on the rail's
/// edge. The border is reserved at rest so selecting one moves nothing.
pub(crate) fn rail_button(id: impl Into<ElementId>, icon: IconName) -> IconButton {
    IconButton::new(id, icon)
        .fixed_size(px(RAIL_BUTTON_SIZE), px(RAIL_BUTTON_RADIUS))
        .icon_size(IconSize::Custom(rems_from_px(RAIL_ICON_SIZE)))
        .icon_color(Color::Muted)
        .selected_style(ButtonStyle::Selected)
        .selected_marker(|cx| {
            edge_marker(
                MARKER_WIDTH,
                BUTTON_MARKER_HEIGHT,
                BUTTON_MARKER_TOP,
                button_marker_left(),
                cx.theme().colors().text_muted,
            )
            .debug_selector(|| BUTTON_MARKER_SELECTOR.into())
            .into_any_element()
        })
}

/// A group of rail buttons under a 24px rule, centred, with the design's air
/// around the rule.
pub(crate) fn rail_block<T: IntoElement>(buttons: Vec<T>, cx: &App) -> AnyElement {
    v_flex()
        .flex_shrink_0()
        .items_center()
        .gap(RAIL_ICON_GAP)
        .pb(RAIL_ICON_GAP)
        .child(rail_separator(cx))
        .children(buttons)
        .into_any_element()
}

pub(crate) fn rail_separator(cx: &App) -> AnyElement {
    div()
        .w(px(RAIL_SEPARATOR_WIDTH))
        .h(px(1.0))
        .my(px(RAIL_SEPARATOR_MARGIN))
        .flex_none()
        .bg(cx.theme().colors().border)
        .into_any_element()
}

impl Sidebar {
    /// Whether the wide panel is showing. Owned by `MultiWorkspace` rather
    /// than this entity, because the toggle action and its keybinding are
    /// registered there.
    pub(crate) fn panel_open(&self, cx: &App) -> bool {
        self.multi_workspace
            .upgrade()
            .is_some_and(|multi_workspace| multi_workspace.read(cx).sidebar_open())
    }

    /// The always-visible project switcher. Unlike the panel, this is not
    /// gated on `MultiWorkspace::sidebar_open` -- it is the primary way to
    /// switch projects, and the panel (with its filter input and project
    /// names) is the secondary, on-demand view over the same data.
    pub(crate) fn render_rail(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // One group under one rule: the panels, the tools that open as tabs, and the
        // single Agents button.
        let mut group_buttons = self.render_rail_panels(window, cx);
        group_buttons.extend(self.render_rail_tools(window, cx));
        group_buttons.extend(self.render_rail_agents(cx));
        let group = (!group_buttons.is_empty()).then(|| rail_block(group_buttons, cx));
        let footer_draws_rule = group.is_none();
        // Copied out: `colors()` borrows `cx`, and the listeners below need it
        // mutably.
        let accent = ui::brand_accent(cx);
        let colors = cx.theme().colors().clone();
        let entries = self.contents.rail_entries.clone();

        v_flex()
            .id("project-rail")
            .debug_selector(|| "project-rail".into())
            // The rail catches every drop that lands on it, so a project
            // released on the footer or the agents block is simply not a
            // placement rather than a trip to a new window. Without a handler
            // here the window root would take it and ask to move the project out
            // -- "not on a row" is not the same question as "off the rail".
            .on_drop(
                cx.listener(|this, _dragged: &workspace::DraggedProject, _window, cx| {
                    this.set_drop_gap(None, cx);
                }),
            )
            // Squares and agent buttons keep their own menus: they stop the
            // click before it reaches here.
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    this.deploy_rail_menu(event.position, window, cx);
                }),
            )
            .h_full()
            .w(RAIL_WIDTH)
            .flex_shrink_0()
            .bg(colors.title_bar_background)
            // A rule across the top, so the rail starts on the same line the
            // panels beside it do rather than running up into the title bar.
            .border_t_1()
            // The separator belongs on the edge facing the rest of the window,
            // which flips with the column. Drawn on the fixed right it would sit
            // against the window frame on a right-docked rail and leave the seam
            // that matters -- rail against panel -- with nothing on it.
            //
            // The corner rounds on that same inward edge, and only there: the
            // outward edge is flush against the window frame, where a radius
            // would open a notch onto the frame rather than a seam. Same radius
            // as the docks, which the rail now stands beside as a card of the
            // same layout.
            .border_r_1()
            .rounded_tr(SURFACE_ROUNDING)
            .border_color(colors.border)
            .child(
                v_flex()
                    .id("project-rail-items")
                    .pt(RAIL_EDGE_PADDING)
                    .debug_selector(|| "project-rail-items".into())
                    .flex_1()
                    .min_h(px(RAIL_PROJECT_LIST_MIN_HEIGHT))
                    .overflow_y_scroll()
                    // Only ever *clears*, and never claims a gap. Handlers here
                    // fire in an order that put this one after the rows -- it was
                    // overwriting a row's answer with its own -- so the rule is
                    // that every element claims only while the pointer is inside
                    // its own bounds, and those bounds do not overlap. Then the
                    // order stops mattering.
                    .on_drag_move(cx.listener(
                        |this,
                         event: &gpui::DragMoveEvent<workspace::DraggedProject>,
                         _window,
                         cx| {
                            if !event.bounds.contains(&event.event.position) {
                                this.set_drop_gap(None, cx);
                            }
                        },
                    ))
                    .on_drop(cx.listener(
                        |this, dragged: &workspace::DraggedProject, _window, cx| {
                            let Some(gap) = this.drop_gap else {
                                return;
                            };
                            let key = dragged.key.clone();
                            this.drop_project_at_gap(&key, gap, cx);
                        },
                    ))
                    .children(entries.iter().enumerate().flat_map(|(ix, entry)| {
                        // The line stands in the gap the project would land in,
                        // which is a place between rows rather than a row.
                        let indicator = (self.drop_gap == Some(ix)).then(|| drop_indicator(accent));
                        indicator
                            .into_iter()
                            .chain(std::iter::once(self.render_rail_item(ix, entry, cx)))
                    }))
                    .children(
                        (self.drop_gap == Some(entries.len())).then(|| drop_indicator(accent)),
                    )
                    // Last in the list rather than on the footer, which holds only
                    // what stays put whatever the projects are.
                    .child(
                        div()
                            .w_full()
                            .flex_none()
                            .flex()
                            .justify_center()
                            .on_drag_move(cx.listener(claim_end_of_list(entries.len())))
                            .child(self.render_rail_open_project()),
                    )
                    // The empty space under the last row, as an element of its
                    // own so it can claim the end of the list without overlapping
                    // any row.
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .on_drag_move(cx.listener(claim_end_of_list(entries.len()))),
                    ),
            )
            // The buttons between the project list and the footer scroll as a
            // group once they no longer fit.
            //
            // They used to be `flex_shrink_0` siblings of the footer, which on a
            // short window meant the scrolling project list collapsed to nothing
            // and then the *footer* was cut off -- taking Settings with it, the
            // button a person needs most when the rail has run out of room.
            // Nothing changes on a window tall enough to hold them: a scroll
            // container with room to spare draws no scrollbar and takes no space.
            .child(
                v_flex()
                    .id("project-rail-blocks")
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(group),
            )
            .children(self.render_rail_footer(footer_draws_rule, cx))
            .children(self.rail_menu.as_ref().map(|(menu, position, _)| {
                gpui::deferred(
                    gpui::anchored()
                        .position(*position)
                        .anchor(gpui::Anchor::TopLeft)
                        .child(menu.clone()),
                )
                .with_priority(1)
            }))
            .into_any_element()
    }

    /// The buttons for the tools that open as editor tabs.
    ///
    /// They open a tab of their own the way the agent button after them does, and
    /// the person who asked for the container button asked for it here, beside
    /// the database. None is a panel of the tool dock, so `render_rail_panels`
    /// would never draw them.
    fn render_rail_tools(&self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut buttons = Vec::new();
        if rail_button_shown("browser", cx) {
            buttons.push(self.render_rail_browser(window, cx));
        }
        if rail_button_shown("database", cx) {
            buttons.push(self.render_rail_database(window, cx));
        }
        if rail_button_shown("containers", cx) {
            buttons.push(self.render_rail_container(window, cx));
        }
        if Self::shows_github_button(cx) && rail_button_shown("github", cx) {
            buttons.push(self.render_rail_github(window, cx));
        }
        if self.shows_issues_button(cx) && rail_button_shown("issues", cx) {
            buttons.push(self.render_rail_issues(cx));
        }
        if self.shows_reviews_button(cx) && rail_button_shown("reviews", cx) {
            buttons.push(self.render_rail_reviews(cx));
        }
        buttons
    }

    /// Settings and the account, pinned under the buttons above them so they stay
    /// in reach however short the window is.
    ///
    /// The wide project panel's toggle and Open Project are not here: Open
    /// Project ends the project list, and the toggle is in the menu a right click
    /// on the rail opens. With both buttons taken off the rail the footer is not
    /// drawn at all, so no empty strip is left under the blocks above it.
    ///
    /// `with_rule` is for a rail whose button group is empty, which would
    /// otherwise leave these two with no rule above them.
    fn render_rail_footer(&self, with_rule: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        if FOOTER_BUTTONS
            .iter()
            .all(|(name, _)| !rail_button_shown(name, cx))
        {
            return None;
        }
        Some(
            v_flex()
                .flex_shrink_0()
                .items_center()
                .gap(RAIL_ICON_GAP)
                .pb(RAIL_EDGE_PADDING)
                .debug_selector(|| "project-rail-footer".into())
                .when(with_rule, |footer| footer.child(rail_separator(cx)))
                .when(rail_button_shown("settings", cx), |footer| {
                    footer.child(
                        // `OpenSettings` is the settings *window*; `OpenSettingsFile` is
                        // settings.json as a tab. Worth checking twice, because
                        // `OpenSettingsFile` claims the string "zed_actions::OpenSettings"
                        // as a deprecated alias -- so that old spelling now resolves to
                        // the JSON file, and a keymap copied from anywhere older wires
                        // the wrong one of the two.
                        rail_button("project-rail-open-settings", IconName::Settings)
                            .tooltip(move |_window, cx| {
                                Tooltip::for_action(
                                    t("Open Settings"),
                                    &zode_actions::OpenSettings,
                                    cx,
                                )
                            })
                            // Dispatched rather than called: `on_click` hands out `&mut App`,
                            // so there is no `Sidebar` borrow here to be reentrant with.
                            // This crate simply has no `settings_ui` dependency to call
                            // into, and going through the action keeps the button on the
                            // same path as the command palette and any keybinding.
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(zode_actions::OpenSettings), cx);
                            }),
                    )
                })
                // Last, below the settings gear: every activity bar that has an
                // account puts it at the bottom, and a user looking for it looks
                // there first.
                .when(rail_button_shown("account", cx), |footer| {
                    footer.child(self.render_rail_account(cx))
                })
                .into_any_element(),
        )
    }

    /// The row that ends the project list: the one place a person looks for a way
    /// to add a project once the rail no longer has a button for it.
    fn render_rail_open_project(&self) -> AnyElement {
        div()
            .h(RAIL_ITEM_SIZE)
            .w(RAIL_INNER_WIDTH)
            .flex()
            .items_center()
            .justify_center()
            .child(
                rail_button("project-rail-open-project", IconName::Plus)
                    .tooltip(move |_window, cx| {
                        Tooltip::for_action(t("Open Project"), &workspace::Open::DEFAULT, cx)
                    })
                    // Dispatched, as the buttons beside it are: opening a project
                    // reaches back into the workspace.
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(workspace::Open::DEFAULT), cx);
                    }),
            )
            .into_any_element()
    }
}

/// A drag over this element's bounds means "after the last project", the one
/// answer a row index cannot give.
fn claim_end_of_list(
    count: usize,
) -> impl Fn(
    &mut Sidebar,
    &gpui::DragMoveEvent<workspace::DraggedProject>,
    &mut Window,
    &mut Context<Sidebar>,
) + 'static {
    move |this, event, _window, cx| {
        if event.bounds.contains(&event.event.position) {
            this.set_drop_gap(Some(count), cx);
        }
    }
}

/// The line that says where a dragged project will land.
fn drop_indicator(colour: gpui::Hsla) -> AnyElement {
    div()
        .w_full()
        .h(px(2.0))
        .flex_shrink_0()
        .bg(colour)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use crate::rail_test_support::{TwoProjects, two_projects};
    use gpui::TestAppContext;

    /// The marker sits on the rail's inner edge: half the air around a centred button and
    /// the button's own border to the left of it.
    #[test]
    fn the_button_marker_reaches_the_rails_inner_edge() {
        assert_eq!(super::button_marker_left(), -9.5);
    }

    /// Every glyph in the column is one size, whichever block draws it. A
    /// button drawn by hand with its own `IconButton::new` would leave the
    /// default-sized box among the 38px ones, and nothing but a measurement notices.
    #[gpui::test]
    async fn every_rail_glyph_button_is_the_design_square(cx: &mut TestAppContext) {
        let (TwoProjects { .. }, cx) = two_projects(cx).await;
        let large = gpui::px(super::RAIL_BUTTON_SIZE);

        for selector in [
            "ICON-Plus",
            "ICON-Settings",
            "ICON-Database",
            "ICON-Docker",
            "ICON-Sparkle",
        ] {
            let bounds = cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} must be drawn on the rail"));
            assert_eq!(bounds.size.height, large, "{selector} height");
            assert_eq!(bounds.size.width, large, "{selector} width");
        }
    }

    /// A right click on the rail lists its buttons, each ticked while shown;
    /// unticking one takes it off the rail, ticking it brings it back.
    #[gpui::test]
    async fn a_right_click_on_the_rail_hides_and_shows_its_buttons(cx: &mut TestAppContext) {
        use gpui::{Modifiers, MouseButton, point, px};
        let (TwoProjects { sidebar, .. }, cx) = two_projects(cx).await;
        assert!(
            cx.debug_bounds("ICON-Public").is_some(),
            "the browser button starts shown"
        );

        // The empty space under the project squares.
        let list = cx
            .debug_bounds("project-rail-items")
            .expect("the list is drawn");
        let empty = point(list.center().x, list.bottom() - px(8.));
        cx.simulate_mouse_down(empty, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(empty, MouseButton::Right, Modifiers::none());
        crate::rail_test_support::redraw(cx);

        let menu = sidebar
            .read_with(cx, |sidebar, _| {
                sidebar.rail_menu.as_ref().map(|(menu, _, _)| menu.clone())
            })
            .expect("the menu opens");
        menu.read_with(cx, |menu, _| {
            let labels = menu.entry_labels();
            for expected in ["Browser", "Database", "Containers", "Settings", "Account"] {
                assert!(
                    labels.iter().any(|label| label == expected),
                    "{expected} in {labels:?}"
                );
            }
            assert_eq!(menu.entry_toggled("Browser"), Some(true));
        });

        cx.update(|window, cx| {
            assert!(ui::ContextMenu::activate_entry(
                &menu, "Browser", window, cx
            ));
        });
        crate::rail_test_support::redraw(cx);
        assert!(
            cx.debug_bounds("ICON-Public").is_none(),
            "unticked, it leaves the rail"
        );
        assert!(cx.update(|_, cx| {
            <workspace::WorkspaceSettings as settings::Settings>::get_global(cx)
                .hidden_rail_buttons
                .iter()
                .any(|name| name == "browser")
        }));

        cx.update(|window, cx| {
            assert!(ui::ContextMenu::activate_entry(
                &menu, "Browser", window, cx
            ));
        });
        crate::rail_test_support::redraw(cx);
        assert!(
            cx.debug_bounds("ICON-Public").is_some(),
            "ticked again, it is back"
        );

        // A project square keeps its own menu.
        sidebar.update(cx, |sidebar, _| sidebar.rail_menu = None);
        let square = cx
            .debug_bounds("project-rail-item:0")
            .expect("a square is drawn");
        cx.simulate_mouse_down(square.center(), MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(square.center(), MouseButton::Right, Modifiers::none());
        crate::rail_test_support::redraw(cx);
        assert!(
            sidebar.read_with(cx, |sidebar, _| sidebar.rail_menu.is_none()),
            "a right click on a project square is that project's menu"
        );
    }

    fn hide_rail_buttons(
        project: &gpui::Entity<project::Project>,
        names: &[&str],
        cx: &mut gpui::VisualTestContext,
    ) {
        let fs = project.read_with(cx, |project, _| project.fs().clone());
        cx.update(|_, cx| {
            for name in names {
                workspace::set_rail_button_shown(name, false, fs.clone(), cx);
            }
        });
        crate::rail_test_support::redraw(cx);
    }

    /// A block with every button taken off draws nothing, not an empty rule.
    #[gpui::test]
    async fn hiding_every_tool_button_removes_the_tool_block(cx: &mut TestAppContext) {
        let (TwoProjects { project_a, .. }, cx) = two_projects(cx).await;
        assert!(cx.debug_bounds("ICON-Database").is_some());
        hide_rail_buttons(
            &project_a,
            &["browser", "database", "containers", "github"],
            cx,
        );
        for selector in ["ICON-Public", "ICON-Database", "ICON-Docker"] {
            assert!(cx.debug_bounds(selector).is_none(), "{selector} is gone");
        }
        assert!(
            cx.debug_bounds("ICON-Sparkle").is_some(),
            "the Agents button is not one of the tools and stays"
        );
    }

    #[gpui::test]
    async fn hiding_every_footer_button_removes_the_footer(cx: &mut TestAppContext) {
        let (TwoProjects { project_a, .. }, cx) = two_projects(cx).await;
        assert!(cx.debug_bounds("project-rail-footer").is_some());
        hide_rail_buttons(&project_a, &["settings"], cx);
        assert!(
            cx.debug_bounds("project-rail-footer").is_some(),
            "the account button still holds the footer up"
        );
        hide_rail_buttons(&project_a, &["account"], cx);
        assert!(
            cx.debug_bounds("project-rail-footer").is_none(),
            "no empty strip is left behind"
        );
    }

    /// Panels are hidden under a `panel:` name, apart from the fixed buttons.
    #[gpui::test]
    async fn a_panel_name_hides_only_its_own_button(cx: &mut TestAppContext) {
        let (TwoProjects { project_a, .. }, cx) = two_projects(cx).await;
        hide_rail_buttons(
            &project_a,
            &[&crate::rail_visibility::panel_button_name("Outline Panel")],
            cx,
        );
        cx.update(|_, cx| {
            use crate::rail_visibility::{panel_button_name, rail_button_shown};
            assert!(!rail_button_shown(&panel_button_name("Outline Panel"), cx));
            assert!(rail_button_shown(&panel_button_name("Git Panel"), cx));
            assert!(rail_button_shown("browser", cx));
        });
    }

    /// One glyph per meaning: the database tool is `Database` here and in every
    /// other surface that names it, not the `DatabaseZap` variant.
    #[gpui::test]
    async fn the_database_button_wears_the_database_glyph(cx: &mut TestAppContext) {
        let (TwoProjects { .. }, cx) = two_projects(cx).await;
        assert!(cx.debug_bounds("ICON-Database").is_some());
        assert!(cx.debug_bounds("ICON-DatabaseZap").is_none());
    }

    /// The five agents are one button: the others are in its menu, not on the rail.
    #[gpui::test]
    async fn the_rail_draws_one_agent_button(cx: &mut TestAppContext) {
        let (TwoProjects { .. }, cx) = two_projects(cx).await;
        assert!(cx.debug_bounds("ICON-Sparkle").is_some());
        for selector in [
            "ICON-AiClaude",
            "ICON-AiOpenAi",
            "ICON-AiAntigravity",
            "ICON-AiCopilot",
            "ICON-AiOpencode",
        ] {
            assert!(
                cx.debug_bounds(selector).is_none(),
                "{selector} is not a button of its own"
            );
        }
    }

    /// One group under one rule, then Settings and Account straight under it: the
    /// footer's first button is the footer's own top, with no rule of its own above.
    #[gpui::test]
    async fn the_footer_carries_no_rule_of_its_own(cx: &mut TestAppContext) {
        let (TwoProjects { .. }, cx) = two_projects(cx).await;
        let footer = cx
            .debug_bounds("project-rail-footer")
            .expect("the footer is drawn");
        let settings = cx.debug_bounds("ICON-Settings").expect("Settings is drawn");
        assert_eq!(settings.origin.y, footer.origin.y);
    }

    /// On a window too short for every button the buttons scroll and the list of
    /// projects keeps its three tiles.
    #[gpui::test]
    async fn a_short_window_keeps_three_project_tiles(cx: &mut TestAppContext) {
        let (TwoProjects { .. }, cx) = two_projects(cx).await;
        cx.simulate_resize(gpui::size(gpui::px(900.), gpui::px(420.)));
        crate::rail_test_support::redraw(cx);

        let list = cx
            .debug_bounds("project-rail-items")
            .expect("the list is drawn");
        assert!(
            list.size.height.as_f32() >= 3. * super::RAIL_ITEM_SIZE_PX + 10.,
            "the list kept {:?}",
            list.size.height
        );
    }

    /// Open Project ends the list of projects instead of standing in the footer.
    #[gpui::test]
    async fn open_project_is_the_last_row_of_the_project_list(cx: &mut TestAppContext) {
        let (TwoProjects { .. }, cx) = two_projects(cx).await;
        let list = cx
            .debug_bounds("project-rail-items")
            .expect("the list is drawn");
        let last_project = cx
            .debug_bounds("project-rail-item:1")
            .expect("both projects are on the rail");
        let open = cx.debug_bounds("ICON-Plus").expect("Open Project is drawn");
        let footer = cx
            .debug_bounds("project-rail-footer")
            .expect("the footer is drawn");
        assert!(list.contains(&open.center()), "inside the list");
        assert!(open.origin.y >= last_project.bottom(), "after the projects");
        assert!(open.bottom() <= footer.origin.y, "and not in the footer");
        assert!(
            cx.debug_bounds("ICON-Menu").is_none(),
            "the project-list toggle is no longer a button"
        );
    }

    /// The toggle for the wide project panel and Open Project moved into the menu
    /// a right click on the rail opens.
    #[gpui::test]
    async fn the_rail_menu_carries_the_project_list_toggle_and_open_project(
        cx: &mut TestAppContext,
    ) {
        use gpui::{Modifiers, MouseButton, point, px};
        let (
            TwoProjects {
                sidebar,
                multi_workspace,
                ..
            },
            cx,
        ) = two_projects(cx).await;
        let list = cx
            .debug_bounds("project-rail-items")
            .expect("the list is drawn");
        let empty = point(list.center().x, list.bottom() - px(8.));
        cx.simulate_mouse_down(empty, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(empty, MouseButton::Right, Modifiers::none());
        crate::rail_test_support::redraw(cx);

        let menu = sidebar
            .read_with(cx, |sidebar, _| {
                sidebar.rail_menu.as_ref().map(|(menu, _, _)| menu.clone())
            })
            .expect("the menu opens");
        let labels = menu.read_with(cx, |menu, _| menu.entry_labels());
        assert!(
            labels.iter().any(|label| label == "Open Project"),
            "{labels:?}"
        );
        assert!(
            labels.iter().any(|label| label == "Show Project List"),
            "{labels:?}"
        );

        assert!(!multi_workspace.read_with(cx, |mw, _| mw.sidebar_open()));
        cx.update(|window, cx| {
            assert!(ui::ContextMenu::activate_entry(
                &menu,
                "Show Project List",
                window,
                cx
            ));
        });
        crate::rail_test_support::redraw(cx);
        assert!(
            multi_workspace.read_with(cx, |mw, _| mw.sidebar_open()),
            "the entry shows the wide panel"
        );
    }
}
