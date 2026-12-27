//! The agents read from this machine alone, one row each: what one is called,
//! how it is switched and who reads it. Adding an agent is a row here, its
//! reader's module and its toggle's setting.

use std::sync::Arc;

use futures::{FutureExt as _, future::BoxFuture};
use gpui::BackgroundExecutor;
use i18n::mark;
use ui::IconName;
use workspace::StatusBarSettings;

use crate::{
    Outcome, antigravity, copilot, cursor, deepseek, gemini, grok, kimi, minimax, mistral_vibe,
    muse, opencode_go,
    status_bar_items::{CLAUDE_ITEM, CODEX_ITEM, ToggleableItem},
    usage_machine::Handed,
    zcode,
};

/// Everything that differs between one of these agents and the next.
pub(crate) struct UsageAgent {
    pub(crate) id: &'static str,
    pub(crate) name: &'static str,
    /// What a line about spend beyond its plan calls it.
    pub(crate) short_name: &'static str,
    pub(crate) icon: IconName,
    /// Its row in the right-click menu, which reads and writes its setting.
    pub(crate) toggle: ToggleableItem,
    /// Read again by itself after a failure, without waiting for the next read
    /// of everything.
    pub(crate) retried_alone: bool,
    pub(crate) reader: Reader,
}

/// What a read reaches its provider through.
pub(crate) struct Reach {
    pub(crate) http_client: Arc<dyn http_client::HttpClient>,
    pub(crate) executor: BackgroundExecutor,
    /// The user's opt-in to reading Cursor's sign-in from the macOS keychain,
    /// which raises a system prompt the first time.
    pub(crate) cursor_keychain: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum Reader {
    /// Finds this machine's folders and CLIs for itself, so nothing can stand
    /// in for them and a test build never starts it.
    Own(fn(Reach) -> BoxFuture<'static, Outcome>),
    /// Reads what it is handed: a machine, the options and the secrets saved
    /// for it under these names. It is not started without them.
    Handed {
        secrets: &'static [&'static str],
        read: fn(Reach, Handed) -> BoxFuture<'static, Outcome>,
    },
}

/// The agents that only have a quota to show: none is one Zode can launch.
pub const DEEPSEEK_AGENT_ID: &str = "deepseek";
pub const ZCODE_AGENT_ID: &str = "zcode";
pub const MINIMAX_AGENT_ID: &str = "minimax";
pub(crate) const GROK_AGENT_ID: &str = "grok";
pub(crate) const KIMI_AGENT_ID: &str = "kimi";
pub(crate) const MISTRAL_VIBE_AGENT_ID: &str = "mistral-vibe";
pub(crate) const MUSE_AGENT_ID: &str = "muse";

/// The one table. The rows are in the menu's order, which is Orca's.
macro_rules! usage_agents {
    ($($agent:ident => $row:expr,)+) => {
        /// The agents whose quota is read only from this machine's own files and
        /// CLIs. A remote host's are never read: nothing on the far side has been
        /// taught to answer for them, so there they stay absent.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub(crate) enum LocalAgent {
            $($agent,)+
        }

        impl LocalAgent {
            pub(crate) const ALL: [Self; [$(Self::$agent),+].len()] = [$(Self::$agent),+];

            pub(crate) fn row(self) -> &'static UsageAgent {
                match self {
                    $(Self::$agent => {
                        const ROW: UsageAgent = $row;
                        &ROW
                    })+
                }
            }
        }

        /// The whole right-click menu, in the order it is drawn.
        pub(crate) const TOGGLEABLE_ITEMS: &[ToggleableItem] = &[CLAUDE_ITEM, CODEX_ITEM, $({
            const ROW: UsageAgent = $row;
            ROW.toggle
        }),+];
    };
}

