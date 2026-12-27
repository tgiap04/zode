//! The agents read with a key or cookie the user saved: saving and deleting
//! one, what each read is handed, and reading again when either changes.

use anyhow::{Result, anyhow};
use gpui::{App, Context, Task};
use i18n::{Message, mark, tr_message};
use project::AgentId;
use settings::Settings as _;
use workspace::StatusBarSettings;

use super::{AgentUsageStore, GlobalAgentUsageStore, SourceState};
use crate::{
    AgentUsageSettings,
    minimax_cookie::Cookie,
    opencode_go_console_reply::auth_cookie,
    usage_agents::{LocalAgent, Reader},
    usage_keychain::KeychainPrompts,
    usage_machine::{Handed, Saved, one_line},
    usage_schedule::{Agent, Pace},
    usage_secrets::{self, API_KEY, COOKIE, Secret, SecretState},
};

/// A secret a user can save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SavedSecret {
    DeepSeekApiKey,
    GlmCodingPlanApiKey,
    MiniMaxApiKey,
    MiniMaxCookie,
    OpenCodeGoApiKey,
    OpenCodeGoCookie,
}

impl SavedSecret {
    fn agent(self) -> LocalAgent {
        match self {
            Self::DeepSeekApiKey => LocalAgent::DeepSeek,
            Self::GlmCodingPlanApiKey => LocalAgent::ZCode,
            Self::MiniMaxApiKey | Self::MiniMaxCookie => LocalAgent::MiniMax,
            Self::OpenCodeGoApiKey | Self::OpenCodeGoCookie => LocalAgent::OpenCodeGo,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::MiniMaxCookie | Self::OpenCodeGoCookie => COOKIE,
            Self::DeepSeekApiKey
            | Self::GlmCodingPlanApiKey
            | Self::MiniMaxApiKey
            | Self::OpenCodeGoApiKey => API_KEY,
        }
    }

    /// What a message calls it.
    fn called(self) -> &'static str {
        match self {
            Self::DeepSeekApiKey => mark("DeepSeek API key"),
            Self::GlmCodingPlanApiKey => mark("GLM Coding Plan API key"),
            Self::MiniMaxApiKey => mark("MiniMax API key"),
            Self::MiniMaxCookie => mark("MiniMax session cookie"),
            Self::OpenCodeGoApiKey => mark("OpenCode Go API key"),
            Self::OpenCodeGoCookie => mark("OpenCode Go session cookie"),
        }
    }

    /// `value` as it is saved, or why it cannot be.
    fn checked(self, value: &str) -> Result<Secret> {
        let value = value.trim();
        if value.is_empty() {
            return Err(anyhow!(tr_message!(
                "{called} is required",
                called = Message::from(self.called())
            )));
        }
        // What a reader of it puts in a header. A browser's export of its
        // cookies runs over several lines, and is read down to one.
        let (saved, sent) = match self {
            Self::MiniMaxCookie => (
                Secret::new(value.to_string()),
                Some(Cookie::parse(value).header()),
            ),
            Self::OpenCodeGoCookie => (Secret::new(value.to_string()), auth_cookie(value)),
            Self::DeepSeekApiKey
            | Self::GlmCodingPlanApiKey
            | Self::MiniMaxApiKey
            | Self::OpenCodeGoApiKey => {
                let line = one_line(value).ok_or_else(|| {
                    anyhow!(tr_message!(
                        "{called} must be a single line",
                        called = Message::from(self.called())
                    ))
                })?;
                (line.clone(), Some(line))
            }
        };
        // A header takes other bytes, which a provider would then turn down
        // with no sign of why: a zero-width space pasted along is one.
        let visible = |letter: char| letter == '\t' || (' '..='~').contains(&letter);
        if sent.is_some_and(|sent| !sent.chars().all(visible)) {
            return Err(anyhow!(tr_message!(
                "{called} has a character that cannot be sent, such as an invisible space",
                called = Message::from(self.called())
            )));
        }
        Ok(saved)
    }
}

/// What is saved of `secret`, told without opening the credential store.
pub fn saved_usage_secret(secret: SavedSecret, cx: &App) -> Result<SecretState> {
    usage_secrets::state(secret.agent().row().id, secret.name(), cx)
}

/// How often a secret was saved or deleted, by which a watcher of the store tells
/// whether [`saved_usage_secret`] is worth another look at the database.
pub fn usage_secret_changes(cx: &App) -> usize {
    cx.try_global::<GlobalAgentUsageStore>()
        .map_or(0, |store| store.0.read(cx).secret_changes)
}

