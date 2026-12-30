//! The stores that keep one transcript file a session. What differs between
//! them is a [`Format`]; how they are listed, searched and shown is here.
//!
//! None of them is written to, and none offers a delete: none of these CLIs
//! documents a command that removes one session.

use crate::{
    AgentCommand, AgentKind, Availability, Deletion, Fork, Limits, SessionCounts, SessionProvider,
    SessionSummary, Speaker, TranscriptHit, TranscriptSearch, Utterance, Voice,
    provider::{Untitled, is_safe_component},
    transcript_excerpt::{Excerpt, Part, for_each_line},
};
use anyhow::Result;
use serde_json::Value;
use std::{
    cell::OnceCell,
    collections::{HashMap, HashSet},
    io::{ErrorKind, Read as _},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, PoisonError},
    time::SystemTime,
};

/// Sessions listed from one store at most, newest first.
const SESSION_CAP: usize = 1000;
/// Bytes read from each end of a transcript to list it.
const LIST_BYTES: u64 = 256 * 1024;
/// Bytes of one transcript read for a count.
const WHOLE_BYTES: u64 = 64 * 1024 * 1024;
/// A transcript kept as one document is read whole, and only up to this.
const DOCUMENT_BYTES: u64 = 8 * 1024 * 1024;
/// A title or a preview is one line of at most this many characters.
const LINE_CHARS: usize = 200;

/// One line of a transcript, as far as the conversation goes.
pub enum Entry {
    /// A whole message. One with the id of the message before it replaces it:
    /// some CLIs write a message again as it grows.
    Message {
        voice: Voice,
        id: Option<String>,
        text: String,
    },
    /// A piece of an answer being streamed, joined to the pieces before it.
    Piece(String),
    /// The streamed answer is over.
    End,
}

/// What a session's files say about it, besides what was said.
pub struct Described {
    pub id: String,
    pub cwd: PathBuf,
    pub title: Option<String>,
    pub model: Option<String>,
}

/// What the ends of a transcript say of [`Described`].
#[derive(Default)]
pub struct Gleaned {
    pub id: Option<String>,
    pub cwd: Option<PathBuf>,
    pub title: Option<String>,
    pub model: Option<String>,
}

/// All that a listing takes from a transcript.
struct Ends {
    gleaned: Gleaned,
    first: Option<String>,
    last: Option<(Voice, String)>,
}

/// The transcripts read for the last listings, each good for as long as the
/// file has the same time and length: a store is listed again and again, and
/// little in it changes. Those that are gone are dropped by the next listing of
/// their store.
static READ: LazyLock<Mutex<HashMap<PathBuf, (SystemTime, u64, Arc<Ends>)>>> =
    LazyLock::new(Mutex::default);

/// One CLI's way of keeping its sessions.
pub trait Format: Send + Sync {
    const AGENT: AgentKind;
    const PROGRAM: &'static str;

    /// The arguments that resume `id`, by the CLI's own documented flag.
    fn resume_args(id: &str) -> Vec<String>;

    fn root(&self) -> &Path;

    /// Every transcript file the store holds.
    fn transcripts(&self) -> Vec<PathBuf>;

    fn entry(value: &Value) -> Option<Entry>;

    /// For a transcript that is one document and not a line a message: its
    /// parts, each read by [`Self::entry`].
    fn document(_path: &Path, _text: &str) -> Option<Vec<Value>> {
        None
    }

    fn is_document(_path: &Path) -> bool {
        false
    }

    /// Looks in the transcript alone: it is not asked again until that changes.
    fn glean(head: &[Value], tail: &[Value]) -> Gleaned;

    /// `None` for a session that cannot be placed: with no id or no folder.
    /// Asked at each listing, for what is in other files.
    fn describe(&self, path: &Path, gleaned: &Gleaned) -> Option<Described>;
}

pub struct FileProvider<F> {
    format: F,
}

/// The entries of a transcript put back together into messages.
struct Messages<Say> {
    pending: Option<(Voice, Option<String>, String, bool)>,
    say: Say,
}

impl<Say: FnMut(Voice, String)> Messages<Say> {
    fn new(say: Say) -> Self {
        Self { pending: None, say }
    }

    fn take(&mut self, entry: Entry) {
        match entry {
            Entry::Message { voice, id, text } => match &mut self.pending {
                Some((_, pending, said, false)) if id.is_some() && *pending == id => {
                    *said = text;
                }
                _ => {
                    self.flush();
                    self.pending = Some((voice, id, text, false));
                }
            },
            Entry::Piece(piece) => match &mut self.pending {
                Some((_, _, said, true)) => said.push_str(&piece),
                _ => {
                    self.flush();
                    self.pending = Some((Voice::Agent, None, piece, true));
                }
            },
            Entry::End => self.flush(),
        }
    }

    fn flush(&mut self) {
        if let Some((voice, _, text, _)) = self.pending.take()
            && !text.trim().is_empty()
        {
            (self.say)(voice, text);
        }
    }
}

/// The folder a CLI's own variable names in place of its default, if it names
/// a full path: a relative one is another folder for each program that goes by
/// it.
pub(crate) fn home_from(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    value.map(PathBuf::from).filter(|home| home.is_absolute())
}

