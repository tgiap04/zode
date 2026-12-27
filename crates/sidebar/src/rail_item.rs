//! One project square on the rail: what it draws, and what it offers.
//!
//! Split out of `rail.rs` because two features land on this one element -- its
//! own menu and (next) drag-to-reorder -- and a render function carrying both
//! outgrows the file it was living in.

use crate::Sidebar;
use crate::context_menu::stable_id_for_group;
use crate::project_list::ListEntry;
use crate::project_menu::build_project_menu;
use crate::rail::{MARKER_WIDTH, RAIL_INNER_WIDTH, edge_marker};
use gpui::{AnyElement, Context, FontWeight, Hsla, SharedString};
use i18n::{tr, tr_plural};
use ui::{Indicator, Tooltip, prelude::*, right_click_menu};
use workspace::DraggedProject;

/// A tile with 4px of air above and below, so tiles stand 8px apart.
pub(crate) const RAIL_ITEM_SIZE_PX: f32 = 44.0;
pub(crate) const RAIL_ITEM_SIZE: Pixels = px(RAIL_ITEM_SIZE_PX);

const TILE_MARKER_HEIGHT: f32 = 18.0;
/// The tile's own top edge (4px into the row) plus the design's 9.
const TILE_MARKER_TOP: f32 = 13.0;

/// One or two letters standing in for the project, Discord-style. Word
/// boundaries win over raw prefix characters so `my-cool-app` reads `MA`
/// rather than `MY`.
pub(crate) fn project_initials(label: &str) -> SharedString {
    let mut initials = String::new();
    for word in label.split(|c: char| !c.is_alphanumeric()) {
        let Some(first) = word.chars().next() else {
            continue;
        };
        initials.extend(first.to_uppercase());
        if initials.chars().count() == 2 {
            return initials.into();
        }
    }
    if initials.is_empty() {
        // Nothing alphanumeric to work with (e.g. a path of only
        // separators) -- fall back to raw leading characters so the square
        // is never blank.
        initials.extend(label.chars().take(2).flat_map(char::to_uppercase));
    }
    initials.into()
}

/// What the corner badge says: nothing at 0, the count up to ninety-nine, then
/// "99+". Capped where `ui::CountBadge` caps, so the rail and the dock buttons
/// do not disagree about what a big number looks like.
fn waiting_badge_label(count: usize) -> Option<SharedString> {
    match count {
        0 => None,
        1..=99 => Some(count.to_string().into()),
        _ => Some("99+".into()),
    }
}

/// Black or white, whichever reads better on `background`. A badge sits on a
/// status fill, and no single theme token is legible on every theme's red.
fn badge_text_colour(background: Hsla) -> Hsla {
    if ui::utils::calculate_contrast_ratio(gpui::white(), background)
        >= ui::utils::calculate_contrast_ratio(gpui::black(), background)
    {
        gpui::white()
    } else {
        gpui::black()
    }
}

fn rail_tooltip(entry: &ListEntry) -> SharedString {
    tooltip_text(
        &entry.label,
        entry.is_reindexing,
        entry.activity == Some(project::ProjectActivity::Hibernated),
        entry.waiting_agents,
    )
    .into()
}

/// The exact count, never the badge's "99+": the tooltip is where a person goes
/// to find out how many.
fn tooltip_text(label: &str, is_reindexing: bool, is_hibernated: bool, waiting: usize) -> String {
    let text = if is_reindexing {
        tr!("{label} — re-indexing after waking", label)
    } else if is_hibernated {
        tr!("{label} — hibernated", label)
    } else {
        label.to_string()
    };
    if waiting == 0 {
        return text;
    }
    let waiting = tr_plural!(waiting, "1 agent waiting", "{count} agents waiting");
    format!("{text} · {waiting}")
}