/// Saves `value` to the system's credential store, then reads its agent again.
/// A failure leaves what was saved before in use.
pub fn save_usage_secret(secret: SavedSecret, value: Secret, cx: &mut App) -> Task<Result<()>> {
    cx.spawn(async move |cx| {
        let value = secret.checked(&value)?;
        let agent = secret.agent().row().id;
        let written = usage_secrets::write(agent, secret.name(), &value, cx).await;
        // Asked again after a failure too: a refusal that held a read back is
        // forgotten by a try to save.
        cx.update(|cx| {
            // What is not read holds no copy of its key, one saved just now too.
            if !LocalAgent::shown(StatusBarSettings::get_global(cx)).contains(&secret.agent()) {
                usage_secrets::forget(agent, cx);
            }
            read_afresh(secret.agent(), cx);
        });
        written
    })
}

/// Deletes a saved secret, then reads its agent again. After a failure the
/// secret is no longer used, and [`saved_usage_secret`] says it is still there.
pub fn delete_usage_secret(secret: SavedSecret, cx: &mut App) -> Task<Result<()>> {
    cx.spawn(async move |cx| {
        let agent = secret.agent().row().id;
        let deleted = usage_secrets::delete(agent, secret.name(), cx).await;
        cx.update(|cx| read_afresh(secret.agent(), cx));
        deleted
    })
}

/// Only this machine's store reads these, and one not yet built reads afresh
/// when it is.
fn read_afresh(agent: LocalAgent, cx: &mut App) {
    if let Some(store) = cx.try_global::<GlobalAgentUsageStore>() {
        let store = store.0.clone();
        store.update(cx, |store, cx| {
            store.secret_changes += 1;
            store.read_afresh(agent, cx)
        });
    }
}

impl AgentUsageStore {
    /// What each agent of `due` that reads a saved secret is handed. A store
    /// with no machine hands out nothing, and those agents read as absent.
    pub(super) fn hand_out(
        &self,
        due: &[LocalAgent],
        cx: &mut Context<Self>,
    ) -> Vec<(LocalAgent, Task<Handed>)> {
        let Some(machine) = self.machine.clone() else {
            return Vec::new();
        };
        due.iter()
            .filter_map(|&agent| {
                let row = agent.row();
                let Reader::Handed { secrets, .. } = row.reader else {
                    return None;
                };
                let machine = machine.clone();
                let options = AgentUsageSettings::get_global(cx).clone();
                let team = self.team_memory.clone();
                let memory = self.reader_memory.clone();
                let prompts = cx.default_global::<KeychainPrompts>().clone();
                let handed = cx.spawn(async move |_, cx| {
                    let mut saved = Vec::new();
                    for &name in secrets {
                        // The store has said why in the log.
                        let value = usage_secrets::read(row.id, name, cx).await.map_err(|_| ());
                        saved.push((name, value));
                    }
                    Handed {
                        machine,
                        saved: Saved(saved),
                        options,
                        team,
                        memory,
                        prompts,
                    }
                });
                Some((agent, handed))
            })
            .collect()
    }

    /// Forgets what was read of `agent` and asks again: the key or an option
    /// it is read with has changed, so neither what it shows nor what is being
    /// asked for it holds.
    pub(super) fn read_afresh(&mut self, agent: LocalAgent, cx: &mut Context<Self>) {
        let scheduled = Agent::Local(agent);
        if self.fetching && self.reading.contains(&scheduled) {
            self.reading.retain(|other| *other != scheduled);
            self.superseded.push(scheduled);
        }
        let index = scheduled.source_index();
        self.paces[index] = Pace::default();
        let id = AgentId::new(agent.row().id.to_string());
        self.sources[index] = SourceState::new_absent(id.clone());
        self.read_one(&id, true, cx);
        cx.notify();
    }

    /// Reads again the agents whose options changed since they were last seen.
    pub(super) fn follow_read_options(&mut self, cx: &mut Context<Self>) {
        let options = AgentUsageSettings::get_global(cx).clone();
        let Some(before) = self.read_options.replace(options.clone()) else {
            return;
        };
        if before.minimax != options.minimax {
            self.read_afresh(LocalAgent::MiniMax, cx);
        }
        if before.glm_plan_site != options.glm_plan_site {
            self.read_afresh(LocalAgent::ZCode, cx);
        }
        if before.opencode_go_workspace_id != options.opencode_go_workspace_id {
            self.read_afresh(LocalAgent::OpenCodeGo, cx);
        }
    }
}

#[cfg(test)]
#[path = "saved_keys_tests.rs"]
mod tests;
