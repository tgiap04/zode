use crate::Sidebar;
use crate::rail::rail_button;
use crate::rail_agents_grid::{AgentTile, AgentsGrid};
use agent_ui::AgentView;
use gpui::{Action, Anchor, AnyElement, App, AppContext as _, Context, Entity, WeakEntity, Window};
use settings::{RailAgentMode, RailDefaultAgent, RegisterSetting, Settings};
use ui::design_metrics::overlay;
use ui::{ContextMenu, ContextMenuEntry, Tooltip, prelude::*, right_click_menu};
use util::ResultExt as _;
use zode_actions::agent::{NewAgent, PermissionPrompts, ToggleAgent};

/// The menu entry that opens the settings below, and where it opens them.
pub(crate) const SETTINGS_ENTRY: &str = "Settings";
pub(crate) const SETTINGS_PATH: &str = "rail_agents";

/// What a left click on the Agents button opens, from `rail_agents`.
#[derive(Clone, Copy, Debug, RegisterSetting)]
pub(crate) struct RailAgentsSettings {
    pub(crate) default_agent: RailDefaultAgent,
    pub(crate) default_mode: RailAgentMode,
}

impl Settings for RailAgentsSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let rail_agents = content.workspace.rail_agents.clone().unwrap_or_default();
        Self {
            default_agent: rail_agents.default_agent.unwrap_or_default(),
            default_mode: rail_agents.default_mode.unwrap_or_default(),
        }
    }
}

/// The agent id a setting value names, or `None` for "the one used last".
fn configured_agent_id(choice: RailDefaultAgent) -> Option<&'static str> {
    match choice {
        RailDefaultAgent::LastUsed => None,
        RailDefaultAgent::Claude => Some(project::CLAUDE_CODE_AGENT_ID),
        RailDefaultAgent::Codex => Some(project::CODEX_AGENT_ID),
        RailDefaultAgent::Antigravity => Some(project::ANTIGRAVITY_AGENT_ID),
        RailDefaultAgent::Copilot => Some(project::COPILOT_AGENT_ID),
        RailDefaultAgent::Opencode => Some(project::OPENCODE_AGENT_ID),
        RailDefaultAgent::Droid => Some(project::DROID_AGENT_ID),
        RailDefaultAgent::Pi => Some(project::PI_AGENT_ID),
        RailDefaultAgent::Gemini => Some(project::GEMINI_AGENT_ID),
        RailDefaultAgent::Cursor => Some(project::CURSOR_AGENT_ID),
        RailDefaultAgent::Amp => Some(project::AMP_AGENT_ID),
        RailDefaultAgent::Goose => Some(project::GOOSE_AGENT_ID),
        RailDefaultAgent::QwenCode => Some(project::QWEN_CODE_AGENT_ID),
    }
}

/// The agent a left click opens: the one the settings name when it is on the
/// rail, otherwise the one `represented_agent` picks.
fn clicked_agent(
    choice: RailDefaultAgent,
    last: Option<&str>,
    agents: &[RailAgent],
    open: &[&str],
) -> Option<RailAgent> {
    configured_agent_id(choice)
        .and_then(|configured| agents.iter().find(|(agent, _, _)| *agent == configured))
        .copied()
        .or_else(|| represented_agent(last, agents, open))
}

/// The mode a click on `agent` starts it in: `mode` only for the agent it was
/// chosen for. That is the configured agent, or under `LastUsed` the one used
/// last (any agent, before one has been). An agent the click fell back to,
/// because the chosen one is off the rail, starts as normal: nobody chose to
/// let it act unasked.
fn launch_mode(
    choice: RailDefaultAgent,
    last: Option<&str>,
    agent: &str,
    mode: RailAgentMode,
) -> RailAgentMode {
    let chosen = match configured_agent_id(choice) {
        Some(configured) => configured == agent,
        None => last.is_none_or(|last| last == agent),
    };
    if chosen { mode } else { RailAgentMode::Normal }
}

/// Whether a click on `agent` starts it without its permission prompts.
///
/// Only a new session does: an open one is shown as it is, because a CLI's
/// permission mode is fixed for the life of its process and a click must never
/// restart somebody's conversation. Only an agent with a known flag, too, since
/// for any other the one outcome would be a refusal.
fn skips_prompts(agent: &str, mode: RailAgentMode, is_open: bool) -> bool {
    mode == RailAgentMode::WithoutPermissionPrompts
        && !is_open
        && agent_ui::agent_can_skip_prompts(agent)
}

/// What a left click dispatches. Skipping the prompts goes through `NewAgent`
/// with `SkipOnce`, the same launch the menu's entry makes, so the installed
/// CLI's flag is still verified and the tab still marked.
pub(crate) fn click_action(agent: &str, mode: RailAgentMode, is_open: bool) -> Box<dyn Action> {
    if skips_prompts(agent, mode, is_open) {
        Box::new(NewAgent {
            agent: agent.to_string(),
            mode: None,
            permission_prompts: PermissionPrompts::SkipOnce,
        })
    } else {
        Box::new(ToggleAgent {
            agent: agent.to_string(),
        })
    }
}

/// Whether this editor knows the flag that starts `agent` without its
/// permission prompts. Offering the entry otherwise would be an entry whose one
/// outcome is the refusal `resolve_bypass` raises for a missing mapping.
pub(crate) fn has_bypass_flag(agent: &str) -> bool {
    project::builtin_agent(agent).is_some_and(|builtin| builtin.bypass_flag.is_some())
}

