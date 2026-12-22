//! The one table an id, an icon and a colour are read from, for every surface
//! that offers the built-in agents -- the rail, the scratch-window menu, and
//! the create-worktree form.
//!
//! Those three used to each hold their own copy of this list, and the copies
//! had already drifted: the rail said "Claude Code", the worktree form said
//! "Claude". A table cannot un-say something it was never asked to hold, so
//! the label is not here -- every consumer reads it from
//! `project::builtin_agent`, which is the one place it is written down.

use gpui::{App, Hsla};
use settings::{RailDefaultAgent, RegisterSetting, Settings};
use ui::{Color, IconName};
use workspace::Workspace;

use crate::AgentView;

#[derive(Clone, Copy, Debug, RegisterSetting)]
struct DefaultAgent(RailDefaultAgent);

impl Settings for DefaultAgent {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let rail_agents = content.workspace.rail_agents.as_ref();
        Self(
            rail_agents
                .and_then(|rail_agents| rail_agents.default_agent)
                .unwrap_or_default(),
        )
    }
}

/// The agent id a setting value names, or `None` for "the one used last".
pub fn configured_agent_id(choice: RailDefaultAgent) -> Option<&'static str> {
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

/// The agent to start in `workspace` for a user who asked for one without
/// saying which: the one the settings name, else one that has a tab here, else
/// the first there is.
pub fn agent_to_start(workspace: &Workspace, cx: &App) -> Option<&'static str> {
    let configured = DefaultAgent::try_get(cx).and_then(|choice| configured_agent_id(choice.0));
    let offered = |id: &str| {
        project::offered_agents()
            .map(|builtin| builtin.id)
            .find(|offered| *offered == id)
    };
    configured
        .and_then(offered)
        .or_else(|| {
            let active = workspace.active_item_as::<AgentView>(cx);
            active
                .into_iter()
                .chain(workspace.items_of_type::<AgentView>(cx))
                .find_map(|view| offered(view.read(cx).agent_id().0.as_ref()))
        })
        .or_else(|| project::offered_agents().next().map(|builtin| builtin.id))
}

/// The mark one built-in agent is drawn with.
///
/// Only what `project` cannot carry. `project` sits below `icons` in the crate
/// graph, so the id, the display name and the install line live there while the
/// glyph and the hue live here. There is deliberately no `label` field: every
/// consumer reads the name from `project::builtin_agent`, which is what stops
/// the two tables disagreeing about what an agent is called. They already did --
/// the rail said "Claude Code" while the worktree form said "Claude".
pub struct AgentMark {
    pub id: &'static str,
    pub icon: IconName,
    /// Packed rgb rather than `Hsla`, because `Hsla` has no const constructor
    /// and this table has to be a `const`.
    pub color: u32,
}

