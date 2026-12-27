//! Cursor CLI keeps a transcript under
//! `~/.cursor/projects/<project>/agent-transcripts/<chat>/<chat>.jsonl`, and
//! the chat's folder and title apart, in `~/.cursor/chats/<hash>/<chat>/meta.json`.

use crate::{
    AgentKind, Voice,
    file_provider::{
        Described, Entry, FileProvider, Format, Gleaned, children, content_text, read_object,
    },
};
use serde_json::Value;
use std::{
    collections::HashMap,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

pub struct CursorStore {
    cursor_dir: PathBuf,
    /// The folder of each chat under `chats`, as of the last look for
    /// transcripts, so that is walked once for a whole list.
    chats: Mutex<HashMap<OsString, PathBuf>>,
}

pub type CursorProvider = FileProvider<CursorStore>;

impl CursorProvider {
    pub fn new(cursor_dir: PathBuf) -> Self {
        Self::with_format(CursorStore {
            cursor_dir,
            chats: Mutex::default(),
        })
    }

    pub fn default_root() -> PathBuf {
        util::paths::home_dir().join(".cursor")
    }
}

/// What the person typed, out of the tags Cursor wraps a prompt in.
fn typed(text: &str) -> &str {
    if let Some((_, after)) = text.split_once("<user_query>") {
        return after
            .split_once("</user_query>")
            .map_or(after, |(query, _)| query)
            .trim();
    }
    text.split_once("</timestamp>")
        .filter(|_| text.trim_start().starts_with("<timestamp>"))
        .map_or(text, |(_, after)| after)
        .trim()
}

impl CursorStore {
    fn find_chats(&self) -> HashMap<OsString, PathBuf> {
        let mut chats = HashMap::new();
        for workspace in children(&self.cursor_dir.join("chats"), true) {
            for chat in children(&workspace, true) {
                if let Some(id) = chat.file_name()
                    && chat.join("meta.json").is_file()
                {
                    chats.entry(id.to_os_string()).or_insert(chat);
                }
            }
        }
        chats
    }
}

impl Format for CursorStore {
    const AGENT: AgentKind = AgentKind::Cursor;
    const PROGRAM: &'static str = "cursor-agent";

    fn resume_args(id: &str) -> Vec<String> {
        vec!["--resume".to_string(), id.to_string()]
    }

    fn root(&self) -> &Path {
        &self.cursor_dir
    }

    fn transcripts(&self) -> Vec<PathBuf> {
        *self.chats.lock().unwrap_or_else(PoisonError::into_inner) = self.find_chats();
        children(&self.cursor_dir.join("projects"), true)
            .into_iter()
            .flat_map(|project| children(&project.join("agent-transcripts"), true))
            .filter_map(|chat| {
                let name = chat.file_name()?.to_str()?;
                Some(chat.join(format!("{name}.jsonl")))
            })
            .collect()
    }

    fn entry(value: &Value) -> Option<Entry> {
        let voice = match value.get("role")?.as_str()? {
            "user" => Voice::User,
            "assistant" => Voice::Agent,
            _ => return None,
        };
        let content = value
            .get("message")
            .and_then(|message| message.get("content"))
            .or_else(|| value.get("content"))?;
        let text = content_text(content)?;
        let text = match voice {
            Voice::User => typed(&text).to_string(),
            _ => text,
        };
        Some(Entry::Message {
            voice,
            id: None,
            text,
        })
    }

    fn glean(_head: &[Value], _tail: &[Value]) -> Gleaned {
        Gleaned::default()
    }

    fn describe(&self, path: &Path, _gleaned: &Gleaned) -> Option<Described> {
        let id = path.file_stem()?;
        let chat = self
            .chats
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)?
            .clone();
        let meta = read_object(&chat.join("meta.json"))?;
        let id = id.to_str()?.to_string();
        let text = |field: &str| meta.get(field).and_then(Value::as_str);
        Some(Described {
            cwd: PathBuf::from(text("cwd")?),
            title: text("title").map(str::to_string),
            model: None,
            id,
        })
    }
}