/// The text of a message's content: a string, or the text blocks of a list.
pub(crate) fn content_text(content: &Value) -> Option<String> {
    let text = match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|block| {
                block
                    .get("type")
                    .and_then(Value::as_str)
                    .is_none_or(|kind| kind == "text")
            })
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    (!text.trim().is_empty()).then_some(text)
}

/// The folders or files directly inside `directory`; none when it cannot be
/// read. A link to a folder is not followed, so that a loop is not walked.
pub(crate) fn children(directory: &Path, folders: bool) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir() == folders))
        .map(|entry| entry.path())
        .collect()
}

/// A JSON file of one object, read only if it is no bigger than a document may
/// be.
pub(crate) fn read_object(path: &Path) -> Option<Value> {
    let text = read_bounded(path)?;
    serde_json::from_str::<Value>(&text)
        .ok()
        .filter(Value::is_object)
}

fn read_bounded(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut text = String::new();
    file.take(DOCUMENT_BYTES + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() as u64 <= DOCUMENT_BYTES).then_some(text)
}

/// An id is typed into a command line, and it comes out of a file anything may
/// have written: one that could read as a flag or a path is refused.
fn is_plain_id(id: &str) -> bool {
    is_safe_component(id)
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn one_line(text: &str) -> String {
    let line = crate::claude_log::one_line(text);
    let line = line.trim();
    match line.char_indices().nth(LINE_CHARS) {
        Some((end, _)) => format!("{}…", line.get(..end).unwrap_or(line)),
        None => line.to_string(),
    }
}

impl<F: Format> FileProvider<F> {
    pub(crate) fn with_format(format: F) -> Self {
        Self { format }
    }

    /// Newest first.
    fn newest_transcripts(&self) -> Vec<(PathBuf, SystemTime, u64)> {
        let mut transcripts: Vec<_> = self
            .format
            .transcripts()
            .into_iter()
            .filter_map(|path| {
                let metadata = std::fs::metadata(&path).ok()?;
                Some((path, metadata.modified().ok()?, metadata.len()))
            })
            .collect();
        transcripts.sort_by(|left, right| right.1.cmp(&left.1));
        let listed: HashSet<&Path> = transcripts.iter().map(|(path, ..)| &**path).collect();
        let root = self.format.root();
        READ.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|path, _| listed.contains(&**path) || !path.starts_with(root));
        transcripts
    }

    /// The values of the lines in `part` of a transcript, or of all of it for
    /// a document.
    fn each_value(path: &Path, part: Part, mut read: impl FnMut(Value) -> bool) -> Result<()> {
        if F::is_document(path) {
            let values = read_bounded(path).and_then(|text| F::document(path, &text));
            for value in values.into_iter().flatten() {
                if !read(value) {
                    break;
                }
            }
            return Ok(());
        }
        for_each_line(path, part, |line| match serde_json::from_str(line) {
            Ok(value) => read(value),
            Err(_) => true,
        })
    }

    fn values(path: &Path, part: Part) -> Result<Vec<Value>> {
        let mut values = Vec::new();
        Self::each_value(path, part, |value| {
            values.push(value);
            true
        })?;
        Ok(values)
    }

    fn messages(values: &[Value]) -> Vec<(Voice, String)> {
        let mut said = Vec::new();
        let mut messages = Messages::new(|voice, text| said.push((voice, text)));
        for value in values {
            if let Some(entry) = F::entry(value) {
                messages.take(entry);
            }
        }
        messages.flush();
        said
    }

    fn ends(path: &Path, modified: SystemTime, length: u64) -> Result<Arc<Ends>> {
        let read = || READ.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((at, long, ends)) = read().get(path)
            && (*at, *long) == (modified, length)
        {
            return Ok(ends.clone());
        }
        let head = Self::values(path, Part::Head(LIST_BYTES))?;
        let tail = Self::values(path, Part::Tail(LIST_BYTES))?;
        let ends = Arc::new(Ends {
            gleaned: F::glean(&head, &tail),
            first: Self::messages(&head)
                .into_iter()
                .find(|(voice, _)| *voice == Voice::User)
                .map(|(_, text)| one_line(&text)),
            last: Self::messages(&tail)
                .pop()
                .map(|(voice, text)| (voice, one_line(&text))),
        });
        read().insert(path.to_path_buf(), (modified, length, ends.clone()));
        Ok(ends)
    }

    fn summary(
        &self,
        path: &Path,
        modified: SystemTime,
        length: u64,
        untitled: Untitled,
    ) -> Result<Option<SessionSummary>> {
        let ends = Self::ends(path, modified, length)?;
        let Some(described) = self.format.describe(path, &ends.gleaned) else {
            return Ok(None);
        };
        if !is_plain_id(&described.id) || !described.cwd.has_root() {
            return Ok(None);
        }
        let last = ends.last.clone();
        let title = described
            .title
            .map(|title| one_line(&title))
            .filter(|title| !title.is_empty())
            .or_else(|| ends.first.clone());
        if title.is_none() && last.is_none() && untitled == Untitled::Drop {
            return Ok(None);
        }
        let preview_speaker = last.as_ref().map(|(voice, _)| match voice {
            Voice::User => Speaker::User,
            _ => Speaker::Agent,
        });
        Ok(Some(SessionSummary {
            title: title.unwrap_or_else(|| described.id.clone()),
            id: Arc::from(described.id),
            agent: F::AGENT,
            preview: last.map(|(_, text)| text).unwrap_or_default(),
            preview_speaker,
            cwd: described.cwd,
            branch: None,
            model: described.model,
            updated_at: modified,
            log_path: Some(path.to_path_buf()),
            log_bytes: length,
        }))
    }

    fn read_each(&self, untitled: Untitled) -> impl Iterator<Item = SessionSummary> {
        self.newest_transcripts()
            .into_iter()
            .filter_map(move |(path, modified, length)| {
                self.summary(&path, modified, length, untitled)
                    .unwrap_or_else(|error| {
                        log::debug!("a {} session could not be read: {error}", F::AGENT.label());
                        None
                    })
            })
    }
}