/// The built-in agents, in rail order.
///
/// A linear scan over a dozen entries, run once per drawn agent mark, is the case
/// `CLAUDE.md` asks to leave alone rather than promoting to a `HashMap` -- a
/// small, bounded collection with no repeated-lookup pressure behind it.
const AGENT_MARKS: &[AgentMark] = &[
    AgentMark {
        id: project::CLAUDE_CODE_AGENT_ID,
        icon: IconName::AiClaude,
        // Anthropic's clay orange.
        color: 0xD97757,
    },
    AgentMark {
        id: project::CODEX_AGENT_ID,
        icon: IconName::AiOpenAi,
        // OpenAI's green.
        color: 0x10A37F,
    },
    AgentMark {
        id: project::ANTIGRAVITY_AGENT_ID,
        icon: IconName::AiAntigravity,
        color: 0x4285F4,
    },
    AgentMark {
        id: project::COPILOT_AGENT_ID,
        icon: IconName::AiCopilot,
        // GitHub's mark is monochrome, so this is a chosen hue rather than a
        // brand one -- picked to stay apart from the other three.
        color: 0x8957E5,
    },
    AgentMark {
        id: project::OPENCODE_AGENT_ID,
        icon: IconName::AiOpencode,
        // The square from opencode.ai's favicon, which is monochrome, so like
        // Copilot's this is a chosen hue rather than a brand one -- picked to
        // stay apart from the four above.
        color: 0xE8A33D,
    },
    // Factory's Droid glyph and pi.dev's favicon. Both makers draw them in a
    // single colour, so these hues are picked to stay apart from the five
    // above. Droid's glyph is white on a black square in its own art; an icon
    // here is a one-colour mask, so only the glyph is kept.
    AgentMark {
        id: project::DROID_AGENT_ID,
        icon: IconName::AiDroid,
        color: 0xE5484D,
    },
    AgentMark {
        id: project::PI_AGENT_ID,
        icon: IconName::AiPi,
        color: 0x3DB9CF,
    },
    // The vendors' own marks, drawn as one-colour masks. Amp's and Qwen's own
    // hues sit on top of Droid's red and Copilot's purple, and Cursor and goose
    // draw theirs in black, so these hues are picked to stay apart from the
    // seven above.
    AgentMark {
        id: project::GEMINI_AGENT_ID,
        icon: IconName::AiGemini,
        color: 0xD6609E,
    },
    AgentMark {
        id: project::CURSOR_AGENT_ID,
        icon: IconName::AiCursor,
        color: 0x4CC35A,
    },
    AgentMark {
        id: project::AMP_AGENT_ID,
        icon: IconName::AiAmp,
        color: 0xD9C23B,
    },
    AgentMark {
        id: project::GOOSE_AGENT_ID,
        icon: IconName::AiGoose,
        color: 0x86C43B,
    },
    AgentMark {
        id: project::QWEN_CODE_AGENT_ID,
        icon: IconName::AiQwen,
        color: 0xB45CE0,
    },
    // The agents of `project::MORE_AGENTS`. Most have no one-colour mark to
    // reuse, so they wear their initials, and the hues are spread evenly rather
    // than taken from the vendors.
    AgentMark {
        id: "aider",
        icon: IconName::AiAider,
        color: 0xD16161,
    },
    AgentMark {
        id: "ante",
        icon: IconName::AiAnte,
        color: 0x6182D1,
    },
    AgentMark {
        id: "auggie",
        icon: IconName::AiAuggie,
        color: 0xA2D161,
    },
    AgentMark {
        id: "autohand",
        icon: IconName::AiAutohand,
        color: 0xD161C3,
    },
    AgentMark {
        id: "cline",
        icon: IconName::AiCline,
        color: 0x61D1BE,
    },
    AgentMark {
        id: "codebuddy",
        icon: IconName::AiCodebuddy,
        color: 0xD19E61,
    },
    AgentMark {
        id: "command-code",
        icon: IconName::AiCommandCode,
        color: 0x7D61D1,
    },
    AgentMark {
        id: "continue",
        icon: IconName::AiContinue,
        color: 0x66D161,
    },
    AgentMark {
        id: "crush",
        icon: IconName::AiCrush,
        color: 0xD16186,
    },
    AgentMark {
        id: "devin",
        icon: IconName::AiDevin,
        color: 0x61A7D1,
    },
    AgentMark {
        id: "freebuff",
        icon: IconName::AiFreebuff,
        color: 0xC8D161,
    },
    AgentMark {
        id: "grok",
        icon: IconName::AiGrok,
        color: 0xBA61D1,
    },
    AgentMark {
        id: "hermes",
        icon: IconName::AiHermes,
        color: 0x61D199,
    },
    AgentMark {
        id: "kilo",
        icon: IconName::AiKilo,
        color: 0xD17861,
    },
    AgentMark {
        id: "kimi",
        icon: IconName::AiKimi,
        color: 0x616AD1,
    },
    AgentMark {
        id: "kiro",
        icon: IconName::AiKiro,
        color: 0x8BD161,
    },
    AgentMark {
        id: "mimo-code",
        icon: IconName::AiMimoCode,
        color: 0xD161AC,
    },
    AgentMark {
        id: "minimax-code",
        icon: IconName::AiMinimaxCode,
        color: 0x61CDD1,
    },
    AgentMark {
        id: "mistral-vibe",
        icon: IconName::AiMistralVibe,
        color: 0xD1B561,
    },
    AgentMark {
        id: "muse",
        icon: IconName::AiMuse,
        color: 0x9461D1,
    },
    AgentMark {
        id: "omp",
        icon: IconName::AiOmp,
        color: 0x61D173,
    },
    AgentMark {
        id: "openclaude",
        icon: IconName::AiOpenclaude,
        color: 0xD1616F,
    },
    AgentMark {
        id: "openclaw",
        icon: IconName::AiOpenclaw,
        color: 0x6190D1,
    },
    AgentMark {
        id: "prime-agent",
        icon: IconName::AiPrimeAgent,
        color: 0xB1D161,
    },
    AgentMark {
        id: "qoder",
        icon: IconName::AiQoder,
        color: 0xD161D1,
    },
    AgentMark {
        id: "reasonix",
        icon: IconName::AiReasonix,
        color: 0x61D1B0,
    },
    AgentMark {
        id: "rovo",
        icon: IconName::AiRovo,
        color: 0xD18F61,
    },
];