/// One agent the rail's Agents button can start: its id, glyph and name. The
/// glyph is the agent's own and belongs to the menu; the button never wears it.
type RailAgent = (&'static str, IconName, &'static str);

/// What the button wears whichever agent it stands for. A vendor's mark would
/// make the button read as that one agent.
const AGENTS_BUTTON_ICON: IconName = IconName::Sparkle;

/// The agent the button stands for: the one a left click toggles. The one used last, else the first listed; but an agent that is
/// already open outranks one that is not, so a session opened from elsewhere
/// is never shown as another agent's button. An agent hidden from the rail is
/// not represented.
fn represented_agent(last: Option<&str>, agents: &[RailAgent], open: &[&str]) -> Option<RailAgent> {
    let remembered = last.and_then(|last| agents.iter().find(|(agent, _, _)| *agent == last));
    let is_open = |candidate: &&RailAgent| open.contains(&candidate.0);
    remembered
        .filter(is_open)
        .or_else(|| agents.iter().find(is_open))
        .or(remembered)
        .or_else(|| agents.first())
        .copied()
}

impl Sidebar {
    /// The ids of the agents with a tab open anywhere in the editor's panes.
    ///
    /// Read-only and independent of `rail_dock`: the agent is an item of the
    /// centre panes rather than a dock panel, so there is no dock state to
    /// consult — only whether such a tab exists.
    fn open_agent_ids(&self, cx: &App) -> Vec<SharedString> {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return Vec::new();
        };
        let workspace = multi_workspace.read(cx).workspace().clone();
        workspace
            .read(cx)
            .items_of_type::<AgentView>(cx)
            .map(|view| view.read(cx).agent_id().0.clone())
            .collect()
    }

    fn current_rail_agent(
        &self,
        agents: &[RailAgent],
        open: &[&str],
        cx: &App,
    ) -> Option<RailAgent> {
        let choice = RailAgentsSettings::get_global(cx).default_agent;
        clicked_agent(choice, self.last_agent, agents, open)
    }

    /// The one button that stands for every agent.
    ///
    /// These stand for a pane item rather than a dock panel, so unlike
    /// `render_rail_panels` there is nothing to enumerate — the wiring the panel
    /// buttons get for free from `Panel::icon` is written out here instead.
    ///
    /// A left click toggles the agent `rail_agents.default_agent` names, the one
    /// used last unless set, since that is a choice someone already made. Every agent, and a new session of each, is behind the right
    /// button: a second session spends another CLI process, so only a deliberate
    /// choice should start one.
    pub(crate) fn render_rail_agents(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let agents = agent_ui::agent_marks()
            .filter(|(agent, _, _)| {
                crate::rail_visibility::rail_button_shown(
                    &crate::rail_visibility::agent_button_name(agent),
                    cx,
                )
            })
            .collect::<Vec<_>>();
        let open_agents = self.open_agent_ids(cx);
        let open_agents = open_agents
            .iter()
            .map(|agent| agent.as_ref())
            .collect::<Vec<_>>();
        let default_agent = self.current_rail_agent(&agents, &open_agents, cx);
        let settings = RailAgentsSettings::get_global(cx);
        let tiles = agents
            .iter()
            .map(|&(agent, icon, label)| AgentTile {
                agent,
                icon,
                label,
                is_open: open_agents.contains(&agent),
                is_default: default_agent.is_some_and(|(default, _, _)| default == agent),
                mode: launch_mode(
                    settings.default_agent,
                    self.last_agent,
                    agent,
                    settings.default_mode,
                ),
            })
            .collect::<Vec<_>>();
        let (agent, _, label) = default_agent?;
        // Lit only when the agent it stands for is open, in whichever pane.
        let is_active = open_agents.contains(&agent);
        let sidebar = cx.entity().downgrade();
        let toggle = ToggleAgent {
            agent: agent.to_string(),
        };
        let mode = launch_mode(
            settings.default_agent,
            self.last_agent,
            agent,
            settings.default_mode,
        );
        // Said on the button, so a click that will not ask first never looks
        // like one that will.
        let tooltip_meta = if skips_prompts(agent, mode, is_active) {
            "Starts without permission prompts. Right-click for all agents"
        } else {
            "Right-click for all agents"
        };

        Some(
            right_click_menu("rail-agents-grid")
                .anchor(Anchor::TopLeft)
                .attach(Anchor::TopRight)
                .menu({
                    let sidebar = sidebar.clone();
                    move |window, cx| {
                        let tiles = tiles.clone();
                        let sidebar = sidebar.clone();
                        cx.new(|cx| AgentsGrid::new(tiles, sidebar, window, cx))
                    }
                })
                // Built inside the trigger rather than outside: `IconButton` is
                // not `Clone`, and the trigger is called on every draw of the
                // menu's open and closed states alike.
                .trigger(move |_is_open, _window, _cx| {
                    let toggle = toggle.clone();
                    let sidebar = sidebar.clone();
                    rail_button("project-rail-agents", AGENTS_BUTTON_ICON)
                        .toggle_state(is_active)
                        .tooltip(move |_window, cx| {
                            Tooltip::with_meta(label, Some(&toggle), tooltip_meta, cx)
                        })
                        // Dispatch rather than opening the view directly: this body
                        // runs inside `Sidebar::update`, and opening a pane reaches
                        // back into the workspace. Same reasoning as
                        // `render_rail_footer`.
                        .on_click(move |_, window, cx| {
                            remember_agent(&sidebar, agent, cx);
                            window.dispatch_action(click_action(agent, mode, is_active), cx)
                        })
                })
                .into_any_element(),
        )
    }
}

