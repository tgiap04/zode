//! What a settings card says of one of the agents read with a saved key, and
//! the way to ask for it again.

use chrono::{Local, Utc};
use gpui::{AnyElement, App};
use project::AgentId;
use ui::prelude::*;
use workspace::{StatusBarSettings, item::Settings as _};

use crate::{
    SourceState,
    usage_agents::LocalAgent,
    usage_detail::{CardBody, card},
    usage_panel::detail_body,
    usage_parts::machine_variable,
    usage_roster::is_signed_out,
    usage_store::{GlobalAgentUsageStore, saved_keys::SavedSecret},
};

const DEEPSEEK_VARIABLE: &str = "DEEPSEEK_API_KEY";

/// What the last read says of an agent's own sign-in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceStanding {
    /// Nothing has answered, or what did does not say.
    Unknown,
    SignedOut,
    SignedIn,
}

/// What is known of one agent's usage.
pub struct UsageSource {
    pub(crate) source: SourceState,
    reading: bool,
    /// Nothing has answered for it.
    unread: bool,
    switched_off: Option<&'static str>,
}

/// What is known of `agent`, `None` where no usage is kept at all.
pub fn usage_source(agent: &str, cx: &App) -> Option<UsageSource> {
    let store = cx.try_global::<GlobalAgentUsageStore>()?.0.read(cx);
    let local = LocalAgent::named(agent)?;
    let source = store
        .source_states()
        .into_iter()
        .find(|source| source.agent.as_ref() == agent)?;
    let toggle = local.row().toggle;
    let off = !(toggle.read)(StatusBarSettings::get_global(cx));
    Some(UsageSource {
        source,
        reading: store.is_reading_agent(&AgentId::new(agent.to_string())),
        unread: store.is_unread(local),
        switched_off: off.then_some(toggle.label),
    })
}

impl UsageSource {
    /// A read of it is under way.
    pub fn is_reading(&self) -> bool {
        self.reading
    }

    /// The name of the status bar's switch for it, where that is off and so
    /// nothing is read.
    pub fn switched_off(&self) -> Option<&'static str> {
        self.switched_off
    }

    /// Whether its CLI is signed in, as far as the last read tells.
    pub fn standing(&self) -> SourceStanding {
        if self.unread || self.switched_off.is_some() {
            return SourceStanding::Unknown;
        }
        match &self.source.failure {
            Some(failure) if is_signed_out(failure) => SourceStanding::SignedOut,
            Some(_) => SourceStanding::Unknown,
            // It answered that there is nothing of it here.
            None if self.source.absent => SourceStanding::SignedOut,
            None => SourceStanding::SignedIn,
        }
    }

    /// Whether there is anything read to show.
    pub fn has_numbers(&self) -> bool {
        !self.source.absent && (!self.source.windows.is_empty() || self.source.balance.is_some())
    }

    /// When the numbers were read, in this machine's time.
    pub fn refreshed(&self) -> Option<String> {
        let at = self.source.fetched_at.filter(|_| self.has_numbers())?;
        Some(
            at.with_timezone(&Local)
                .format("%Y-%m-%d %H:%M")
                .to_string(),
        )
    }

    /// The plan the provider names.
    pub fn plan(&self) -> Option<String> {
        self.source.plan.as_ref().map(ToString::to_string)
    }
}

/// The numbers, or why there are none; `None` where there is nothing to say.
pub fn usage_source_block(usage: &UsageSource, cx: &App) -> Option<AnyElement> {
    if usage.source.absent || usage.switched_off.is_some() {
        return None;
    }
    let setting = StatusBarSettings::get_global(cx).agent_usage_percent;
    let card = card(&usage.source, usage.reading, setting, Utc::now());
    if let CardBody::Numbers {
        windows,
        extra: None,
        note: None,
    } = &card.body
        && windows.is_empty()
    {
        return None;
    }
    Some(detail_body(&card, cx).into_any_element())
}

/// Reads `agent` again for a person who pressed for it.
pub fn refresh_usage_source(agent: &str, cx: &mut App) {
    let Some(store) = cx.try_global::<GlobalAgentUsageStore>() else {
        return;
    };
    let store = store.0.clone();
    let agent = AgentId::new(agent.to_string());
    store.update(cx, |store, cx| store.refresh_agent(&agent, true, cx));
}

/// Whether the environment holds a key that stands in where none is saved.
pub fn usage_variable_is_set(secret: SavedSecret) -> bool {
    matches!(secret, SavedSecret::DeepSeekApiKey)
        && machine_variable(DEEPSEEK_VARIABLE).is_some_and(|value| !value.is_empty())
}

#[cfg(test)]
#[path = "usage_source_card_tests.rs"]
mod tests;