impl Sidebar {
    pub(crate) fn render_rail_item(
        &self,
        ix: usize,
        entry: &ListEntry,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors();
        let badge_background = cx.theme().status().error;
        let badge_text = badge_text_colour(badge_background);
        // The rail's own fill, so a badge over a red avatar keeps an edge.
        let badge_ring = colors.title_bar_background;
        let is_active = entry.is_active;
        let is_hibernated = entry.activity == Some(project::ProjectActivity::Hibernated);

        // Set by hand through this item's own menu, and it wins: the point of
        // choosing a colour is to pick this square out of a column of squares,
        // which the active-state background would undo.
        let workspace::ProjectPresentation {
            initials: custom_initials,
            colour: custom_colour,
            logo,
        } = self
            .multi_workspace
            .read_with(cx, |multi_workspace, _| {
                multi_workspace.project_presentation(&entry.key)
            })
            .unwrap_or_default();
        // A picker that is open wins over what is stored, so the avatar is the
        // preview. Nothing has been written yet at this point.
        let custom_colour = self
            .colour_preview
            .as_ref()
            .filter(|(key, _)| *key == entry.key)
            .map(|(_, colour)| *colour)
            .or(custom_colour);
        let initials = custom_initials.unwrap_or_else(|| project_initials(&entry.label));
        // Copied out one by one: `cx.theme().colors()` hands back a reference
        // borrowed from `cx`, and the trigger closure below outlives this call.
        let marker_colour = colors.text;
        let sidebar = cx.entity().downgrade();
        let key = entry.key.clone();
        let key_for_drag = entry.key.clone();
        let label_for_drag = entry.label.clone();
        let label = entry.label.clone();
        let tooltip = rail_tooltip(entry);
        let is_reindexing = entry.is_reindexing;
        let waiting_agents = entry.waiting_agents;
        // One read of the presentation feeds both the avatar and the drag
        // payload below -- it must not be read twice.
        let avatar = self.render_rail_avatar(
            ix,
            initials.clone(),
            custom_colour,
            logo.clone(),
            is_active,
            is_hibernated,
            cx,
        );

        // Right-click, because that is the gesture anyone tries on an avatar.
        // Left-click still switches project: `right_click_menu` does not touch
        // the left button, and the test below holds that.
        right_click_menu(("project-rail-item-menu", stable_id_for_group(&entry.key)))
            .menu({
                let multi_workspace = self.multi_workspace.clone();
                let key = key.clone();
                let sidebar_for_menu = cx.entity().downgrade();
                move |window, cx| {
                    build_project_menu(
                        multi_workspace.clone(),
                        sidebar_for_menu.clone(),
                        key.clone(),
                        label.clone(),
                        window,
                        cx,
                    )
                }
            })
            .trigger(move |_is_open, _window, _cx| {
                let sidebar = sidebar.clone();
                let sidebar_for_drag = sidebar.clone();
                let key_for_click = key.clone();
                div()
                    .id(("project-rail-item", ix))
                    .debug_selector(move || format!("project-rail-item:{ix}"))
                    .relative()
                    // The column's width spelled out, not `w_full`: this row now
                    // sits inside `right_click_menu`, which requests
                    // `Style::default()` and takes no styling of its own, so it
                    // shrink-wraps its child. `w_full` against a shrink-wrapped
                    // parent resolved to the square's own 32px -- the row lost
                    // its centring, the hover background stopped spanning the
                    // column, and the active-project pill sat on the window edge.
                    .w(RAIL_INNER_WIDTH)
                    .h(RAIL_ITEM_SIZE)
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .on_drag(
                        DraggedProject {
                            key: key_for_drag.clone(),
                            label: label_for_drag.clone(),
                            initials: initials.clone(),
                            colour: custom_colour,
                            logo: logo.clone(),
                        },
                        |dragged, _, _, cx| {
                            cx.new(|_| DraggedProject {
                                key: dragged.key.clone(),
                                label: dragged.label.clone(),
                                initials: dragged.initials.clone(),
                                colour: dragged.colour,
                                logo: dragged.logo.clone(),
                            })
                        },
                    )
                    // Which gap the pointer is over, decided by the row it is
                    // inside and which half of it. `on_drag_move` is *not*
                    // hitbox-filtered (unlike `on_mouse_move` -- see `div.rs`),
                    // so the bounds check is ours to make; the upside is that a
                    // row's real screen bounds arrive with the event, which keeps
                    // this right when the list is scrolled.
                    .on_drag_move(
                        move |event: &gpui::DragMoveEvent<DraggedProject>, _window, cx| {
                            if !event.bounds.contains(&event.event.position) {
                                return;
                            }
                            let lower_half = event.event.position.y > event.bounds.center().y;
                            let gap = if lower_half { ix + 1 } else { ix };
                            sidebar_for_drag
                                .update(cx, |sidebar, cx| sidebar.set_drop_gap(Some(gap), cx))
                                .ok();
                        },
                    )
                    // Marks the active project on the rail's own edge, so it flips
                    // with the column rather than crossing to the side the
                    // separator is already on.
                    .when(is_active, |el| {
                        el.child(
                            edge_marker(
                                MARKER_WIDTH,
                                TILE_MARKER_HEIGHT,
                                TILE_MARKER_TOP,
                                0.,
                                marker_colour,
                            )
                            .debug_selector(move || format!("project-rail-item-pill:{ix}")),
                        )
                    })
                    .child(avatar)
                    // Sibling of the avatar rather than a child, so the hibernated
                    // opacity on the square does not dim it. It carries no id or
                    // handlers: clicks and drags fall through to the row.
                    .when_some(waiting_badge_label(waiting_agents), |el, text| {
                        el.child(
                            // `ui::CountBadge`'s box, which cannot be used as it
                            // stands: it fills with a blend of the error colour
                            // into the editor background, where the rail wants the
                            // flat status red and a ring in its own colour.
                            h_flex()
                                .absolute()
                                .top(px(2.0))
                                .right(px(2.0))
                                .p_px()
                                .h_3p5()
                                .min_w_3p5()
                                .justify_center()
                                .rounded_full()
                                .border_1()
                                .border_color(badge_ring)
                                .bg(badge_background)
                                .child(
                                    Label::new(text)
                                        .size(LabelSize::Custom(rems_from_px(9.)))
                                        .weight(FontWeight::MEDIUM)
                                        .color(Color::Custom(badge_text))
                                        .line_height_style(LineHeightStyle::UiLabel),
                                )
                                .debug_selector(move || {
                                    format!("project-rail-item-waiting-badge:{ix}")
                                }),
                        )
                    })
                    // FR7 parity with the panel rows: a project mid-reindex after
                    // waking gets a corner dot, since the rail has no room for the
                    // panel's icon-plus-tooltip treatment. Bottom-right, so it
                    // never meets the waiting badge in the top-right.
                    .when(is_reindexing, |el| {
                        el.child(
                            div()
                                .absolute()
                                .bottom(px(6.0))
                                .right(px(6.0))
                                .child(Indicator::dot().color(Color::Warning))
                                .debug_selector(move || {
                                    format!("project-rail-item-reindex-dot:{ix}")
                                }),
                        )
                    })
                    .tooltip(Tooltip::text(tooltip))
                    // Through the handle rather than `cx.listener`: this closure is
                    // rebuilt on every frame the menu asks for a trigger, and a
                    // listener cannot be handed out twice.
                    .on_click(move |_: &gpui::ClickEvent, window, cx| {
                        sidebar
                            .update(cx, |sidebar, cx| {
                                sidebar.activate_or_open_workspace_for_group(
                                    &key_for_click,
                                    window,
                                    cx,
                                );
                            })
                            .ok();
                    })
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{badge_text_colour, project_initials, tooltip_text, waiting_badge_label};

    #[test]
    fn the_tooltip_names_the_exact_waiting_count() {
        assert_eq!(tooltip_text("app", false, false, 0), "app");
        assert_eq!(
            tooltip_text("app", false, false, 1),
            "app · 1 agent waiting"
        );
        assert_eq!(
            tooltip_text("app", false, false, 12),
            "app · 12 agents waiting",
            "the badge says 9+, the tooltip does not"
        );
        assert_eq!(
            tooltip_text("app", false, true, 2),
            "app — hibernated · 2 agents waiting"
        );
        assert_eq!(
            tooltip_text("app", true, true, 0),
            "app — re-indexing after waking",
            "re-indexing wins over hibernated, as before"
        );
    }

    #[test]
    fn the_badge_text_is_whichever_of_black_and_white_reads_better() {
        use gpui::{black, hsla, white};
        let contrast = ui::utils::calculate_contrast_ratio;
        // A light theme's error red: white on it falls short of 4.5:1.
        let light_red = hsla(0.0, 0.65, 0.55, 1.0);
        assert!(contrast(white(), light_red) < 4.5);
        assert_eq!(badge_text_colour(light_red), black());
        assert!(contrast(black(), light_red) >= 4.5);

        let dark_red = hsla(0.0, 0.7, 0.3, 1.0);
        assert_eq!(badge_text_colour(dark_red), white());
        assert!(contrast(white(), dark_red) >= 4.5);

        for lightness in [0.05, 0.2, 0.35, 0.5, 0.65, 0.8, 0.95] {
            let background = hsla(0.0, 0.7, lightness, 1.0);
            let chosen = badge_text_colour(background);
            let other = if chosen == white() { black() } else { white() };
            assert!(contrast(chosen, background) >= contrast(other, background));
        }
    }

    #[test]
    fn badge_label_caps_at_ninety_nine_plus() {
        let label = |count| waiting_badge_label(count).map(|text| text.to_string());
        assert_eq!(label(0), None);
        assert_eq!(label(1).as_deref(), Some("1"));
        assert_eq!(label(9).as_deref(), Some("9"));
        assert_eq!(label(10).as_deref(), Some("10"));
        assert_eq!(label(99).as_deref(), Some("99"));
        assert_eq!(label(100).as_deref(), Some("99+"));
        assert_eq!(label(150).as_deref(), Some("99+"));
    }

    #[test]
    fn initials_prefer_word_boundaries() {
        assert_eq!(project_initials("my-cool-app").as_ref(), "MC");
        assert_eq!(project_initials("zode").as_ref(), "Z");
        assert_eq!(project_initials("examio_be").as_ref(), "EB");
        assert_eq!(project_initials("").as_ref(), "");
        assert_eq!(project_initials("///").as_ref(), "//");
    }
}

#[cfg(test)]
mod menu_tests {
    use crate::Sidebar;
    use crate::sidebar_tests::init_test;
    use fs::{FakeFs, Fs};
    use gpui::{
        AppContext as _, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, TestAppContext,
    };
    use project::Project;
    use serde_json::json;
    use std::path::PathBuf;
    use util::path;
    use workspace::MultiWorkspace;

    /// The gesture the menu answers to is the right button, and only that.
    ///
    /// Both halves matter. A left click on the avatar switches project, and that
    /// is the rail's whole job — a menu that also opened on the left button
    /// would take the primary action away. The inverse mistake was paid for in
    /// this tree the same week, on an ellipsis wrapped in `right_click_menu`
    /// that answered no gesture anyone tried.
    #[gpui::test]
    async fn the_avatar_answers_the_right_button_and_not_the_left(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/root_a"), json!({ "a.txt": "" }))
            .await;
        let project = Project::test(fs, [path!("/root_a").as_ref()], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));

        multi_workspace.update_in(cx, |mw, window, cx| {
            let mw_entity = cx.entity();
            let sidebar = cx.new(|cx| Sidebar::new(mw_entity, window, cx));
            mw.register_sidebar(sidebar, cx);
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        let avatar = cx
            .debug_bounds("project-rail-item:0")
            .expect("the window's own project must draw a square on the rail");
        // The row has to span the column. Wrapping the item in `right_click_menu`
        // took this away once: that element requests `Style::default()` and
        // accepts no styling, so it shrink-wraps, and the row's `w_full` resolved
        // to the 32px square instead of the 48px column. Every visible symptom
        // followed -- the square stopped being centred, the hover background
        // stopped spanning the row, and the active-project pill landed on the
        // window's edge. State assertions see none of that.
        let rail = cx
            .debug_bounds("project-rail")
            .expect("the rail must be drawn");
        assert_eq!(
            avatar.size.width,
            rail.size.width - gpui::px(1.),
            "the row must span the rail: {avatar:?} inside {rail:?}"
        );
        assert_eq!(
            avatar.origin.x, rail.origin.x,
            "and start at its leading edge, not indented into it"
        );

        // Left first: whatever else it does, it must not be this.
        cx.simulate_click(avatar.center(), Modifiers::default());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("MENU_ITEM-Remove Project").is_none(),
            "a left click must stay the project switcher, not open a menu"
        );

        cx.simulate_event(MouseDownEvent {
            position: avatar.center(),
            modifiers: Modifiers::default(),
            button: MouseButton::Right,
            click_count: 1,
            first_mouse: false,
        });
        cx.simulate_event(MouseUpEvent {
            position: avatar.center(),
            modifiers: Modifiers::default(),
            button: MouseButton::Right,
            click_count: 1,
        });
        cx.run_until_parked();

        // Named entries, not a count: the menu's own `MENU_ITEM-{label}` probes
        // say which entries are really on screen.
        for label in [
            "MENU_ITEM-Reveal in Finder",
            "MENU_ITEM-Copy Project Path",
            "MENU_ITEM-Change Initials…",
            "MENU_ITEM-Change Colour…",
            "MENU_ITEM-Change Logo…",
            "MENU_ITEM-Remove Project",
        ] {
            assert!(
                cx.debug_bounds(label).is_some(),
                "the menu must carry {label}"
            );
        }
        // One project open, so there is nowhere to move it to and the entry is
        // left out rather than offered as a dead one.
        assert!(
            cx.debug_bounds("MENU_ITEM-Open Project in New Window")
                .is_none(),
            "with a single project there is no second window to move it to"
        );
        // No logo has been set yet, so there is nothing for "Remove Logo" to
        // undo, and the entry must be left out rather than drawn disabled.
        assert!(
            cx.debug_bounds("MENU_ITEM-Remove Logo").is_none(),
            "with no logo set there is nothing to remove"
        );
    }

    /// "Remove Logo" is left out when there is no logo, and present once one
    /// is set — the same distinction `can_move` draws for a second window.
    ///
    /// The picker itself is unreachable from a test
    /// (`TestPlatform::prompt_for_paths` is `unimplemented!()`), so the logo
    /// is set directly through `MultiWorkspace`, exactly as the menu's own
    /// façade would have done after a real pick.
    #[gpui::test]
    async fn the_logo_entries_appear_only_when_they_mean_something(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/root_a"), json!({ "a.txt": "" }))
            .await;
        fs.create_dir(std::path::Path::new(path!("/uploads")))
            .await
            .unwrap();
        fs.insert_file(path!("/uploads/logo.png"), b"logo-bytes".to_vec())
            .await;
        let project = Project::test(fs, [path!("/root_a").as_ref()], cx).await;
        let key = project.read_with(cx, |project, cx| project.project_group_key(cx));
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));

        multi_workspace.update_in(cx, |mw, window, cx| {
            let mw_entity = cx.entity();
            let sidebar = cx.new(|cx| Sidebar::new(mw_entity, window, cx));
            mw.register_sidebar(sidebar, cx);
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        let open_menu = |cx: &mut gpui::VisualTestContext| {
            let avatar = cx
                .debug_bounds("project-rail-item:0")
                .expect("the window's own project must draw a square on the rail");
            cx.simulate_event(MouseDownEvent {
                position: avatar.center(),
                modifiers: Modifiers::default(),
                button: MouseButton::Right,
                click_count: 1,
                first_mouse: false,
            });
            cx.simulate_event(MouseUpEvent {
                position: avatar.center(),
                modifiers: Modifiers::default(),
                button: MouseButton::Right,
                click_count: 1,
            });
            cx.run_until_parked();
        };

        open_menu(cx);
        assert!(
            cx.debug_bounds("MENU_ITEM-Change Logo…").is_some(),
            "the entry to set a logo is always offered"
        );
        assert!(
            cx.debug_bounds("MENU_ITEM-Remove Logo").is_none(),
            "with no logo set there is nothing to remove"
        );

        // Dismiss the open menu before driving state directly, and set the
        // logo the way `prompt_for_logo` would have after a real pick.
        cx.simulate_click(
            gpui::point(gpui::px(1.), gpui::px(1.)),
            Modifiers::default(),
        );
        cx.run_until_parked();
        multi_workspace
            .update(cx, |mw, cx| {
                mw.set_project_logo(&key, PathBuf::from(path!("/uploads/logo.png")), cx)
            })
            .await;
        cx.run_until_parked();

        open_menu(cx);
        assert!(
            cx.debug_bounds("MENU_ITEM-Change Logo…").is_some(),
            "the entry to change a logo is offered whether or not one is set"
        );
        assert!(
            cx.debug_bounds("MENU_ITEM-Remove Logo").is_some(),
            "with a logo set, removing it must now be offered"
        );
    }
}

#[cfg(test)]
mod drag_tests {
    use crate::Sidebar;
    use crate::sidebar_tests::init_test;
    use fs::FakeFs;
    use gpui::{AppContext as _, Modifiers, MouseButton, Pixels, Point, TestAppContext, px};
    use project::Project;
    use serde_json::json;
    use util::path;
    use workspace::{MultiWorkspace, PathList, ProjectGroup, ProjectGroupKey};

    /// A window on one project, with a second registered — what the rail looks
    /// like as soon as anyone has two projects open.
    async fn two_projects_on_a_rail(
        cx: &mut TestAppContext,
    ) -> (
        gpui::Entity<MultiWorkspace>,
        gpui::Entity<Sidebar>,
        &mut gpui::VisualTestContext,
    ) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        for root in [path!("/root_a"), path!("/root_b")] {
            fs.insert_tree(root, json!({ "a.txt": "" })).await;
        }
        let project = Project::test(fs.clone(), [path!("/root_a").as_ref()], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));

        multi_workspace.update(cx, |mw, _| {
            mw.test_add_project_group(ProjectGroup {
                key: ProjectGroupKey::new(None, PathList::new(&[path!("/root_b")])),
                workspaces: Vec::new(),
                expanded: true,
            });
        });
        let sidebar = multi_workspace.update_in(cx, |mw, window, cx| {
            let mw_entity = cx.entity();
            let sidebar = cx.new(|cx| Sidebar::new(mw_entity, window, cx));
            mw.register_sidebar(sidebar.clone(), cx);
            sidebar
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        (multi_workspace, sidebar, cx)
    }

    /// The order the rail is drawing -- the list `render_rail` iterates, not the
    /// model behind it.
    fn rail_order(
        cx: &mut gpui::VisualTestContext,
        sidebar: &gpui::Entity<Sidebar>,
    ) -> Vec<String> {
        sidebar.read_with(cx, |sidebar, _| {
            sidebar
                .contents
                .rail_entries
                .iter()
                .map(|entry| {
                    entry
                        .key
                        .path_list()
                        .paths()
                        .first()
                        .map(|path| path.display().to_string())
                        .unwrap_or_default()
                })
                .collect()
        })
    }

    /// Dragging to the very top puts the project first; dragging into the empty
    /// space below the last row puts it last.
    ///
    /// These are the two places a *row* index cannot name, and the two places
    /// people aim when they want a project first or last. Treating every drop
    /// that missed a row as "append" — which is what this did — sent a drag to
    /// the top of the rail to the bottom, and made a drag to the bottom look
    /// like nothing happened when the project was already there. Both read as
    /// "drag and drop doesn't work".
    #[gpui::test]
    async fn the_ends_of_the_rail_are_drop_targets(cx: &mut TestAppContext) {
        let (_multi_workspace, sidebar, cx) = two_projects_on_a_rail(cx).await;
        // Read from what the rail actually draws, not from the model. A reorder
        // that updates the model while the sidebar keeps painting its cached
        // entries looks exactly like drag-and-drop not working, and a test that
        // reads the model cannot tell the difference.
        assert_eq!(
            rail_order(cx, &sidebar),
            vec![path!("/root_a").to_string(), path!("/root_b").to_string()]
        );

        let second = cx
            .debug_bounds("project-rail-item:1")
            .expect("second avatar");
        let items = cx
            .debug_bounds("project-rail-items")
            .expect("the list container");

        // The second project, dragged to the very top of the list.
        drag(
            cx,
            second.center(),
            Point {
                x: items.center().x,
                y: items.origin.y + px(1.),
            },
        );
        assert_eq!(
            rail_order(cx, &sidebar),
            vec![path!("/root_b").to_string(), path!("/root_a").to_string()],
            "a drop at the top of the rail puts the project first"
        );

        // And back down into the empty space well below the last row — with two
        // projects the container is far taller than the rows, and that space has
        // to mean "last" rather than nothing.
        //
        // Bounds re-read: the rows have just swapped, so the coordinates from
        // before the first drag now point at the other project.
        let top_row = cx
            .debug_bounds("project-rail-item:0")
            .expect("the row that is now first");
        let last_row = cx
            .debug_bounds("project-rail-item:1")
            .expect("and the one that is now second");
        let below = Point {
            x: items.center().x,
            y: last_row.bottom() + px(120.),
        };
        assert!(
            items.contains(&below),
            "the test needs real empty space below the rows to aim at"
        );
        drag(cx, top_row.center(), below);
        assert_eq!(
            rail_order(cx, &sidebar),
            vec![path!("/root_a").to_string(), path!("/root_b").to_string()],
            "a drop below the last row puts the project last"
        );
    }

    /// Press, drag along a path, release.
    fn drag(cx: &mut gpui::VisualTestContext, from: Point<Pixels>, to: Point<Pixels>) {
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        // A hand does not travel in one jump, and the drag only arms on a move.
        for step in 1..=4 {
            let fraction = step as f32 / 4.0;
            cx.simulate_mouse_move(
                Point {
                    x: from.x + (to.x - from.x) * fraction,
                    y: from.y + (to.y - from.y) * fraction,
                },
                Some(MouseButton::Left),
                Modifiers::default(),
            );
            cx.run_until_parked();
        }
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
    }

    /// A real drag between two avatars reorders the rail.
    ///
    /// Frame-level, not a call to the handler: mouse down, a path of moves with
    /// the button held, mouse up. That is the only way to find out whether the
    /// drag arms at all, whether the avatar's own `on_drop` is the one that
    /// receives it, and whether the window root's "move to a new window" handler
    /// stays out of it. None of those are visible to a test that calls
    /// `move_project_group` directly, and this is the test whose absence let a
    /// real defect through review.
    #[gpui::test]
    async fn a_drag_between_avatars_reorders_the_rail(cx: &mut TestAppContext) {
        let (_multi_workspace, sidebar, cx) = two_projects_on_a_rail(cx).await;
        // The rail's own list, not the model behind it: a reorder that moves the
        // model while the sidebar keeps painting its cached entries is exactly
        // the defect this suite missed once already.
        let before = rail_order(cx, &sidebar);
        assert_eq!(
            before,
            vec![path!("/root_a").to_string(), path!("/root_b").to_string()],
            "two projects, in a known order, before anything is dragged"
        );

        let first = cx
            .debug_bounds("project-rail-item:0")
            .expect("the first avatar must be drawn");
        let second = cx
            .debug_bounds("project-rail-item:1")
            .expect("and the second");

        cx.simulate_mouse_down(second.center(), MouseButton::Left, Modifiers::default());
        assert!(
            !cx.update(|_, cx| cx.has_active_drag()),
            "a press alone is not a drag"
        );

        // Not a straight line: a hand drifts out of a 48px column and comes
        // back, and a drag that leaves the rail must still be a reorder when it
        // is released on an avatar rather than a move to a new window.
        for (x, y) in [
            (second.center().x + px(120.), second.center().y),
            (second.center().x + px(200.), second.center().y - px(20.)),
            (second.center().x + px(60.), first.center().y),
            (first.center().x, first.center().y),
        ] {
            cx.simulate_mouse_move(
                Point { x, y },
                Some(MouseButton::Left),
                Modifiers::default(),
            );
            cx.run_until_parked();
        }
        assert!(
            cx.update(|_, cx| cx.has_active_drag()),
            "moving with the button held must arm the drag, or nothing below is \
             testing a drop"
        );

        cx.simulate_mouse_up(first.center(), MouseButton::Left, Modifiers::default());
        cx.run_until_parked();

        let after = rail_order(cx, &sidebar);
        assert_eq!(
            after,
            vec![path!("/root_b").to_string(), path!("/root_a").to_string()],
            "the dragged project must take the place it was dropped on, got {after:?}"
        );
        assert!(
            !cx.update(|_, cx| cx.has_active_drag()),
            "and the drag must be over"
        );
    }
}

#[cfg(test)]
mod badge_tests {
    use crate::Sidebar;
    use crate::rail_test_support::{
        TwoProjects, add_waiting_claude_tab, badge_selector as badge, redraw, two_projects,
    };
    use agent_ui::TurnEvent;
    use gpui::TestAppContext;
    use gpui::{Entity, Focusable as _, Modifiers, Pixels, VisualTestContext, px, rems};

    /// Layout snaps edges to device pixels, so a rem-derived size comes back
    /// rounded: 12.25px is drawn 12.5px.
    fn within_a_device_pixel(actual: Pixels, expected: Pixels) -> bool {
        (actual - expected).abs() <= px(0.5)
    }

    /// Forces the count on a rail entry the same way the re-index tests force
    /// their flag; the real counting is proven in `contents_tests`.
    fn force_waiting(
        sidebar: &Entity<Sidebar>,
        ix: usize,
        waiting_agents: usize,
        cx: &mut VisualTestContext,
    ) {
        sidebar.update(cx, |sidebar, cx| {
            sidebar.contents.rail_entries[ix].waiting_agents = waiting_agents;
            cx.notify();
        });
        redraw(cx);
    }

    fn rail_index(sidebar: &Entity<Sidebar>, active: bool, cx: &mut VisualTestContext) -> usize {
        sidebar.read_with(cx, |sidebar, _| {
            sidebar
                .contents
                .rail_entries
                .iter()
                .position(|entry| entry.is_active == active)
                .expect("the rail has a project in that state")
        })
    }

    #[gpui::test]
    async fn no_badge_is_drawn_at_zero(cx: &mut TestAppContext) {
        let (TwoProjects { sidebar, .. }, cx) = two_projects(cx).await;
        force_waiting(&sidebar, 0, 0, cx);
        assert!(cx.debug_bounds(badge(0)).is_none());
        assert!(cx.debug_bounds(badge(1)).is_none());
    }

    #[gpui::test]
    async fn the_active_project_shows_the_badge(cx: &mut TestAppContext) {
        let (TwoProjects { sidebar, .. }, cx) = two_projects(cx).await;
        let active = rail_index(&sidebar, true, cx);
        force_waiting(&sidebar, active, 1, cx);
        assert!(cx.debug_bounds(badge(active)).is_some());
    }

    #[gpui::test]
    async fn an_inactive_project_shows_the_badge(cx: &mut TestAppContext) {
        let (TwoProjects { sidebar, .. }, cx) = two_projects(cx).await;
        let active = rail_index(&sidebar, true, cx);
        let inactive = rail_index(&sidebar, false, cx);
        force_waiting(&sidebar, inactive, 3, cx);
        assert!(cx.debug_bounds(badge(inactive)).is_some());
        assert!(
            cx.debug_bounds(badge(active)).is_none(),
            "only the project with waiting tabs"
        );
    }

    #[gpui::test]
    async fn the_badge_stays_inside_its_row_even_as_ninety_nine_plus(cx: &mut TestAppContext) {
        let (TwoProjects { sidebar, .. }, cx) = two_projects(cx).await;
        force_waiting(&sidebar, 0, 150, cx);
        let badge_bounds = cx.debug_bounds(badge(0)).expect("the badge is drawn");
        let row = cx
            .debug_bounds("project-rail-item:0")
            .expect("the row is drawn");
        assert!(
            row.contains(&badge_bounds.origin) && row.contains(&badge_bounds.bottom_right()),
            "badge {badge_bounds:?} must stay inside its row {row:?}"
        );
    }

    /// The badge is `ui::CountBadge`'s box -- `h_3p5 min_w_3p5` -- in the rail's own
    /// colours. Measured against the rem rather than a pixel count, so it holds at
    /// whatever UI font size the window runs at.
    #[gpui::test]
    async fn the_badge_has_the_count_badge_geometry(cx: &mut TestAppContext) {
        let (TwoProjects { sidebar, .. }, cx) = two_projects(cx).await;
        force_waiting(&sidebar, 0, 3, cx);
        let badge_bounds = cx.debug_bounds(badge(0)).expect("the badge is drawn");
        let rem_size = cx.update(|window, _| window.rem_size());
        let count_badge_edge = rems(0.875).to_pixels(rem_size);
        assert!(
            within_a_device_pixel(badge_bounds.size.height, count_badge_edge),
            "badge {badge_bounds:?} must be as tall as `h_3p5`, {count_badge_edge:?}"
        );
        assert!(
            badge_bounds.size.width + px(0.5) >= count_badge_edge,
            "a one-digit badge keeps `min_w_3p5`, got {badge_bounds:?}"
        );
    }

    /// `Indicator::dot` is the design's 7px status dot; the rail's own square
    /// duplicated it.
    #[gpui::test]
    async fn the_reindex_dot_is_the_indicator_dot(cx: &mut TestAppContext) {
        let (TwoProjects { sidebar, .. }, cx) = two_projects(cx).await;
        sidebar.update(cx, |sidebar, cx| {
            sidebar.contents.rail_entries[0].is_reindexing = true;
            cx.notify();
        });
        redraw(cx);
        let dot = cx
            .debug_bounds("project-rail-item-reindex-dot:0")
            .expect("the dot is drawn");
        let rem_size = cx.update(|window, _| window.rem_size());
        let indicator_edge = ui::rems_from_px(7.).to_pixels(rem_size);
        assert!(
            within_a_device_pixel(dot.size.width, indicator_edge),
            "{dot:?}"
        );
        assert!(
            within_a_device_pixel(dot.size.height, indicator_edge),
            "{dot:?}"
        );
    }

    #[gpui::test]
    async fn the_badge_and_the_reindex_dot_never_overlap(cx: &mut TestAppContext) {
        let (TwoProjects { sidebar, .. }, cx) = two_projects(cx).await;
        sidebar.update(cx, |sidebar, cx| {
            sidebar.contents.rail_entries[0].is_reindexing = true;
            cx.notify();
        });
        force_waiting(&sidebar, 0, 150, cx);

        let badge_bounds = cx.debug_bounds(badge(0)).expect("the badge is drawn");
        let dot = cx
            .debug_bounds("project-rail-item-reindex-dot:0")
            .expect("the dot is drawn");
        let row = cx
            .debug_bounds("project-rail-item:0")
            .expect("the row is drawn");
        assert!(
            !badge_bounds.intersects(&dot),
            "{badge_bounds:?} vs {dot:?}"
        );
        assert!(badge_bounds.center().y < row.center().y, "badge on top");
        assert!(dot.center().y > row.center().y, "dot at the bottom");
        assert_eq!(row.size.width, crate::rail::RAIL_INNER_WIDTH);
    }

    #[gpui::test]
    async fn a_click_on_the_badge_still_switches_to_the_project(cx: &mut TestAppContext) {
        let (
            TwoProjects {
                multi_workspace,
                sidebar,
                workspace_a,
                ..
            },
            cx,
        ) = two_projects(cx).await;
        let inactive = rail_index(&sidebar, false, cx);
        force_waiting(&sidebar, inactive, 1, cx);
        assert!(
            multi_workspace.read_with(cx, |mw, _| mw.workspace() != &workspace_a),
            "the other project must be in front for the click to prove anything"
        );

        let badge_bounds = cx
            .debug_bounds(badge(inactive))
            .expect("the badge is drawn");
        cx.simulate_click(badge_bounds.center(), Modifiers::default());
        cx.run_until_parked();

        assert!(
            multi_workspace.read_with(cx, |mw, _| mw.workspace() == &workspace_a),
            "the badge must not eat the click meant for the row under it"
        );
    }

    #[gpui::test]
    async fn the_badge_goes_when_the_waiting_tab_is_focused(cx: &mut TestAppContext) {
        let (
            TwoProjects {
                multi_workspace,
                sidebar,
                ..
            },
            cx,
        ) = two_projects(cx).await;
        let workspace = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());
        let project = workspace.read_with(cx, |workspace, _| workspace.project().clone());
        let view = add_waiting_claude_tab(&workspace, &project, cx);
        view.update(cx, |view, cx| {
            view.simulate_turn_events(&[TurnEvent::Ended], cx)
        });
        redraw(cx);
        let active = rail_index(&sidebar, true, cx);
        assert!(cx.debug_bounds(badge(active)).is_some());

        view.update_in(cx, |view, window, cx| {
            let handle = view.focus_handle(cx);
            window.focus(&handle, cx);
        });
        redraw(cx);
        assert!(cx.debug_bounds(badge(active)).is_none());
    }
}

#[cfg(test)]
mod hover_tests {
    use crate::rail_test_support::{TwoProjects, two_projects};
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::Duration;

    /// Counts the tooltips built from now on. GPUI builds a tooltip only once
    /// the pointer has rested on its element's hitbox for the show delay, so a
    /// new `ui::Tooltip` is the proof the element is hovered at all.
    fn count_tooltips(cx: &mut VisualTestContext) -> (Rc<Cell<usize>>, gpui::Subscription) {
        let built = Rc::new(Cell::new(0));
        let subscription = cx.update(|_, cx| {
            let built = built.clone();
            cx.observe_new::<ui::Tooltip>(move |_, _, _| built.set(built.get() + 1))
        });
        (built, subscription)
    }

    fn rest_on(selector: &'static str, cx: &mut VisualTestContext) {
        let bounds = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("the rail must draw {selector}"));
        // Two moves, as a hand makes: the first enters the window, the second
        // lands inside the element.
        cx.simulate_mouse_move(bounds.origin, None, Modifiers::none());
        cx.simulate_mouse_move(bounds.center(), None, Modifiers::none());
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn resting_on_a_rail_project_shows_its_tooltip(cx: &mut TestAppContext) {
        let (TwoProjects { .. }, cx) = two_projects(cx).await;
        let (built, _subscription) = count_tooltips(cx);
        rest_on("project-rail-item:0", cx);
        assert!(
            built.get() > 0,
            "no tooltip for the project under the pointer"
        );
    }

    #[gpui::test]
    async fn resting_on_a_rail_button_shows_its_tooltip(cx: &mut TestAppContext) {
        let (TwoProjects { .. }, cx) = two_projects(cx).await;
        let (built, _subscription) = count_tooltips(cx);
        rest_on("ICON-Sparkle", cx);
        assert!(
            built.get() > 0,
            "no tooltip for the button under the pointer"
        );
    }
}
