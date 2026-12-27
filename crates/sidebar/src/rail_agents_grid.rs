//! The grid the rail's Agents button opens: one tile per agent, a left click
//! to open it, a right click for its new-session entries.

use crate::Sidebar;
use gpui::{
    Action, App, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, MouseButton,
    MouseDownEvent, Pixels, Point, Subscription, WeakEntity, Window, anchored, deferred,
};
use i18n::t;
use settings::RailAgentMode;
use ui::{ContextMenu, Tooltip, prelude::*};

const COLUMNS: u16 = 4;
const TILE_SIZE: f32 = 40.;
const GRID_WIDTH: f32 = 196.;
pub(crate) const SETTINGS_SELECTOR: &str = "AGENTS_GRID_SETTINGS";
pub(crate) const DASHBOARD_SELECTOR: &str = "AGENTS_GRID_DASHBOARD";
pub(crate) const MANAGE_SELECTOR: &str = "AGENTS_GRID_MANAGE";

/// One agent as the grid draws it.
#[derive(Clone)]
pub(crate) struct AgentTile {
    pub(crate) agent: &'static str,
    pub(crate) icon: IconName,
    pub(crate) label: &'static str,
    pub(crate) is_open: bool,
    /// The agent `rail_agents.default_agent` picks, drawn raised.
    pub(crate) is_default: bool,
    /// The mode a left click starts it in; see `rail_agents::launch_mode`.
    pub(crate) mode: RailAgentMode,
}

pub(crate) struct AgentsGrid {
    tiles: Vec<AgentTile>,
    sidebar: WeakEntity<Sidebar>,
    focus_handle: FocusHandle,
    tile_menu: Option<(Entity<ContextMenu>, Point<Pixels>, Subscription)>,
    _focus_out: Subscription,
}

impl EventEmitter<DismissEvent> for AgentsGrid {}

impl Focusable for AgentsGrid {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl AgentsGrid {
    pub(crate) fn new(
        tiles: Vec<AgentTile>,
        sidebar: WeakEntity<Sidebar>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        // A click outside is not the only way to leave: a shortcut can move
        // focus into a pane and leave the grid floating over it. The tile's
        // menu is drawn inside the grid, so focus moving into it is not out.
        let _focus_out = cx.on_focus_out(&focus_handle, window, |this, _, window, cx| {
            let in_tile_menu = this
                .tile_menu
                .as_ref()
                .is_some_and(|(menu, _, _)| menu.focus_handle(cx).contains_focused(window, cx));
            if !in_tile_menu && !this.focus_handle.contains_focused(window, cx) {
                cx.emit(DismissEvent);
            }
        });
        Self {
            tiles,
            sidebar,
            focus_handle,
            tile_menu: None,
            _focus_out,
        }
    }

    fn open_tile(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tile) = self.tiles.get(ix) else {
            return;
        };
        let action = crate::rail_agents::click_action(tile.agent, tile.mode, tile.is_open);
        crate::rail_agents::remember_agent(&self.sidebar, tile.agent, cx);
        window.dispatch_action(action, cx);
        cx.emit(DismissEvent);
    }