pub(crate) fn remember_agent(sidebar: &WeakEntity<Sidebar>, agent: &'static str, cx: &mut App) {
    sidebar
        .update(cx, |sidebar, cx| {
            sidebar.last_agent = Some(agent);
            cx.notify();
        })
        .log_err();
}

/// One agent's right-click menu in the grid: a new session, and the same
/// session without its permission prompts where a flag for that is known.
///
/// Sized by its longest label with the design's 300px as the floor: a fixed
/// width cut "New Session Without Permission Prompts" short.
pub(crate) fn agent_menu(
    agent: &'static str,
    sidebar: WeakEntity<Sidebar>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    ContextMenu::build(window, cx, move |menu, _window, _cx| {
        let menu = menu
            .row_height(overlay::MENU_ITEM_HEIGHT_TALL)
            .min_width(rems_from_px(overlay::NEW_MENU_WIDTH).into())
            .item(session_entry(
                "New Session",
                IconName::Plus,
                Color::Default,
                NewAgent {
                    agent: agent.to_string(),
                    mode: None,
                    permission_prompts: PermissionPrompts::AsConfigured,
                },
                agent,
                &sidebar,
            ));
        // For this launch only: nothing is written down, and whatever the
        // checkout itself is set to is left exactly as it was. The persistent
        // form of this lives on the worktree row, where it belongs.
        if has_bypass_flag(agent) {
            menu.item(session_entry(
                "New Session Without Permission Prompts",
                IconName::FastForward,
                Color::Warning,
                NewAgent {
                    agent: agent.to_string(),
                    mode: None,
                    permission_prompts: PermissionPrompts::SkipOnce,
                },
                agent,
                &sidebar,
            ))
        } else {
            menu
        }
    })
}

fn session_entry(
    label: &'static str,
    icon: IconName,
    icon_color: Color,
    action: NewAgent,
    agent: &'static str,
    sidebar: &WeakEntity<Sidebar>,
) -> ContextMenuEntry {
    let sidebar = sidebar.clone();
    ContextMenuEntry::new(label)
        .icon(icon)
        .icon_color(icon_color)
        .icon_tile(true)
        .icon_position(IconPosition::Start)
        .handler(move |window, cx| {
            remember_agent(&sidebar, agent, cx);
            window.dispatch_action(Box::new(action.clone()), cx);
        })
}

#[cfg(test)]
mod tests {
    use crate::Sidebar;
    use crate::sidebar_tests::init_test;
    use agent_ui::AgentView;
    use fs::FakeFs;
    use gpui::{AppContext as _, TestAppContext};
    use project::Project;
    use zode_actions::agent::AgentViewMode;

    use workspace::MultiWorkspace;

    /// Reading the workspace from inside `Sidebar::render` is the re-entrancy trap
    /// that already crashed the rail's panel toggle once, and it only shows up on a
    /// real draw — building the element by hand misses it. The agent block dispatches
    /// into the workspace the same way, so it needs the same proof.
    #[gpui::test]
    async fn rail_draws_with_agent_buttons(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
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
    }

    /// The button reads `is_active` through `Sidebar::open_agent_ids` on every
    /// draw, so this exercises the one path the plain draw above never touches: a
    /// real agent tab standing in one of the workspace's panes at the moment the
    /// rail paints.
    #[gpui::test]
    async fn rail_draws_with_an_agent_already_open(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());

        workspace.update_in(cx, |workspace, window, cx| {
            AgentView::open(
                workspace,
                project::CLAUDE_CODE_AGENT_ID,
                Some(AgentViewMode::Terminal),
                window,
                cx,
            );
        });
        cx.run_until_parked();

