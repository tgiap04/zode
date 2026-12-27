//! What the status bar shows while no agent is set up: a way to set one up,
//! and a way to put the offer away. Ported from Orca's
//! `StatusBarUsageEmptyCta.tsx` (MIT).

use std::path::{Path, PathBuf};

use agent_toolkit::accounts::{Accounts, Provider};
use chrono::{DateTime, Utc};
use db::kvp::Dismissable;
use gpui::{Action as _, FontWeight, Global};
use i18n::t;
use project::AgentId;
use ui::{ButtonLike, prelude::*, tooltip_container};
use workspace::StatusBarSettings;

use crate::{
    SourceState,
    status_bar_items::TOGGLEABLE_ITEMS,
    usage_chips::{ChipOptions, ChipWidth, chip},
    usage_status_copy::SWITCHED_OFF,
};

/// Whether every agent has been asked and nothing says one is set up, shown on
/// the bar or switched off: an agent someone chose not to see is set up all the
/// same. Zode does not read a switched-off agent, so only an account saved for
/// it, or its CLI's sign-in file in `signed_in`, can say that it is.
pub(crate) fn nothing_set_up(
    sources: &[SourceState],
    settings: &StatusBarSettings,
    options: &ChipOptions,
    signed_in: &[AgentId],
    now: DateTime<Utc>,
    has_read: bool,
    fetching: bool,
) -> bool {
    has_read
        && !fetching
        // With every agent switched off the whole item is off the bar.
        && TOGGLEABLE_ITEMS.iter().any(|item| (item.read)(settings))
        && sources.iter().all(|source| {
            if source
                .failure
                .as_ref()
                .is_some_and(|failure| failure.message.as_str() == SWITCHED_OFF)
            {
                return !options.saved.contains(&source.agent)
                    && !signed_in.contains(&source.agent);
            }
            let asked = source.absent || source.fetched_at.is_some() || source.failure.is_some();
            asked && chip(source, options, now, ChipWidth::Full).is_none()
        })
}

/// The agents with an account saved in the accounts file at `file`.
pub(crate) fn saved_agents(file: &Path) -> anyhow::Result<Vec<AgentId>> {
    let accounts: Accounts = agent_toolkit::store::load(file)?;
    Ok([
        (Provider::Claude, project::CLAUDE_CODE_AGENT_ID),
        (Provider::Codex, project::CODEX_AGENT_ID),
    ]
    .into_iter()
    .filter(|(provider, _)| accounts.of(*provider).next().is_some())
    .map(|(_, agent)| AgentId::new(agent.to_string()))
    .collect())
}

/// Where this machine says which agents are set up.
#[derive(Clone)]
pub(crate) struct SetupFiles {
    pub(crate) accounts: PathBuf,
    pub(crate) claude_home: PathBuf,
    pub(crate) codex_home: PathBuf,
}

pub(crate) struct SetupFound {
    pub(crate) saved: anyhow::Result<Vec<AgentId>>,
    /// The agents whose CLI has a sign-in file.
    pub(crate) signed_in: Vec<AgentId>,
}

impl SetupFiles {
    pub(crate) fn of_the_user() -> Self {
        Self {
            accounts: agent_toolkit::accounts::file(),
            claude_home: Provider::Claude.default_home(),
            codex_home: Provider::Codex.default_home(),
        }
    }

    /// Reads the saved accounts and looks for each CLI's sign-in file, whose
    /// contents are never read.
    pub(crate) fn look(&self) -> SetupFound {
        let signed_in = [
            (
                self.claude_home.join(".credentials.json"),
                project::CLAUDE_CODE_AGENT_ID,
            ),
            (self.codex_home.join("auth.json"), project::CODEX_AGENT_ID),
        ]
        .into_iter()
        .filter(|(file, _)| file.is_file())
        .map(|(_, agent)| AgentId::new(agent.to_string()))
        .collect();
        SetupFound {
            saved: saved_agents(&self.accounts),
            signed_in,
        }
    }
}

/// Whether the offer was put away. Kept here as well as in the database, so
/// that every window's bar reads one answer without reading it on each draw.
pub(crate) struct SetupOffer {
    pub(crate) dismissed: bool,
}

impl Global for SetupOffer {}

impl Dismissable for SetupOffer {
    const KEY: &'static str = "agent-usage-setup-offer-dismissed";
}

impl SetupOffer {
    /// Reads the answer kept from before, if no bar has yet.
    pub(crate) fn load(cx: &mut App) {
        if !cx.has_global::<Self>() {
            let dismissed = Self::dismissed(cx);
            cx.set_global(Self { dismissed });
        }
    }

    /// Puts the offer away for good. The agents' own switches are left as they
    /// are, so that one set up later shows.
    fn dismiss(cx: &mut App) {
        cx.set_global(Self { dismissed: true });
        Self::set_dismissed(true, cx);
    }
}

fn open_accounts(window: &mut Window, cx: &mut App) {
    window.dispatch_action(zode_actions::agent::ManageAgents.boxed_clone(), cx);
}

/// The button on the bar; the card with the rest opens on hover.
pub(crate) fn render_empty_state() -> impl IntoElement {
    div()
        .debug_selector(|| "agent-usage-empty".to_string())
        .child(
            ButtonLike::new("agent-usage-empty")
                .style(ButtonStyle::Subtle)
                .size(ButtonSize::None)
                .hoverable_tooltip(|_window, cx| cx.new(|_| EmptyStateCard).into())
                .on_click(|_, window, cx| open_accounts(window, cx))
                .child(
                    h_flex()
                        .gap_1p5()
                        .px(px(6.))
                        .child(
                            Icon::new(IconName::SignalHigh)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        )
                        .child(
                            Label::new(t("Configure usage tracking"))
                                .size(LabelSize::Caption)
                                .color(Color::Muted),
                        ),
                ),
        )
}

/// The marks of the agents whose usage can be read, as far as they have one.
const SUPPORTED: [IconName; 4] = [
    IconName::AiClaude,
    IconName::AiOpenAi,
    IconName::AiGemini,
    IconName::AiOpencode,
];

struct EmptyStateCard;

impl Render for EmptyStateCard {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        tooltip_container(cx, |card, _| {
            card.w(px(260.))
                .gap_2()
                .font_weight(FontWeight::NORMAL)
                .child(Label::new(t("Agent usage limits")).weight(FontWeight::SEMIBOLD))
                .child(
                    Label::new(t(
                        "Connect your AI provider accounts to see their usage in real time \
                         and easily switch between accounts.",
                    ))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
                )
                .child(
                    h_flex()
                        .gap_1p5()
                        .child(
                            Label::new(t("Supports:"))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                        .children(SUPPORTED.map(|icon| {
                            Icon::new(icon).size(IconSize::XSmall).color(Color::Muted)
                        })),
                )
                .child(
                    Button::new("agent-usage-connect", t("Connect an account"))
                        .style(ButtonStyle::Filled)
                        .full_width()
                        .on_click(|_, window, cx| open_accounts(window, cx)),
                )
                .child(
                    div()
                        .debug_selector(|| "agent-usage-hide".to_string())
                        .child(
                            Button::new("agent-usage-hide", t("Hide from status bar"))
                                .style(ButtonStyle::Subtle)
                                .full_width()
                                .on_click(|_, _, cx| SetupOffer::dismiss(cx)),
                        ),
                )
        })
    }
}

#[cfg(test)]
#[path = "usage_empty_state_tests.rs"]
mod tests;