    fn open_tile_menu(
        &mut self,
        ix: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tile) = self.tiles.get(ix) else {
            return;
        };
        let menu = crate::rail_agents::agent_menu(tile.agent, self.sidebar.clone(), window, cx);
        window.focus(&menu.focus_handle(cx), cx);
        // The tile's menu is the grid's last step either way: an entry was
        // picked, or the menu was dismissed by a click somewhere else.
        let subscription = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.tile_menu = None;
            cx.emit(DismissEvent);
        });
        self.tile_menu = Some((menu, position, subscription));
        cx.notify();
    }

    fn render_tile(&self, ix: usize, tile: &AgentTile, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let can_skip = crate::rail_agents::has_bypass_flag(tile.agent);
        let meta = if can_skip {
            t("Right-click for a new session, with or without permission prompts")
        } else {
            t("Right-click for a new session")
        };
        let label = tile.label;
        div()
            .id(("rail-agent-tile", ix))
            .debug_selector(move || format!("AGENT_TILE-{label}"))
            .relative()
            .h(px(TILE_SIZE))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .border_1()
            .border_color(if tile.is_default {
                colors.border_focused
            } else {
                colors.border_variant
            })
            .when(tile.is_default, |this| this.bg(colors.element_selected))
            .hover(|style| style.bg(colors.element_hover).border_color(colors.border))
            .cursor_pointer()
            .child(
                Icon::new(tile.icon)
                    .size(IconSize::Medium)
                    .color(Color::Custom(agent_ui::agent_color(tile.agent))),
            )
            .when(tile.is_open, |this| {
                this.child(
                    div()
                        .absolute()
                        .top_1()
                        .right_1()
                        .size_1p5()
                        .rounded_full()
                        .bg(Color::Success.color(cx)),
                )
            })
            .tooltip(move |_window, cx| Tooltip::with_meta(label, None, meta, cx))
            .on_click(cx.listener(move |this, _, window, cx| this.open_tile(ix, window, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_tile_menu(ix, event.position, window, cx);
                }),
            )
    }
}

impl Render for AgentsGrid {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tiles = self
            .tiles
            .iter()
            .enumerate()
            .map(|(ix, tile)| self.render_tile(ix, tile, cx).into_any_element())
            .collect::<Vec<_>>();
        v_flex()
            .key_context("AgentsGrid")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            // The tile's menu stands outside the grid's bounds; a click in it
            // must not count as one outside the grid.
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                if this.tile_menu.is_none() {
                    cx.emit(DismissEvent);
                }
            }))
            .elevation_2(cx)
            .w(px(GRID_WIDTH))
            .p_2()
            .gap_2()
            .child(
                Label::new(t("Agents"))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(div().grid().grid_cols(COLUMNS).gap_1().children(tiles))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .justify_between()
                    .child(
                        div().debug_selector(|| DASHBOARD_SELECTOR.into()).child(
                            Button::new("rail-agents-dashboard", t("Dashboard"))
                                .start_icon(Icon::new(IconName::LayoutGrid).size(IconSize::Small))
                                .label_size(LabelSize::Small)
                                .tooltip(Tooltip::text(
                                    t("Every open agent, by what it needs from you"),
                                ))
                                .on_click(cx.listener(|_, _, window, cx| {
                                    window.dispatch_action(
                                        zode_actions::agent::OpenDashboard.boxed_clone(),
                                        cx,
                                    );
                                    cx.emit(DismissEvent);
                                })),
                        ),
                    )
                    .child(
                        div().debug_selector(|| MANAGE_SELECTOR.into()).child(
                            Button::new("rail-agents-manage", t("Manage"))
                                .start_icon(Icon::new(IconName::Sliders).size(IconSize::Small))
                                .label_size(LabelSize::Small)
                                .tooltip(Tooltip::text(
                                    t("Accounts, more agents, MCP servers, skills, costs and automations"),
                                ))
                                .on_click(cx.listener(|_, _, window, cx| {
                                    window.dispatch_action(
                                        zode_actions::agent::ManageAgents.boxed_clone(),
                                        cx,
                                    );
                                    cx.emit(DismissEvent);
                                })),
                        ),
                    )
                    .child(
                        div().debug_selector(|| SETTINGS_SELECTOR.into()).child(
                            Button::new("rail-agents-settings", crate::rail_agents::SETTINGS_ENTRY)
                                .start_icon(Icon::new(IconName::Settings).size(IconSize::Small))
                                .label_size(LabelSize::Small)
                                .on_click(cx.listener(|_, _, window, cx| {
                                    window.dispatch_action(
                                        zode_actions::OpenSettingsAt {
                                            path: crate::rail_agents::SETTINGS_PATH.to_string(),
                                        }
                                        .boxed_clone(),
                                        cx,
                                    );
                                    cx.emit(DismissEvent);
                                })),
                        ),
                    ),
            )
            .children(self.tile_menu.as_ref().map(|(menu, position, _)| {
                deferred(
                    anchored()
                        .position(*position)
                        .anchor(gpui::Anchor::TopLeft)
                        .child(menu.clone()),
                )
                .with_priority(1)
            }))
    }
}
