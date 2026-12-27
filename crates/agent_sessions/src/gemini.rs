//! Gemini CLI keeps a chat a file under `~/.gemini/tmp/<project>/chats/`: a
//! message a line, or in older versions one JSON document. The folder a chat
//! ran in is named only in the context it opens with.

use crate::{
    AgentKind, Voice,
    file_provider::{
        Described, Entry, FileProvider, Format, Gleaned, children, content_text, home_from,
    },
};
use serde_json::Value;
use std::path::{Path, PathBuf};

const SESSION_CONTEXT: &str = "<session_context>";
const WORKSPACE_HEADING: &str = "**Workspace Directories:**";

pub struct GeminiStore {
    tmp_dir: PathBuf,
}

pub type GeminiProvider = FileProvider<GeminiStore>;

impl GeminiProvider {
    pub fn new(tmp_dir: PathBuf) -> Self {
        Self::with_format(GeminiStore { tmp_dir })
    }

    pub fn default_root() -> PathBuf {
        home_from(std::env::var_os("GEMINI_CLI_HOME"))
            .unwrap_or_else(|| util::paths::home_dir().clone())
            .join(".gemini")
            .join("tmp")
    }
}

/// The folder the context Gemini opens a chat with names first.
fn workspace_of(context: &str) -> Option<PathBuf> {
    let (_, after) = context.split_once(WORKSPACE_HEADING)?;
    let line = after.lines().map(str::trim).find(|line| !line.is_empty())?;
    let folder = line.strip_prefix("- ")?.trim();
    (!folder.is_empty()).then(|| PathBuf::from(folder))
}

fn is_of_type(value: &Value, kind: &str) -> bool {
    value.get("type").and_then(Value::as_str) == Some(kind)
}

impl Format for GeminiStore {
    const AGENT: AgentKind = AgentKind::Gemini;
    const PROGRAM: &'static str = "gemini";

    fn resume_args(id: &str) -> Vec<String> {
        vec!["--resume".to_string(), id.to_string()]
    }

    fn root(&self) -> &Path {
        &self.tmp_dir
    }

    fn transcripts(&self) -> Vec<PathBuf> {
        children(&self.tmp_dir, true)
            .into_iter()
            .flat_map(|project| children(&project.join("chats"), false))
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "json" || extension == "jsonl")
            })
            .collect()
    }

    fn entry(value: &Value) -> Option<Entry> {
        let voice = if is_of_type(value, "user") {
            Voice::User
        } else if is_of_type(value, "gemini") {
            Voice::Agent
        } else {
            return None;
        };
        let text = content_text(value.get("content")?)?;
        if text.starts_with(SESSION_CONTEXT) {
            return None;
        }
        Some(Entry::Message {
            voice,
            id: value.get("id").and_then(Value::as_str).map(str::to_string),
            text,
        })
    }

    fn is_document(path: &Path) -> bool {
        path.extension()
            .is_some_and(|extension| extension == "json")
    }

    fn document(_path: &Path, text: &str) -> Option<Vec<Value>> {
        let mut document: Value = serde_json::from_str(text).ok()?;
        let messages = document.get_mut("messages")?.take();
        let Value::Array(messages) = messages else {
            return None;
        };
        Some(std::iter::once(document).chain(messages).collect())
    }

    fn glean(head: &[Value], tail: &[Value]) -> Gleaned {
        let cwd = head
            .iter()
            .filter(|value| is_of_type(value, "user"))
            .filter_map(|value| content_text(value.get("content")?))
            .filter(|text| text.starts_with(SESSION_CONTEXT))
            .find_map(|context| workspace_of(&context));
        let id = head
            .iter()
            .find_map(|value| value.get("sessionId").and_then(Value::as_str))
            .map(str::to_string);
        let model = tail
            .iter()
            .rev()
            .find_map(|value| value.get("model").and_then(Value::as_str))
            .map(str::to_string);
        Gleaned {
            id,
            cwd,
            title: None,
            model,
        }
    }

    fn describe(&self, path: &Path, gleaned: &Gleaned) -> Option<Described> {
        let id = match &gleaned.id {
            Some(id) => id.clone(),
            None => path.file_stem()?.to_str()?.to_string(),
        };
        Some(Described {
            id,
            cwd: gleaned.cwd.clone()?,
            title: None,
            model: gleaned.model.clone(),
        })
    }
}