/// Every agent a surface should offer, in rail order: the id, its glyph, and
/// the name `project` records for it. See [`project::offered_agents`].
pub fn agent_marks() -> impl Iterator<Item = (&'static str, IconName, &'static str)> {
    project::offered_agents()
        .map(|builtin| (builtin.id, agent_icon(builtin.id), builtin.display_name))
}

/// The rail draws hard-coded buttons for the built-in agents, and the tab has to
/// carry the same glyph. A lookup through this table rather than
/// `AgentServerStore`: `project` cannot depend on the icon crate, and adding an
/// agent is a deliberate choice of icon, not something to be derived.
pub fn agent_icon(agent: &str) -> IconName {
    AGENT_MARKS
        .iter()
        .find(|mark| mark.id == agent)
        .map_or(IconName::Sparkle, |mark| mark.icon)
}

/// The vendor's own colour for an agent's mark.
///
/// A brand colour is the one case where detaching from the theme is right:
/// Claude's orange is Claude's orange on a light theme and a dark one, and
/// recolouring it by theme would make the mark stop being the mark. Everything
/// else in this crate uses semantic `Color` variants.
pub fn agent_color(agent: &str) -> Hsla {
    AGENT_MARKS
        .iter()
        .find(|mark| mark.id == agent)
        .map_or(gpui::rgb(0x9A9A9A).into(), |mark| {
            gpui::rgb(mark.color).into()
        })
}

/// The colour an agent's mark moves in while it answers.
///
/// `agent_color`'s grey suits a still mark, but a moving mark in that grey would
/// say "working" in the colour the worktree panel uses for "gone". `Accent` is
/// what every agent's spinner used before, so an unknown agent keeps that hue.
pub fn agent_working_color(agent: &str) -> Color {
    AGENT_MARKS
        .iter()
        .find(|mark| mark.id == agent)
        .map_or(Color::Accent, |mark| {
            Color::Custom(gpui::rgb(mark.color).into())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every mark must name an agent the store actually knows about, or the
    /// click resolves to nothing and the user gets a button that does nothing.
    #[test]
    fn every_agent_mark_is_a_registered_builtin() {
        for mark in AGENT_MARKS {
            assert!(
                project::builtin_agent(mark.id).is_some(),
                "the roster draws `{}`, which no built-in agent claims",
                mark.id
            );
        }
    }

    /// The reverse of the guard above: a builtin with no mark is how an agent
    /// would be half-added -- registered in `project` but invisible on every
    /// surface that reads this table.
    #[test]
    fn every_builtin_has_exactly_one_agent_mark() {
        for builtin in project::known_agents() {
            let count = AGENT_MARKS
                .iter()
                .filter(|mark| mark.id == builtin.id)
                .count();
            assert_eq!(
                count, 1,
                "`{}` must have exactly one row in AGENT_MARKS, found {count}",
                builtin.id
            );
        }
    }

    /// `agent_icon` and `agent_color` fall back to the placeholder mark for an
    /// id no built-in claims, rather than panicking on it.
    #[test]
    fn unknown_agent_falls_back_to_the_placeholder_mark() {
        assert_eq!(agent_icon("not-a-real-agent"), IconName::Sparkle);
        assert_eq!(agent_color("not-a-real-agent"), gpui::rgb(0x9A9A9A).into());
        assert_eq!(agent_working_color("not-a-real-agent"), Color::Accent);
        assert_eq!(
            agent_working_color(project::CLAUDE_CODE_AGENT_ID),
            Color::Custom(gpui::rgb(0xD97757).into())
        );
    }
}