        multi_workspace.update_in(cx, |mw, window, cx| {
            let mw_entity = cx.entity();
            let sidebar = cx.new(|cx| Sidebar::new(mw_entity, window, cx));
            mw.register_sidebar(sidebar, cx);
        });

        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }

    /// A left click opens an agent and never the grid; a right click opens the
    /// grid with one tile per agent, and a right click on a tile opens that
    /// agent's menu while the grid stays.
    ///
    /// The bounds check guards the layout trap `rail_item` already paid for:
    /// a shrink-wrapped trigger has no width, so nobody could click it.
    #[gpui::test]
    async fn a_right_click_opens_the_grid_and_a_tile_answers_the_right_button(
        cx: &mut TestAppContext,
    ) {
        let (_, cx) = crate::rail_test_support::two_projects(cx).await;
        let button = cx
            .debug_bounds("ICON-Sparkle")
            .expect("the rail must draw the Agents button");
        assert!(
            button.size.width > gpui::px(0.),
            "a shrink-wrapped button with no width is one nobody can click: {button:?}"
        );

        click_rail_button(cx);
        assert!(
            cx.debug_bounds(tile_selector(project::CLAUDE_CODE_AGENT_ID))
                .is_none(),
            "a left click opens the agent, not the grid"
        );

        open_grid(cx);
        for (agent, _, _) in agents() {
            assert!(
                cx.debug_bounds(tile_selector(agent)).is_some(),
                "the grid must draw a tile for {agent}"
            );
        }

        let tile = cx
            .debug_bounds(tile_selector(project::CLAUDE_CODE_AGENT_ID))
            .expect("a tile for Claude Code");
        right_click(tile.center(), cx);
        assert!(
            cx.debug_bounds("MENU_ITEM-New Session").is_some(),
            "a right click on a tile opens its menu"
        );
        assert!(
            cx.debug_bounds("MENU_ITEM-New Session Without Permission Prompts")
                .is_some(),
            "Claude Code has a flag to start without its prompts"
        );
        assert!(
            cx.debug_bounds(tile_selector(project::CLAUDE_CODE_AGENT_ID))
                .is_some(),
            "the grid stays open under the tile's menu"
        );
    }

    /// Leaked: `debug_bounds` takes a `'static` selector, and a test leaks a
    /// handful of short strings at most.
    fn tile_selector(agent: &str) -> &'static str {
        let label = project::builtin_agent(agent)
            .expect("a built-in agent")
            .display_name;
        format!("AGENT_TILE-{label}").leak()
    }

    fn right_click(position: gpui::Point<gpui::Pixels>, cx: &mut gpui::VisualTestContext) {
        use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent};
        cx.simulate_event(MouseDownEvent {
            position,
            modifiers: Modifiers::default(),
            button: MouseButton::Right,
            click_count: 1,
            first_mouse: false,
        });
        cx.simulate_event(MouseUpEvent {
            position,
            modifiers: Modifiers::default(),
            button: MouseButton::Right,
            click_count: 1,
        });
        cx.run_until_parked();
    }

    fn open_grid(cx: &mut gpui::VisualTestContext) {
        let button = cx
            .debug_bounds("ICON-Sparkle")
            .expect("the rail draws the Agents button");
        right_click(button.center(), cx);
    }

    fn click_rail_button(cx: &mut gpui::VisualTestContext) {
        let button = cx
            .debug_bounds("ICON-Sparkle")
            .expect("the rail draws the Agents button");
        cx.simulate_click(button.center(), gpui::Modifiers::default());
        cx.run_until_parked();
    }

    fn click_tile(agent: &str, cx: &mut gpui::VisualTestContext) {
        let tile = cx
            .debug_bounds(tile_selector(agent))
            .unwrap_or_else(|| panic!("the grid draws a tile for {agent}"));
        cx.simulate_click(tile.center(), gpui::Modifiers::default());
        cx.run_until_parked();
    }

    fn agents() -> Vec<super::RailAgent> {
        agent_ui::agent_marks().collect()
    }

    /// A left click toggles the agent used last; before any, the first listed, and
    /// an agent taken off the rail since is not remembered.
    #[gpui::test]
    async fn the_button_stands_for_the_agent_used_last(cx: &mut TestAppContext) {
        let (crate::rail_test_support::TwoProjects { sidebar, .. }, cx) =
            crate::rail_test_support::two_projects(cx).await;
        let all = agents();
        let second = all[1];
        let current = |sidebar: &gpui::Entity<Sidebar>,
                       shown: &[super::RailAgent],
                       cx: &mut gpui::VisualTestContext| {
            sidebar.read_with(cx, |sidebar, cx| sidebar.current_rail_agent(shown, &[], cx))
        };

        assert_eq!(current(&sidebar, &all, cx), Some(all[0]));

        sidebar.update(cx, |sidebar, _| sidebar.last_agent = Some(second.0));
        assert_eq!(current(&sidebar, &all, cx), Some(second));
        crate::rail_test_support::redraw(cx);
        assert!(
            cx.debug_bounds("ICON-Sparkle").is_some(),
            "the button wears the generic glyph"
        );
        assert!(
            cx.debug_bounds("ICON-AiOpenAi").is_none(),
            "and not the remembered agent's own"
        );
        assert!(cx.debug_bounds("ICON-AiClaude").is_none());

        let without_second = all
            .iter()
            .copied()
            .filter(|agent| agent.0 != second.0)
            .collect::<Vec<_>>();
        assert_eq!(current(&sidebar, &without_second, cx), Some(all[0]));
        assert_eq!(current(&sidebar, &[], cx), None);
    }

    /// An agent opened from somewhere else (the palette) is the one the button
    /// must stand for, so a click toggles that agent rather than the first one.
    /// The glyph is generic either way; what tells them apart is the agent id.
    #[gpui::test]
    async fn the_button_stands_for_an_agent_that_is_already_open(cx: &mut TestAppContext) {
        let (
            crate::rail_test_support::TwoProjects {
                multi_workspace,
                sidebar,
                ..
            },
            cx,
        ) = crate::rail_test_support::two_projects(cx).await;
        let all = agents();
        let other = all[1];
        let workspace = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());
        workspace.update_in(cx, |workspace, window, cx| {
            AgentView::open(
                workspace,
                other.0,
                Some(AgentViewMode::Terminal),
                window,
                cx,
            );
        });
        crate::rail_test_support::redraw(cx);

        let open = sidebar.read_with(cx, |sidebar, cx| sidebar.open_agent_ids(cx));
        assert_eq!(open, vec![gpui::SharedString::from(other.0)]);
        assert_eq!(
            super::represented_agent(None, &all, &[other.0]),
            Some(other)
        );
        assert!(
            cx.debug_bounds("ICON-Sparkle").is_some(),
            "the button wears the generic glyph"
        );
        assert!(
            cx.debug_bounds("ICON-AiOpenAi").is_none(),
            "and not the open agent's own"
        );
        assert!(cx.debug_bounds("ICON-AiClaude").is_none());
    }

    /// With several agents open the remembered one wins when it is among them;
    /// an agent that is not open never makes the button read as lit.
    #[test]
    fn the_represented_agent_is_one_that_is_open() {
        let all = agents();
        let (first, second) = (all[0], all[1]);
        let open_second = [second.0];
        let open_both = [first.0, second.0];

        assert_eq!(super::represented_agent(None, &all, &[]), Some(first));
        assert_eq!(
            super::represented_agent(None, &all, &open_second),
            Some(second)
        );
        assert_eq!(
            super::represented_agent(Some(first.0), &all, &open_second),
            Some(second),
            "a remembered agent that is closed yields to one that is open"
        );
        assert_eq!(
            super::represented_agent(Some(second.0), &all, &open_both),
            Some(second)
        );
        assert_eq!(
            super::represented_agent(Some(second.0), &all, &[]),
            Some(second),
            "with nothing open the remembered agent is the one to start"
        );
        assert_eq!(
            super::represented_agent(None, &all[..1], &open_second),
            Some(first),
            "an open agent hidden from the rail is not represented"
        );
    }

    /// Every agent's menu starts a new session; the entry that skips the
    /// permission prompts is there only for an agent with a known flag.
    #[gpui::test]
    async fn only_an_agent_with_a_flag_offers_to_skip_its_prompts(cx: &mut TestAppContext) {
        let (crate::rail_test_support::TwoProjects { sidebar, .. }, cx) =
            crate::rail_test_support::two_projects(cx).await;
        let mut with_flag = 0;
        let mut without_flag = 0;
        for (agent, _, _) in agents() {
            let menu =
                cx.update(|window, cx| super::agent_menu(agent, sidebar.downgrade(), window, cx));
            let labels = menu.read_with(cx, |menu: &ui::ContextMenu, _| menu.entry_labels());
            let offers_skip = labels
                .iter()
                .any(|label| label.as_ref() == "New Session Without Permission Prompts");
            assert!(
                labels.iter().any(|label| label.as_ref() == "New Session"),
                "{agent}: {labels:?}"
            );
            assert_eq!(
                offers_skip,
                super::has_bypass_flag(agent),
                "{agent}: {labels:?}"
            );
            if offers_skip {
                with_flag += 1;
            } else {
                without_flag += 1;
            }
        }
        assert!(with_flag > 0, "the test must cover an agent with a flag");
        assert!(without_flag > 0, "and one without (Pi never asks)");
    }

    /// Picking an entry makes that agent the one the grid raises.
    #[gpui::test]
    async fn starting_a_session_remembers_the_agent(cx: &mut TestAppContext) {
        let (crate::rail_test_support::TwoProjects { sidebar, .. }, cx) =
            crate::rail_test_support::two_projects(cx).await;
        let first = agents()[0].0;
        let menu =
            cx.update(|window, cx| super::agent_menu(first, sidebar.downgrade(), window, cx));
        cx.update(|window, cx| {
            assert!(ui::ContextMenu::activate_entry(
                &menu,
                "New Session",
                window,
                cx
            ));
        });
        assert_eq!(
            sidebar.read_with(cx, |sidebar, _| sidebar.last_agent),
            Some(first)
        );
    }

    fn agent(id: &str) -> super::RailAgent {
        agents()
            .into_iter()
            .find(|(agent, _, _)| *agent == id)
            .expect("a built-in agent")
    }

    /// The configured agent wins over the one used last and over one already
    /// open; "last used" keeps the old behaviour; an agent taken off the rail
    /// falls back to the old behaviour rather than to nothing.
    #[test]
    fn the_configured_agent_is_the_one_a_click_opens() {
        use settings::RailDefaultAgent;
        let all = agents();
        let claude = agent(project::CLAUDE_CODE_AGENT_ID);
        let codex = agent(project::CODEX_AGENT_ID);

        assert_eq!(
            super::clicked_agent(RailDefaultAgent::Codex, Some(claude.0), &all, &[claude.0]),
            Some(codex),
            "a configured agent outranks the remembered one and an open one"
        );
        assert_eq!(
            super::clicked_agent(RailDefaultAgent::LastUsed, Some(codex.0), &all, &[]),
            Some(codex),
            "last used is what the button did before the setting existed"
        );
        let without_codex = all
            .iter()
            .copied()
            .filter(|(id, _, _)| *id != codex.0)
            .collect::<Vec<_>>();
        assert_eq!(
            super::clicked_agent(RailDefaultAgent::Codex, None, &without_codex, &[]),
            Some(without_codex[0]),
            "an agent off the rail falls back to the first one on it"
        );
        assert_eq!(
            super::clicked_agent(RailDefaultAgent::Codex, Some(claude.0), &without_codex, &[]),
            Some(claude),
            "and to the one used last when there is one"
        );
        assert_eq!(
            super::clicked_agent(RailDefaultAgent::Claude, None, &[], &[]),
            None
        );
    }

    /// Every agent the rail can draw can be named in the setting, so the
    /// dropdown never lags behind the rail.
    #[test]
    fn every_rail_agent_has_a_setting_value() {
        use settings::RailDefaultAgent::{self, *};
        // A variant added later stops this compiling until it is listed below.
        let _listed = |choice: RailDefaultAgent| match choice {
            LastUsed | Claude | Codex | Antigravity | Copilot | Opencode | Droid | Pi | Gemini
            | Cursor | Amp | Goose | QwenCode => (),
        };
        let named = [
            LastUsed,
            Claude,
            Codex,
            Antigravity,
            Copilot,
            Opencode,
            Droid,
            Pi,
            Gemini,
            Cursor,
            Amp,
            Goose,
            QwenCode,
        ]
        .into_iter()
        .filter_map(super::configured_agent_id)
        .collect::<Vec<_>>();
        let on_the_rail = agents()
            .into_iter()
            .map(|(id, _, _)| id)
            .collect::<Vec<_>>();
        assert_eq!(named, on_the_rail);
    }

    /// The prompts are skipped only when the reader chose that, only for a new
    /// session, and only for an agent with a known flag. Anything else is the
    /// plain toggle the button always was.
    #[test]
    fn only_a_chosen_mode_starts_a_session_without_prompts() {
        use settings::RailAgentMode;
        use zode_actions::agent::{NewAgent, PermissionPrompts, ToggleAgent};
        let claude = project::CLAUDE_CODE_AGENT_ID;
        let toggle = |agent: &str| ToggleAgent {
            agent: agent.to_string(),
        };

        let plain = super::click_action(claude, RailAgentMode::Normal, false);
        assert!(plain.partial_eq(&toggle(claude)), "{plain:?}");

        let skipping = super::click_action(claude, RailAgentMode::WithoutPermissionPrompts, false);
        assert!(
            skipping.partial_eq(&NewAgent {
                agent: claude.to_string(),
                mode: None,
                permission_prompts: PermissionPrompts::SkipOnce,
            }),
            "{skipping:?}"
        );

        let open = super::click_action(claude, RailAgentMode::WithoutPermissionPrompts, true);
        assert!(
            open.partial_eq(&toggle(claude)),
            "an open session is shown as it is, never restarted: {open:?}"
        );

        let unknown = super::click_action("custom", RailAgentMode::WithoutPermissionPrompts, false);
        assert!(
            unknown.partial_eq(&toggle("custom")),
            "no flag known, so nothing to skip with: {unknown:?}"
        );
    }

    /// The chosen mode follows the agent it was chosen for, and no other.
    #[test]
    fn the_chosen_mode_belongs_to_the_chosen_agent() {
        use settings::{RailAgentMode, RailDefaultAgent};
        let claude = project::CLAUDE_CODE_AGENT_ID;
        let codex = project::CODEX_AGENT_ID;
        let skip = RailAgentMode::WithoutPermissionPrompts;
        let mode = |choice, last, agent| super::launch_mode(choice, last, agent, skip);

        assert_eq!(mode(RailDefaultAgent::Codex, None, codex), skip);
        assert_eq!(
            mode(RailDefaultAgent::Codex, Some(codex), claude),
            RailAgentMode::Normal,
            "a fallback for a configured agent off the rail"
        );
        assert_eq!(mode(RailDefaultAgent::LastUsed, Some(codex), codex), skip);
        assert_eq!(
            mode(RailDefaultAgent::LastUsed, None, claude),
            skip,
            "before anything was used, whichever the button stands for"
        );
        assert_eq!(
            mode(RailDefaultAgent::LastUsed, Some(codex), claude),
            RailAgentMode::Normal,
            "a fallback for a last-used agent off the rail"
        );
        assert_eq!(
            super::launch_mode(RailDefaultAgent::Codex, None, codex, RailAgentMode::Normal),
            RailAgentMode::Normal
        );
    }

    /// Out of the box the button keeps asking: skipping the prompts is never a
    /// default.
    #[gpui::test]
    async fn the_defaults_keep_the_prompts(cx: &mut TestAppContext) {
        use settings::Settings as _;
        init_test(cx);
        let defaults = cx.update(|cx| *super::RailAgentsSettings::get_global(cx));
        assert_eq!(defaults.default_agent, settings::RailDefaultAgent::LastUsed);
        assert_eq!(defaults.default_mode, settings::RailAgentMode::Normal);
    }

    /// Records every agent action the workspace receives, so a test can press
    /// the button the way a person does and see what it asked for.
    fn record_agent_actions(
        multi_workspace: &gpui::Entity<MultiWorkspace>,
        cx: &mut gpui::VisualTestContext,
    ) -> std::rc::Rc<std::cell::RefCell<Vec<Box<dyn gpui::Action>>>> {
        use zode_actions::agent::{NewAgent, ToggleAgent};
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::<Box<dyn gpui::Action>>::new()));
        let workspace = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());
        workspace.update(cx, |workspace, _| {
            let toggles = seen.clone();
            workspace.register_action(move |_, action: &ToggleAgent, _, _| {
                toggles.borrow_mut().push(Box::new(action.clone()));
            });
            let news = seen.clone();
            workspace.register_action(move |_, action: &NewAgent, _, _| {
                news.borrow_mut().push(Box::new(action.clone()));
            });
            let settings = seen.clone();
            workspace.register_action(move |_, action: &zode_actions::OpenSettingsAt, _, _| {
                settings.borrow_mut().push(Box::new(action.clone()));
            });
            let manage = seen.clone();
            workspace.register_action(
                move |_, action: &zode_actions::agent::ManageAgents, _, _| {
                    manage.borrow_mut().push(Box::new(action.clone()));
                },
            );
            let dashboard = seen.clone();
            workspace.register_action(
                move |_, action: &zode_actions::agent::OpenDashboard, _, _| {
                    dashboard.borrow_mut().push(Box::new(action.clone()));
                },
            );
        });
        seen
    }

    /// A left click on the button follows the settings: the agent chosen there,
    /// in the mode chosen there.
    #[gpui::test]
    async fn a_click_opens_the_configured_agent_in_the_configured_mode(cx: &mut TestAppContext) {
        use gpui::UpdateGlobal as _;
        use zode_actions::agent::{NewAgent, PermissionPrompts, ToggleAgent};
        let (
            crate::rail_test_support::TwoProjects {
                multi_workspace, ..
            },
            cx,
        ) = crate::rail_test_support::two_projects(cx).await;
        let seen = record_agent_actions(&multi_workspace, cx);

        click_rail_button(cx);
        assert!(
            seen.borrow()
                .last()
                .is_some_and(|action| action.partial_eq(&ToggleAgent {
                    agent: project::CLAUDE_CODE_AGENT_ID.to_string(),
                })),
            "out of the box the click toggles Claude Code: {:?}",
            seen.borrow()
        );

        cx.update(|_, cx| {
            settings::SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    let rail_agents = settings.workspace.rail_agents.get_or_insert_default();
                    rail_agents.default_agent = Some(settings::RailDefaultAgent::Codex);
                    rail_agents.default_mode =
                        Some(settings::RailAgentMode::WithoutPermissionPrompts);
                });
            });
        });
        crate::rail_test_support::redraw(cx);
        click_rail_button(cx);
        assert!(
            seen.borrow()
                .last()
                .is_some_and(|action| action.partial_eq(&NewAgent {
                    agent: project::CODEX_AGENT_ID.to_string(),
                    mode: None,
                    permission_prompts: PermissionPrompts::SkipOnce,
                })),
            "the configured agent, started without prompts: {:?}",
            seen.borrow()
        );
    }

    /// Skipping the prompts is chosen for the configured agent. When that agent
    /// is off the rail and the click falls back to another, the other one
    /// keeps asking: nobody chose to let it act unasked.
    #[gpui::test]
    async fn a_fallback_agent_keeps_its_prompts(cx: &mut TestAppContext) {
        use gpui::UpdateGlobal as _;
        use zode_actions::agent::ToggleAgent;
        let (
            crate::rail_test_support::TwoProjects {
                multi_workspace, ..
            },
            cx,
        ) = crate::rail_test_support::two_projects(cx).await;
        let seen = record_agent_actions(&multi_workspace, cx);

        cx.update(|_, cx| {
            settings::SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.workspace.hidden_rail_buttons =
                        Some(vec![crate::rail_visibility::agent_button_name(
                            project::CODEX_AGENT_ID,
                        )]);
                    let rail_agents = settings.workspace.rail_agents.get_or_insert_default();
                    rail_agents.default_agent = Some(settings::RailDefaultAgent::Codex);
                    rail_agents.default_mode =
                        Some(settings::RailAgentMode::WithoutPermissionPrompts);
                });
            });
        });
        crate::rail_test_support::redraw(cx);
        click_rail_button(cx);
        let stands_in = |seen: &std::rc::Rc<std::cell::RefCell<Vec<Box<dyn gpui::Action>>>>| {
            seen.borrow().last().is_some_and(|action| {
                action.partial_eq(&ToggleAgent {
                    agent: project::CLAUDE_CODE_AGENT_ID.to_string(),
                })
            })
        };
        assert!(
            stands_in(&seen),
            "Codex is off the rail, so the click falls back to Claude Code, \
             which was never chosen to skip its prompts: {:?}",
            seen.borrow()
        );

        seen.borrow_mut().clear();
        open_grid(cx);
        assert!(
            cx.debug_bounds(tile_selector(project::CODEX_AGENT_ID))
                .is_none(),
            "an agent hidden from the rail has no tile"
        );
        click_tile(project::CLAUDE_CODE_AGENT_ID, cx);
        assert!(
            stands_in(&seen),
            "and its tile asks too: {:?}",
            seen.borrow()
        );
        assert!(
            cx.debug_bounds(tile_selector(project::CLAUDE_CODE_AGENT_ID))
                .is_none(),
            "a click on a tile closes the grid"
        );
    }

    /// The grid ends with a way to the settings that decide which tile is
    /// raised and how it starts, and pressing it really opens them there.
    #[gpui::test]
    async fn the_grid_opens_the_agents_button_settings(cx: &mut TestAppContext) {
        let (
            crate::rail_test_support::TwoProjects {
                multi_workspace, ..
            },
            cx,
        ) = crate::rail_test_support::two_projects(cx).await;
        let seen = record_agent_actions(&multi_workspace, cx);
        open_grid(cx);
        let settings = cx
            .debug_bounds(crate::rail_agents_grid::SETTINGS_SELECTOR)
            .expect("the grid draws its settings button");
        cx.simulate_click(settings.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(
            seen.borrow()
                .iter()
                .any(|action| action.partial_eq(&zode_actions::OpenSettingsAt {
                    path: super::SETTINGS_PATH.to_string(),
                })),
            "the button must dispatch, not only label: {:?}",
            seen.borrow()
        );
    }

    /// The grid offers the dashboard of every open agent, and pressing it
    /// opens that and puts the grid away.
    #[gpui::test]
    async fn the_grid_opens_the_agent_dashboard(cx: &mut TestAppContext) {
        let (
            crate::rail_test_support::TwoProjects {
                multi_workspace, ..
            },
            cx,
        ) = crate::rail_test_support::two_projects(cx).await;
        let seen = record_agent_actions(&multi_workspace, cx);
        open_grid(cx);
        let dashboard = cx
            .debug_bounds(crate::rail_agents_grid::DASHBOARD_SELECTOR)
            .expect("the grid draws its dashboard button");
        cx.simulate_click(dashboard.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(
            seen.borrow()
                .iter()
                .any(|action| action.partial_eq(&zode_actions::agent::OpenDashboard)),
            "the button must dispatch, not only label: {:?}",
            seen.borrow()
        );
        assert!(
            cx.debug_bounds(tile_selector(project::CLAUDE_CODE_AGENT_ID))
                .is_none(),
            "and the grid closes"
        );
    }

    #[gpui::test]
    async fn the_grid_opens_the_agent_manager(cx: &mut TestAppContext) {
        let (
            crate::rail_test_support::TwoProjects {
                multi_workspace, ..
            },
            cx,
        ) = crate::rail_test_support::two_projects(cx).await;
        let seen = record_agent_actions(&multi_workspace, cx);
        open_grid(cx);
        let manage = cx
            .debug_bounds(crate::rail_agents_grid::MANAGE_SELECTOR)
            .expect("the grid draws its manage button");
        cx.simulate_click(manage.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(
            seen.borrow()
                .iter()
                .any(|action| action.partial_eq(&zode_actions::agent::ManageAgents)),
            "{:?}",
            seen.borrow()
        );
    }

    fn grid_is_open(cx: &mut gpui::VisualTestContext) -> bool {
        cx.debug_bounds(tile_selector(project::CLAUDE_CODE_AGENT_ID))
            .is_some()
    }

    fn open_tile_menu(cx: &mut gpui::VisualTestContext) {
        open_grid(cx);
        crate::rail_test_support::redraw(cx);
        let tile = cx
            .debug_bounds(tile_selector(project::CLAUDE_CODE_AGENT_ID))
            .expect("a tile for Claude Code");
        right_click(tile.center(), cx);
        crate::rail_test_support::redraw(cx);
        assert!(
            cx.debug_bounds("MENU_ITEM-New Session").is_some(),
            "the tile's menu is open"
        );
        assert!(
            grid_is_open(cx),
            "the grid stays open under the tile's menu"
        );
    }

    /// Escape in a tile's menu puts the whole grid away, not only the menu.
    #[gpui::test]
    async fn escape_in_a_tile_menu_closes_the_grid_too(cx: &mut TestAppContext) {
        let (_, cx) = crate::rail_test_support::two_projects(cx).await;
        open_tile_menu(cx);
        cx.dispatch_action(menu::Cancel);
        crate::rail_test_support::redraw(cx);
        assert!(cx.debug_bounds("MENU_ITEM-New Session").is_none());
        assert!(!grid_is_open(cx), "the grid closes with its tile's menu");
    }

    /// Picking from a tile's menu starts the session and closes the grid.
    #[gpui::test]
    async fn picking_from_a_tile_menu_closes_the_grid(cx: &mut TestAppContext) {
        let (
            crate::rail_test_support::TwoProjects {
                multi_workspace, ..
            },
            cx,
        ) = crate::rail_test_support::two_projects(cx).await;
        let seen = record_agent_actions(&multi_workspace, cx);
        open_tile_menu(cx);
        let entry = cx
            .debug_bounds("MENU_ITEM-New Session")
            .expect("the tile's menu offers a new session");
        cx.simulate_click(entry.center(), gpui::Modifiers::default());
        crate::rail_test_support::redraw(cx);
        assert!(
            seen.borrow()
                .iter()
                .any(|action| action.partial_eq(&zode_actions::agent::NewAgent {
                    agent: project::CLAUDE_CODE_AGENT_ID.to_string(),
                    mode: None,
                    permission_prompts: zode_actions::agent::PermissionPrompts::AsConfigured,
                })),
            "the entry starts a session: {:?}",
            seen.borrow()
        );
        assert!(!grid_is_open(cx), "and the grid closes");
    }

    /// Focus moving elsewhere -- a keyboard shortcut into a pane, another
    /// window's dock -- puts the grid away like a click outside it would.
    #[gpui::test]
    async fn the_grid_closes_when_focus_leaves_it(cx: &mut TestAppContext) {
        let (
            crate::rail_test_support::TwoProjects {
                multi_workspace, ..
            },
            cx,
        ) = crate::rail_test_support::two_projects(cx).await;
        open_grid(cx);
        crate::rail_test_support::redraw(cx);
        // The menu focuses the grid on the frame after next, which a test
        // window never draws; a press inside the grid focuses it as well.
        let tile = cx
            .debug_bounds(tile_selector(project::CLAUDE_CODE_AGENT_ID))
            .expect("a tile for Claude Code");
        cx.simulate_event(gpui::MouseDownEvent {
            position: tile.center(),
            modifiers: gpui::Modifiers::default(),
            button: gpui::MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        crate::rail_test_support::redraw(cx);
        assert!(grid_is_open(cx), "focusing the grid keeps it open");
        let pane = multi_workspace.read_with(cx, |multi_workspace, cx| {
            multi_workspace.workspace().read(cx).active_pane().clone()
        });
        cx.update(|window, cx| {
            use gpui::Focusable as _;
            let focus = pane.focus_handle(cx);
            window.focus(&focus, cx);
        });
        crate::rail_test_support::redraw(cx);
        assert!(!grid_is_open(cx), "focus left the grid, so it closes");
    }
}