usage_agents! {
    Gemini => UsageAgent {
        id: project::GEMINI_AGENT_ID,
        name: "Gemini",
        short_name: "Gemini",
        icon: IconName::AiGemini,
        toggle: ToggleableItem {
            label: mark("Gemini Usage"),
            read: |settings| settings.gemini_usage_button,
            write: |content, on| {
 content.change_first_usage_button(|content| content.gemini_usage_button = Some(on)) },
        },
        retried_alone: false,
        reader: Reader::Own(|reach| gemini::fetch(reach.http_client, reach.executor).boxed()),
    },
    Antigravity => UsageAgent {
        id: project::ANTIGRAVITY_AGENT_ID,
        name: "Antigravity",
        short_name: "Antigravity",
        icon: IconName::AiAntigravity,
        toggle: ToggleableItem {
            label: mark("Antigravity Usage"),
            read: |settings| settings.antigravity_usage_button,
            write: |content, on| {
 content.change_first_usage_button(|content| content.antigravity_usage_button = Some(on)) },
        },
        retried_alone: true,
        reader: Reader::Own(|reach| antigravity::fetch(reach.executor).boxed()),
    },
    OpenCodeGo => UsageAgent {
        id: project::OPENCODE_AGENT_ID,
        name: "OpenCode Go",
        // Its spend covers every provider it bills, not only Go.
        short_name: "OpenCode",
        icon: IconName::AiOpencode,
        toggle: ToggleableItem {
            label: mark("OpenCode Go Usage"),
            read: |settings| settings.opencode_go_usage_button,
            write: |content, on| {
 content.change_first_usage_button(|content| content.opencode_go_usage_button = Some(on)) },
        },
        retried_alone: false,
        reader: Reader::Handed {
            secrets: opencode_go::SECRETS,
            read: opencode_go::fetch,
        },
    },
    Kimi => UsageAgent {
        id: KIMI_AGENT_ID,
        name: "Kimi",
        short_name: "Kimi",
        icon: IconName::AiKimi,
        toggle: ToggleableItem {
            label: mark("Kimi Usage"),
            read: |settings| settings.kimi_usage_button,
            write: |content, on| content.kimi_usage_button = Some(on),
        },
        retried_alone: true,
        reader: Reader::Handed {
            secrets: &[],
            read: kimi::fetch,
        },
    },
    MiniMax => UsageAgent {
        id: MINIMAX_AGENT_ID,
        name: "MiniMax",
        short_name: "MiniMax",
        icon: IconName::AiMinimaxCode,
        toggle: ToggleableItem {
            label: mark("MiniMax Usage"),
            read: |settings| settings.minimax_usage_button,
            write: |content, on| content.minimax_usage_button = Some(on),
        },
        retried_alone: false,
        reader: Reader::Handed {
            secrets: minimax::SECRETS,
            read: minimax::fetch,
        },
    },
    Grok => UsageAgent {
        id: GROK_AGENT_ID,
        name: "Grok",
        short_name: "Grok",
        icon: IconName::AiGrok,
        toggle: ToggleableItem {
            label: mark("Grok Usage"),
            read: |settings| settings.grok_usage_button,
            write: |content, on| content.grok_usage_button = Some(on),
        },
        retried_alone: true,
        reader: Reader::Handed {
            secrets: &[],
            read: grok::fetch,
        },
    },
    ZCode => UsageAgent {
        id: ZCODE_AGENT_ID,
        name: "ZCode",
        short_name: "ZCode",
        icon: IconName::AiZcode,
        toggle: ToggleableItem {
            label: mark("ZCode Usage"),
            read: |settings| settings.zcode_usage_button,
            write: |content, on| content.zcode_usage_button = Some(on),
        },
        retried_alone: false,
        reader: Reader::Handed {
            secrets: zcode::SECRETS,
            read: zcode::fetch,
        },
    },
    Muse => UsageAgent {
        id: MUSE_AGENT_ID,
        name: "Muse",
        short_name: "Muse",
        icon: IconName::AiMuse,
        toggle: ToggleableItem {
            label: mark("Muse Usage"),
            read: |settings| settings.muse_usage_button,
            write: |content, on| content.muse_usage_button = Some(on),
        },
        retried_alone: false,
        reader: Reader::Handed {
            secrets: &[],
            read: muse::fetch,
        },
    },
    MistralVibe => UsageAgent {
        id: MISTRAL_VIBE_AGENT_ID,
        name: "Mistral Vibe",
        short_name: "Mistral Vibe",
        icon: IconName::AiMistralVibe,
        toggle: ToggleableItem {
            label: mark("Mistral Vibe Usage"),
            read: |settings| settings.mistral_vibe_usage_button,
            write: |content, on| content.mistral_vibe_usage_button = Some(on),
        },
        retried_alone: false,
        reader: Reader::Handed {
            secrets: &[],
            read: mistral_vibe::fetch,
        },
    },
    Cursor => UsageAgent {
        id: project::CURSOR_AGENT_ID,
        name: "Cursor",
        short_name: "Cursor",
        icon: IconName::AiCursor,
        toggle: ToggleableItem {
            label: mark("Cursor Usage"),
            read: |settings| settings.cursor_usage_button,
            write: |content, on| {
 content.change_first_usage_button(|content| content.cursor_usage_button = Some(on)) },
        },
        retried_alone: false,
        reader: Reader::Own(|reach| {
            cursor::fetch(reach.http_client, reach.executor, reach.cursor_keychain).boxed()
        }),
    },
    Copilot => UsageAgent {
        id: project::COPILOT_AGENT_ID,
        name: "Copilot",
        short_name: "Copilot",
        icon: IconName::AiCopilot,
        toggle: ToggleableItem {
            label: mark("Copilot Usage"),
            read: |settings| settings.copilot_usage_button,
            write: |content, on| {
 content.change_first_usage_button(|content| content.copilot_usage_button = Some(on)) },
        },
        retried_alone: false,
        reader: Reader::Own(|reach| copilot::fetch(reach.executor).boxed()),
    },
    DeepSeek => UsageAgent {
        id: DEEPSEEK_AGENT_ID,
        name: "DeepSeek",
        short_name: "DeepSeek",
        icon: IconName::AiDeepseek,
        toggle: ToggleableItem {
            label: mark("DeepSeek Balance"),
            read: |settings| settings.deepseek_usage_button,
            write: |content, on| content.deepseek_usage_button = Some(on),
        },
        retried_alone: false,
        reader: Reader::Handed {
            secrets: deepseek::SECRETS,
            read: deepseek::fetch,
        },
    },
}

impl LocalAgent {
    pub(crate) fn named(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|agent| agent.row().id == id)
    }

    /// The agents the user wants read.
    pub(crate) fn shown(settings: &StatusBarSettings) -> Vec<Self> {
        Self::ALL
            .into_iter()
            .filter(|agent| (agent.row().toggle.read)(settings))
            .collect()
    }
}
