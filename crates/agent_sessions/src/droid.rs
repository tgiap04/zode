//! Droid keeps a transcript a session under `~/.factory/sessions` and
//! `~/.factory/projects`, opening with a `session_start` line that names its
//! folder, and its model in a `<name>.settings.json` beside it.

use crate::{
    AgentKind, Voice,
    file_provider::{
        Described, Entry, FileProvider, Format, Gleaned, children, content_text, home_from,
        read_object,
    },
};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Folders below `sessions` or `projects` that a transcript is looked for in.
const DEPTH: usize = 3;

pub struct DroidStore {
    factory_dir: PathBuf,
}

pub type DroidProvider = FileProvider<DroidStore>;

impl DroidProvider {
    pub fn new(factory_dir: PathBuf) -> Self {
        Self::with_format(DroidStore { factory_dir })
    }

    pub fn default_root() -> PathBuf {
        home_from(std::env::var_os("FACTORY_HOME_OVERRIDE"))
            .unwrap_or_else(|| util::paths::home_dir().clone())
            .join(".factory")
    }
}

fn transcripts_under(directory: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    found.extend(children(directory, false).into_iter().filter(|path| {
        path.extension()
            .is_some_and(|extension| extension == "jsonl")
    }));
    if depth > 0 {
        for folder in children(directory, true) {
            transcripts_under(&folder, depth - 1, found);
        }
    }
}

impl Format for DroidStore {
    const AGENT: AgentKind = AgentKind::Droid;
    const PROGRAM: &'static str = "droid";

    fn resume_args(id: &str) -> Vec<String> {
        vec!["--resume".to_string(), id.to_string()]
    }

    fn root(&self) -> &Path {
        &self.factory_dir
    }

    fn transcripts(&self) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for store in ["sessions", "projects"] {
            transcripts_under(&self.factory_dir.join(store), DEPTH, &mut found);
        }
        found
    }

    fn entry(value: &Value) -> Option<Entry> {
        if value.get("type")?.as_str()? != "message" {
            return None;
        }
        let message = value.get("message");
        // Hook runs and notices are for the person alone, and injected context
        // for the model alone: neither is a turn of the conversation.
        let visibility = message
            .and_then(|message| message.get("visibility"))
            .and_then(Value::as_str);
        if matches!(visibility, Some("user_only" | "llm_only")) {
            return None;
        }
        let role = value
            .get("role")
            .or_else(|| message?.get("role"))?
            .as_str()?;
        let voice = match role {
            "user" => Voice::User,
            "assistant" => Voice::Agent,
            _ => return None,
        };
        let content = value.get("text").or_else(|| message?.get("content"))?;
        Some(Entry::Message {
            voice,
            id: None,
            text: content_text(content)?,
        })
    }

    fn glean(head: &[Value], _tail: &[Value]) -> Gleaned {
        let start = head
            .iter()
            .find(|value| value.get("type").and_then(Value::as_str) == Some("session_start"));
        let text = |field: &str| Some(start?.get(field)?.as_str()?.to_string());
        Gleaned {
            id: text("id"),
            cwd: text("cwd").map(PathBuf::from),
            title: text("title"),
            model: None,
        }
    }

    fn describe(&self, path: &Path, gleaned: &Gleaned) -> Option<Described> {
        let stem = path.file_stem()?.to_str()?;
        let model = read_object(&path.with_file_name(format!("{stem}.settings.json")))
            .and_then(|settings| Some(settings.get("model")?.as_str()?.to_string()));
        Some(Described {
            id: gleaned.id.clone().unwrap_or_else(|| stem.to_string()),
            cwd: gleaned.cwd.clone()?,
            title: gleaned.title.clone(),
            model,
        })
    }
}
