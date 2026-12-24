//! What the status bar draws for an agent with no fresh numbers: a place held
//! while its first answer is awaited, and a mark on numbers kept from before a
//! read that failed.

use gpui::Div;
use project::AgentId;
use ui::prelude::*;
use workspace::StatusBarSettings;

use crate::{SourceState, agent_icon, usage_is_shown};

/// The agents the user wants shown that no read has said anything about yet.
pub(crate) fn awaiting_first_answer<'a>(
    sources: &'a [SourceState],
    settings: &'a StatusBarSettings,
) -> impl Iterator<Item = &'a SourceState> {
    sources.iter().filter(move |source| {
        !source.absent
            && source.fetched_at.is_none()
            && source.reason.is_none()
            && usage_is_shown(source.agent.as_ref(), settings)
    })
}

pub(crate) fn render_placeholder(agent: &AgentId) -> Div {
    let selector = format!("agent-usage-loading-{}", agent.as_ref());
    h_flex()
        .debug_selector(move || selector)
        .gap_1()
        .child(
            Icon::new(agent_icon(agent))
                .size(IconSize::Small)
                .color(Color::Muted),
        )
        .child(
            Label::new("···")
                .size(LabelSize::Caption)
                .color(Color::Muted),
        )
}

pub(crate) fn render_stale_mark(agent: &AgentId) -> Div {
    let selector = format!("agent-usage-stale-{}", agent.as_ref());
    div().debug_selector(move || selector).child(
        Icon::new(IconName::Warning)
            .size(IconSize::XSmall)
            .color(Color::Muted),
    )
}
