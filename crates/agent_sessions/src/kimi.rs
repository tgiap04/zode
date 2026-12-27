//! Kimi Code keeps a folder a session under
//! `~/.kimi-code/sessions/<workspace>/session_<id>/`: its title in
//! `state.json`, its conversation in the main agent's `wire.jsonl`, and the
//! folder it ran in only in `~/.kimi-code/session_index.jsonl`.

use crate::{
    AgentKind, Voice,
    file_provider::{
        Described, Entry, FileProvider, Format, Gleaned, children, content_text, home_from,
        read_object,
    },
    provider::is_safe_component,
    transcript_excerpt::{Part, for_each_line},
};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};
use util::ResultExt as _;

/// The newest end of the index that is read.
const INDEX_BYTES: u64 = 4 * 1024 * 1024;

pub struct KimiStore {
    home_dir: PathBuf,
    /// The folder of each session, as of the last look for transcripts, so the
    /// index is read once for a whole list.
    folders: Mutex<HashMap<String, PathBuf>>,
}

pub type KimiProvider = FileProvider<KimiStore>;

impl KimiProvider {
    pub fn new(home_dir: PathBuf) -> Self {
        Self::with_format(KimiStore {
            home_dir,
            folders: Mutex::default(),
        })
    }

    pub fn default_root() -> PathBuf {
        home_from(std::env::var_os("KIMI_CODE_HOME"))
            .unwrap_or_else(|| util::paths::home_dir().join(".kimi-code"))
    }
}

/// The main agent's transcript in the session folder `session`.
fn wire_of(session: &Path) -> Option<PathBuf> {
    let state = read_object(&session.join("state.json"))?;
    let main = state
        .get("agents")
        .and_then(Value::as_object)
        .and_then(|agents| {
            agents
                .iter()
                .find(|(_, agent)| agent.get("type").and_then(Value::as_str) == Some("main"))
        })
        .map_or("main", |(id, _)| id.as_str());
    is_safe_component(main).then(|| session.join("agents").join(main).join("wire.jsonl"))
}

impl KimiStore {
    /// A session written twice in the index ran last where it is written last.
    fn read_index(&self) -> HashMap<String, PathBuf> {
        let mut folders = HashMap::new();
        let index = self.home_dir.join("session_index.jsonl");
        for_each_line(&index, Part::Tail(INDEX_BYTES), |line| {
            if let Ok(entry) = serde_json::from_str::<Value>(line)
                && let Some(id) = entry.get("sessionId").and_then(Value::as_str)
                && let Some(folder) = entry.get("workDir").and_then(Value::as_str)
            {
                folders.insert(id.to_string(), PathBuf::from(folder));
            }
            true
        })
        .log_err();
        folders
    }
}

impl Format for KimiStore {
    const AGENT: AgentKind = AgentKind::Kimi;
    const PROGRAM: &'static str = "kimi";

    fn resume_args(id: &str) -> Vec<String> {
        vec!["--session".to_string(), id.to_string()]
    }

    fn root(&self) -> &Path {
        &self.home_dir
    }

    fn transcripts(&self) -> Vec<PathBuf> {
        *self.folders.lock().unwrap_or_else(PoisonError::into_inner) = self.read_index();
        children(&self.home_dir.join("sessions"), true)
            .into_iter()
            .flat_map(|workspace| children(&workspace, true))
            .filter_map(|session| wire_of(&session))
            .collect()
    }

    fn entry(value: &Value) -> Option<Entry> {
        match value.get("type")?.as_str()? {
            "context.append_message" => {
                let message = value.get("message")?;
                // Injected reminders are written as the user's too.
                let typed = message.get("role")?.as_str()? == "user"
                    && message.get("origin")?.get("kind")?.as_str()? == "user";
                if !typed {
                    return None;
                }
                Some(Entry::Message {
                    voice: Voice::User,
                    id: None,
                    text: content_text(message.get("content")?)?,
                })
            }
            "context.append_loop_event" => {
                let event = value.get("event")?;
                match event.get("type")?.as_str()? {
                    "content.part" => {
                        let part = event.get("part")?;
                        if part.get("type")?.as_str()? != "text" {
                            return None;
                        }
                        Some(Entry::Piece(part.get("text")?.as_str()?.to_string()))
                    }
                    "step.end" => Some(Entry::End),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn glean(_head: &[Value], tail: &[Value]) -> Gleaned {
        Gleaned {
            model: tail
                .iter()
                .rev()
                .find_map(|value| value.get("modelAlias").and_then(Value::as_str))
                .map(str::to_string),
            ..Gleaned::default()
        }
    }

    fn describe(&self, path: &Path, gleaned: &Gleaned) -> Option<Described> {
        // `<session>/agents/<agent>/wire.jsonl`
        let session = path.ancestors().nth(3)?;
        let id = session.file_name()?.to_str()?.to_string();
        let cwd = self
            .folders
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id)?
            .clone();
        let state = read_object(&session.join("state.json"))?;
        let text = |field: &str| {
            state
                .get(field)
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty())
        };
        Some(Described {
            title: text("title")
                .or_else(|| text("lastPrompt"))
                .map(str::to_string),
            cwd,
            model: gleaned.model.clone(),
            id,
        })
    }
}