impl<F: Format> SessionProvider for FileProvider<F> {
    fn agent(&self) -> AgentKind {
        F::AGENT
    }

    /// A CLI that was never run has no store, and for these that is nothing to
    /// tell the reader about: a line each for CLIs they never installed would
    /// bury the list.
    fn availability(&self) -> Availability {
        match std::fs::read_dir(self.format.root()) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                Availability::Unavailable(error.to_string())
            }
            _ => Availability::Ready,
        }
    }

    fn list(&self) -> Result<Vec<SessionSummary>> {
        Ok(self.read_each(Untitled::Drop).take(SESSION_CAP).collect())
    }

    fn find(&self, id: &str) -> Result<Option<SessionSummary>> {
        if !is_plain_id(id) {
            return Ok(None);
        }
        Ok(self
            .read_each(Untitled::KeepAsId)
            .find(|session| &*session.id == id))
    }

    fn new_session_command(&self, _id: &str, _cwd: &Path) -> Option<AgentCommand> {
        None
    }

    fn counts(&self, session: &SessionSummary) -> Result<SessionCounts> {
        let Some(path) = session.log_path.as_deref() else {
            return Ok(SessionCounts::default());
        };
        let mut count = 0;
        let mut messages = Messages::new(|_, _| count += 1);
        Self::each_value(path, Part::Head(WHOLE_BYTES), |value| {
            if let Some(entry) = F::entry(&value) {
                messages.take(entry);
            }
            true
        })?;
        messages.flush();
        drop(messages);
        Ok(SessionCounts {
            messages: Some(count),
            subagents: 0,
        })
    }

    fn recent(&self, session: &SessionSummary) -> Result<Vec<Utterance>> {
        let Some(path) = session.log_path.as_deref() else {
            return Ok(Vec::new());
        };
        let values = Self::values(path, Part::Tail(Limits::PREVIEW.tail))?;
        let mut excerpt = Excerpt::new(Limits::PREVIEW);
        for (voice, text) in Self::messages(&values) {
            excerpt.say(voice, &text);
        }
        Ok(excerpt.into_utterances())
    }

    fn search_transcript(
        &self,
        session: &SessionSummary,
        search: &TranscriptSearch,
    ) -> Result<Option<TranscriptHit>> {
        let Some(path) = session.log_path.as_deref() else {
            return Ok(None);
        };
        // Each message is looked in as soon as it is whole, so that reading
        // ends at the first hit or with the budget.
        let found = OnceCell::new();
        let mut messages = Messages::new(|_, text| {
            if !search.is_cancelled()
                && let Some(snippet) = search.snippet_in(&text)
            {
                found.get_or_init(|| TranscriptHit { snippet });
            }
        });
        let mut read = |value: Value| {
            if let Some(entry) = F::entry(&value) {
                messages.take(entry);
            }
            found.get().is_none() && !search.is_cancelled()
        };
        if F::is_document(path) {
            // One document cannot be read in part: it is paid for before it is
            // opened.
            let length = std::fs::metadata(path).map_or(0, |metadata| metadata.len());
            if search.spend(length.min(DOCUMENT_BYTES + 1)) {
                Self::each_value(path, Part::Head(WHOLE_BYTES), read)?;
            }
        } else {
            search.read_transcript(path, |line| match serde_json::from_str(line) {
                Ok(value) => read(value),
                Err(_) => true,
            })?;
        }
        messages.flush();
        drop(messages);
        Ok(found.into_inner())
    }

    fn resume_command(&self, session: &SessionSummary, fork: Fork) -> Option<AgentCommand> {
        if fork == Fork::New || !is_plain_id(&session.id) {
            return None;
        }
        Some(AgentCommand {
            program: F::PROGRAM.to_string(),
            args: F::resume_args(&session.id),
            cwd: session.cwd.clone(),
        })
    }

    fn deletion(&self, _session: &SessionSummary) -> Deletion {
        Deletion::Nothing
    }

    fn offers_delete(&self) -> bool {
        false
    }
}
