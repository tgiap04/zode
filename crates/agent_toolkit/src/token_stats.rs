//! Tokens spent by Claude Code and Codex, read from the transcripts they
//! already keep on this machine.

use std::{
    collections::{BTreeMap, HashMap},
    hash::{DefaultHasher, Hasher as _},
    io::{BufRead as _, BufReader},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::Result;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{accounts::Provider, pricing};

/// A transcript nobody wrote to for this long is not read.
pub const HISTORY: Duration = Duration::from_secs(90 * 24 * 60 * 60);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    /// Read at full price: not from the cache and not written to it.
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cache_write_1h: u64,
}

impl Tokens {
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write + self.cache_write_1h
    }

    fn add(&mut self, other: &Self) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.cache_write_1h += other.cache_write_1h;
    }
}

/// One request to a model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Names the request wherever it is found: a resumed or forked session
    /// repeats its history in a second transcript.
    key: u64,
    at: DateTime<Utc>,
    provider: Provider,
    model: String,
    project: String,
    tokens: Tokens,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct ReadFile {
    len: u64,
    modified: u64,
    entries: Vec<Entry>,
}

/// What each transcript held when it was last read, so a refresh reads only
/// the ones that changed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cache {
    /// Bumped when what is read out of a transcript changes.
    version: u32,
    files: BTreeMap<PathBuf, ReadFile>,
}

const CACHE_VERSION: u32 = 3;

pub fn cache_file() -> PathBuf {
    paths::data_dir().join("agent_token_stats.json")
}

/// Where the transcripts are.
pub fn default_roots() -> Vec<(Provider, PathBuf)> {
    let codex = Provider::Codex.default_home();
    vec![
        (
            Provider::Claude,
            Provider::Claude.default_home().join("projects"),
        ),
        (Provider::Codex, codex.join("sessions")),
        (Provider::Codex, codex.join("archived_sessions")),
    ]
}

impl Cache {
    /// Reads what changed under `roots`, and says whether anything did.
    /// Blocking.
    pub fn refresh(&mut self, roots: &[(Provider, PathBuf)], now: SystemTime) -> bool {
        let mut changed = self.version != CACHE_VERSION;
        if changed {
            *self = Self {
                version: CACHE_VERSION,
                files: BTreeMap::new(),
            };
        }
        let oldest = now.checked_sub(HISTORY).unwrap_or(UNIX_EPOCH);
        let mut files = BTreeMap::new();
        for (provider, root) in roots {
            for entry in walkdir::WalkDir::new(root).into_iter().flatten() {
                if !entry.file_type().is_file()
                    || entry.path().extension().is_none_or(|kind| kind != "jsonl")
                {
                    continue;
                }
                let Ok(metadata) = entry.metadata() else {
                    continue;
                };
                let Ok(modified) = metadata.modified() else {
                    continue;
                };
                if modified < oldest {
                    continue;
                }
                let modified = modified
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |since| since.as_millis() as u64);
                let read = match self.files.remove(entry.path()) {
                    Some(known) if known.len == metadata.len() && known.modified == modified => {
                        known
                    }
                    stale => match read_transcript(*provider, entry.path()) {
                        Ok(entries) => {
                            changed = true;
                            ReadFile {
                                len: metadata.len(),
                                modified,
                                entries,
                            }
                        }
                        Err(error) => {
                            log::warn!("reading a transcript for token counts: {error:#}");
                            // What was held of it is dropped.
                            changed |= stale.is_some();
                            continue;
                        }
                    },
                };
                files.insert(entry.into_path(), read);
            }
        }
        // What is left was not found again.
        changed |= !self.files.is_empty();
        self.files = files;
        changed
    }

    /// Sums what was spent from `since` on. `day` says which day a moment
    /// falls on where the user is.
    pub fn report(&self, since: DateTime<Utc>, day: impl Fn(DateTime<Utc>) -> NaiveDate) -> Report {
        let mut report = Report::default();
        for entry in self.requests(since) {
            let cost = pricing::cost(&entry.model, &entry.tokens);
            report.total.add(entry, cost);
            for spent in [
                report.by_day.entry(day(entry.at)).or_default(),
                report
                    .by_model
                    .entry((entry.provider, entry.model.clone()))
                    .or_default(),
                report.by_project.entry(entry.project.clone()).or_default(),
            ] {
                spent.add(entry, cost);
            }
        }
        report
    }

    /// What `provider` spent from `midnight` on: today's spend, when that is
    /// where the user's day began.
    pub fn spent_today(&self, provider: Provider, midnight: DateTime<Utc>) -> Spent {
        let mut spent = Spent::default();
        for entry in self.requests(midnight) {
            if entry.provider == provider {
                spent.add(entry, pricing::cost(&entry.model, &entry.tokens));
            }
        }
        spent
    }

    /// Each request from `since` on, once: a transcript repeats one as its
    /// reply grows, and a resumed conversation writes it again.
    fn requests(&self, since: DateTime<Utc>) -> impl Iterator<Item = &Entry> {
        let mut requests: HashMap<u64, &Entry> = HashMap::new();
        for entry in self.files.values().flat_map(|file| &file.entries) {
            if entry.at < since {
                continue;
            }
            requests
                .entry(entry.key)
                .and_modify(|known| {
                    if entry.tokens.total() > known.tokens.total() {
                        *known = entry;
                    }
                })
                .or_insert(entry);
        }
        requests.into_values()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Spent {
    pub requests: u64,
    pub tokens: Tokens,
    /// What the tokens with a known price come to.
    pub cost: f64,
    /// Tokens of models without one, which `cost` leaves out.
    pub unpriced: u64,
}

impl Spent {
    fn add(&mut self, entry: &Entry, cost: Option<f64>) {
        self.requests += 1;
        self.tokens.add(&entry.tokens);
        match cost {
            Some(cost) => self.cost += cost,
            None => self.unpriced += entry.tokens.total(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub total: Spent,
    pub by_day: BTreeMap<NaiveDate, Spent>,
    pub by_model: BTreeMap<(Provider, String), Spent>,
    pub by_project: BTreeMap<String, Spent>,
}

fn read_transcript(provider: Provider, path: &Path) -> Result<Vec<Entry>> {
    let mut reader = BufReader::new(std::fs::File::open(path)?);
    let mut line = Vec::new();
    let mut claude = HashMap::new();
    let mut codex = CodexReader::default();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        // Most lines carry no count, and some carry a whole image: look before
        // parsing.
        let wanted: &[&[u8]] = match provider {
            Provider::Claude => &[b"\"usage\""],
            Provider::Codex => &[
                b"\"token_count\"",
                b"\"turn_context\"",
                b"\"session_meta\"",
                b"\"thread_settings_applied\"",
            ],
        };
        if !wanted
            .iter()
            .any(|wanted| line.windows(wanted.len()).any(|part| part == *wanted))
        {
            continue;
        }
        // The last line of a session still being written may be cut short.
        let Ok(value) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        match provider {
            Provider::Claude => {
                if let Some(entry) = claude_entry(&value) {
                    // One message is written once per block, each time with
                    // the count so far.
                    claude
                        .entry(entry.key)
                        .and_modify(|known: &mut Entry| {
                            if entry.tokens.total() > known.tokens.total() {
                                known.tokens = entry.tokens;
                            }
                        })
                        .or_insert(entry);
                }
            }
            Provider::Codex => codex.read(&value),
        }
    }
    let mut entries = match provider {
        Provider::Claude => claude.into_values().collect(),
        Provider::Codex => codex.entries,
    };
    entries.sort_by_key(|entry| (entry.at, entry.key));
    Ok(entries)
}

fn key_of(parts: impl std::hash::Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    parts.hash(&mut hasher);
    hasher.finish()
}

fn time_of(value: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value.get("timestamp")?.as_str()?)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

fn claude_entry(value: &Value) -> Option<Entry> {
    if value.get("type")?.as_str()? != "assistant" {
        return None;
    }
    let message = value.get("message")?;
    let usage = message.get("usage")?;
    let model = message.get("model")?.as_str()?;
    // What the CLI wrote itself, such as an error, cost nothing.
    if model == "<synthetic>" {
        return None;
    }
    let count = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
    let written = count("cache_creation_input_tokens");
    let written_1h = usage
        .get("cache_creation")
        .and_then(|written| written.get("ephemeral_1h_input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(written);
    let fast = usage.get("speed").and_then(Value::as_str) == Some("fast");
    Some(Entry {
        key: key_of(message.get("id")?.as_str()?),
        at: time_of(value)?,
        provider: Provider::Claude,
        model: if fast {
            format!("{model}{}", pricing::FAST)
        } else {
            model.to_string()
        },
        project: value
            .get("cwd")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        tokens: Tokens {
            input: count("input_tokens"),
            output: count("output_tokens"),
            cache_read: count("cache_read_input_tokens"),
            cache_write: written - written_1h,
            cache_write_1h: written_1h,
        },
    })
}

/// Codex counts a session's tokens so far, so what a request took is the
/// difference between two counts.
#[derive(Default)]
struct CodexReader {
    model: String,
    project: String,
    /// `None` before the first count of the file.
    counted: Option<CodexCount>,
    entries: Vec<Entry>,
    /// The session the file is of: what the first line says, as a fork can
    /// have its parent's copied after it.
    session: Option<String>,
    /// The session is a fork, and what was read so far can be a copy of its
    /// parent's lines, which are counted where they were first written.
    copying: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
struct CodexCount {
    input: u64,
    cached: u64,
    output: u64,
}

impl CodexCount {
    fn of(value: &Value) -> Self {
        let count = |key: &str| value.get(key).and_then(Value::as_u64).unwrap_or(0);
        Self {
            input: count("input_tokens"),
            cached: count("cached_input_tokens"),
            output: count("output_tokens"),
        }
    }

    fn since(self, earlier: Self) -> Option<Self> {
        Some(Self {
            input: self.input.checked_sub(earlier.input)?,
            cached: self.cached.checked_sub(earlier.cached)?,
            output: self.output.checked_sub(earlier.output)?,
        })
    }
}

impl CodexReader {
    fn read(&mut self, value: &Value) {
        let Some(payload) = value.get("payload") else {
            return;
        };
        let text = |key: &str| payload.get(key).and_then(Value::as_str);
        match value.get("type").and_then(Value::as_str) {
            Some(kind @ ("session_meta" | "turn_context")) => {
                if kind == "session_meta" && self.session.is_none() {
                    self.session = text("id").map(str::to_string);
                    self.copying = text("forked_from_id").is_some();
                }
                if let Some(model) = text("model") {
                    self.model = model.to_string();
                }
                if let Some(project) = text("cwd") {
                    self.project = project.to_string();
                }
            }
            // Codex ends what it copies into a fork with the fork's own settings.
            Some("event_msg")
                if self.copying
                    && text("type") == Some("thread_settings_applied")
                    && text("thread_id") == self.session.as_deref() =>
            {
                self.copying = false;
                self.entries.clear();
            }
            Some("event_msg") if text("type") == Some("token_count") => {
                let Some(info) = payload.get("info") else {
                    return;
                };
                let Some(total) = info.get("total_token_usage").map(CodexCount::of) else {
                    return;
                };
                let last = info.get("last_token_usage").map(CodexCount::of);
                // A count lower than the one before it began again, as after a
                // compaction: the request's own count is all there is.
                // So it is for the first: a fork goes on from its parent's total.
                let spent = match self.counted.replace(total) {
                    Some(earlier) => total.since(earlier).or(last),
                    None => last.or(Some(total)),
                };
                let Some(spent) = spent else {
                    return;
                };
                let Some(at) = time_of(value).filter(|_| spent != CodexCount::default()) else {
                    return;
                };
                let cached = spent.cached.min(spent.input);
                self.entries.push(Entry {
                    key: key_of((at.timestamp_millis(), total)),
                    at,
                    provider: Provider::Codex,
                    model: self.model.clone(),
                    project: self.project.clone(),
                    tokens: Tokens {
                        input: spent.input - cached,
                        cache_read: cached,
                        output: spent.output,
                        ..Tokens::default()
                    },
                });
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fast_request_is_not_priced_as_an_ordinary_one() {
        let mut line: Value =
            serde_json::from_str(&claude_line("a", "2026-12-01T10:00:00Z", 5)).unwrap();
        assert_eq!(claude_entry(&line).unwrap().model, "claude-opus-5-6");
        line["message"]["usage"]["speed"] = "fast".into();
        let model = claude_entry(&line).unwrap().model;
        assert_eq!(model, "claude-opus-5-6 (fast)");
        assert_eq!(
            pricing::cost(
                &model,
                &Tokens {
                    output: 5,
                    ..Tokens::default()
                }
            ),
            None
        );
    }

    fn claude_line(id: &str, at: &str, output: u64) -> String {
        serde_json::json!({
            "type": "assistant", "timestamp": at, "cwd": "/work/app",
            "message": {"id": id, "model": "claude-opus-5-6", "usage": {
                "input_tokens": 2, "output_tokens": output, "cache_read_input_tokens": 10,
                "cache_creation_input_tokens": 7,
                "cache_creation": {"ephemeral_1h_input_tokens": 4}
            }}
        })
        .to_string()
    }

    fn codex_line(at: &str, total: [u64; 3], last: [u64; 3]) -> String {
        let count = |[input, cached, output]: [u64; 3]| {
            serde_json::json!({
                "input_tokens": input, "cached_input_tokens": cached, "output_tokens": output
            })
        };
        serde_json::json!({
            "type": "event_msg", "timestamp": at,
            "payload": {"type": "token_count", "info": {
                "total_token_usage": count(total), "last_token_usage": count(last)
            }}
        })
        .to_string()
    }

    fn write(path: &Path, lines: &[String]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, lines.join("\n")).unwrap();
    }

    fn report(cache: &Cache) -> Report {
        cache.report(DateTime::UNIX_EPOCH, |at| at.date_naive())
    }

    #[test]
    fn a_message_counts_once_however_often_it_was_written() {
        let dir = tempfile::tempdir().unwrap();
        let roots = [(Provider::Claude, dir.path().to_path_buf())];
        let day_one = "2026-12-20T10:00:00.000Z";
        write(
            &dir.path().join("p/one.jsonl"),
            &[
                claude_line("m1", day_one, 1),
                claude_line("m1", day_one, 5),
                claude_line("m2", "2026-12-21T10:00:00.000Z", 3),
                "{\"type\":\"assistant\",\"usage\"".to_string(),
            ],
        );
        // The same conversation, resumed into a second transcript.
        write(
            &dir.path().join("p/two.jsonl"),
            &[claude_line("m1", day_one, 5)],
        );
        let mut cache = Cache::default();
        cache.refresh(&roots, SystemTime::now());
        let report = report(&cache);
        assert_eq!(report.total.requests, 2);
        assert_eq!(
            report.total.tokens,
            Tokens {
                input: 4,
                output: 8,
                cache_read: 20,
                cache_write: 6,
                cache_write_1h: 8,
            }
        );
        assert_eq!(report.by_day.len(), 2);
        assert_eq!(report.by_project["/work/app"].requests, 2);
        assert!(report.total.cost > 0.0);
        assert_eq!(report.total.unpriced, 0);
    }

    #[test]
    fn a_refresh_says_whether_anything_changed() {
        let dir = tempfile::tempdir().unwrap();
        let roots = [(Provider::Claude, dir.path().to_path_buf())];
        let file = dir.path().join("p/one.jsonl");
        let line = || claude_line("m1", "2026-12-20T10:00:00.000Z", 1);
        let mut cache = Cache::default();
        assert!(cache.refresh(&roots, SystemTime::now()), "a new cache");
        assert!(!cache.refresh(&roots, SystemTime::now()), "nothing there");

        write(&file, &[line()]);
        assert!(cache.refresh(&roots, SystemTime::now()), "a new transcript");
        assert!(!cache.refresh(&roots, SystemTime::now()), "as it was");

        write(&file, &[line(), line()]);
        assert!(cache.refresh(&roots, SystemTime::now()), "it grew");

        std::fs::remove_file(&file).unwrap();
        assert!(cache.refresh(&roots, SystemTime::now()), "it went");
    }

    #[test]
    fn codex_counts_are_differences_and_survive_a_restart_of_the_count() {
        let dir = tempfile::tempdir().unwrap();
        let context = |model: &str| {
            serde_json::json!({"type": "turn_context", "payload": {"model": model, "cwd": "/c"}})
                .to_string()
        };
        write(
            &dir.path().join("rollout.jsonl"),
            &[
                context("gpt-6.1-sol"),
                codex_line("2026-12-20T10:00:00Z", [100, 40, 10], [100, 40, 10]),
                // Written again with nothing new.
                codex_line("2026-12-20T10:00:01Z", [100, 40, 10], [100, 40, 10]),
                context("mystery"),
                codex_line("2026-12-20T10:00:02Z", [150, 60, 15], [50, 20, 5]),
                codex_line("2026-12-20T10:00:03Z", [30, 0, 2], [30, 0, 2]),
            ],
        );
        let mut cache = Cache::default();
        cache.refresh(
            &[(Provider::Codex, dir.path().to_path_buf())],
            SystemTime::now(),
        );
        let report = report(&cache);
        let sol = &report.by_model[&(Provider::Codex, "gpt-6.1-sol".to_string())];
        assert_eq!(sol.requests, 1);
        assert_eq!((sol.tokens.input, sol.tokens.cache_read), (60, 40));
        let mystery = &report.by_model[&(Provider::Codex, "mystery".to_string())];
        assert_eq!((mystery.requests, mystery.tokens.output), (2, 7));
        assert_eq!(mystery.cost, 0.0);
        assert_eq!(mystery.unpriced, 55 + 32);
    }

    #[test]
    fn a_refresh_reads_changed_files_and_forgets_deleted_and_old_ones() {
        let dir = tempfile::tempdir().unwrap();
        let roots = [(Provider::Claude, dir.path().to_path_buf())];
        let at = "2026-12-20T10:00:00Z";
        let (kept, gone) = (dir.path().join("kept.jsonl"), dir.path().join("gone.jsonl"));
        write(&kept, &[claude_line("a", at, 1)]);
        write(&gone, &[claude_line("b", at, 1)]);
        let mut cache = Cache::default();
        cache.refresh(&roots, SystemTime::now());
        assert_eq!(report(&cache).total.requests, 2);

        std::fs::remove_file(&gone).unwrap();
        write(&kept, &[claude_line("a", at, 1), claude_line("c", at, 1)]);
        cache.refresh(&roots, SystemTime::now());
        assert_eq!(report(&cache).total.requests, 2);
        assert_eq!(cache.files.len(), 1);

        let stored: Cache = serde_json::from_slice(&serde_json::to_vec(&cache).unwrap()).unwrap();
        assert_eq!(stored, cache);

        cache.refresh(&roots, SystemTime::now() + HISTORY * 2);
        assert_eq!(report(&cache), Report::default());
    }

    #[test]
    fn a_period_starts_where_it_is_told_to() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join("a.jsonl"),
            &[
                claude_line("a", "2026-12-20T09:59:59Z", 1),
                claude_line("b", "2026-12-20T10:00:00Z", 1),
            ],
        );
        let mut cache = Cache::default();
        cache.refresh(
            &[(Provider::Claude, dir.path().to_path_buf())],
            SystemTime::now(),
        );
        let since = "2026-12-20T10:00:00Z".parse().unwrap();
        assert_eq!(cache.report(since, |at| at.date_naive()).total.requests, 1);
    }

    #[test]
    fn today_s_spend_is_one_provider_s_and_starts_at_the_local_midnight() {
        let dir = tempfile::tempdir().unwrap();
        let (claude, codex) = (dir.path().join("claude"), dir.path().join("codex"));
        // Midnight of the 21st, seven hours east of Greenwich.
        let midnight: DateTime<Utc> = "2026-12-20T17:00:00Z".parse().unwrap();
        write(
            &claude.join("one.jsonl"),
            &[
                claude_line("yesterday", "2026-12-20T16:59:59Z", 1000),
                claude_line("at-midnight", "2026-12-20T17:00:00Z", 1),
                claude_line("later", "2026-12-21T03:00:00Z", 2),
            ],
        );
        // The same conversation, resumed into a second transcript.
        write(
            &claude.join("two.jsonl"),
            &[claude_line("later", "2026-12-21T03:00:00Z", 2)],
        );
        write(
            &codex.join("rollout.jsonl"),
            &[codex_line(
                "2026-12-21T01:00:00Z",
                [100, 40, 10],
                [100, 40, 10],
            )],
        );
        let mut cache = Cache::default();
        cache.refresh(
            &[(Provider::Claude, claude), (Provider::Codex, codex)],
            SystemTime::now(),
        );

        let spent = cache.spent_today(Provider::Claude, midnight);
        assert_eq!(spent.requests, 2);
        assert_eq!(spent.tokens.output, 3);
        assert!(spent.cost > 0.0);
        assert_eq!(spent.unpriced, 0);

        // Codex's lines name no model, which has no price.
        let spent = cache.spent_today(Provider::Codex, midnight);
        assert_eq!((spent.requests, spent.tokens.total()), (1, 110));
        assert_eq!((spent.cost, spent.unpriced), (0.0, 110));

        let tomorrow = midnight + chrono::Duration::days(1);
        assert_eq!(
            cache.spent_today(Provider::Claude, tomorrow),
            Spent::default()
        );
    }

    fn codex_total(files: &[(&str, Vec<String>)]) -> u64 {
        let dir = tempfile::tempdir().unwrap();
        for (name, lines) in files {
            write(&dir.path().join(name), lines);
        }
        let mut cache = Cache::default();
        cache.refresh(
            &[(Provider::Codex, dir.path().to_path_buf())],
            SystemTime::now(),
        );
        report(&cache).total.tokens.total()
    }

    fn codex_meta(id: &str, forked_from: Option<&str>) -> String {
        serde_json::json!({
            "type": "session_meta",
            "payload": {"id": id, "forked_from_id": forked_from, "cwd": "/c"}
        })
        .to_string()
    }

    fn codex_settings(id: &str) -> String {
        serde_json::json!({
            "type": "event_msg",
            "payload": {"type": "thread_settings_applied", "thread_id": id}
        })
        .to_string()
    }

    /// As `Session::record_initial_history` in Codex 0.165 writes them: the
    /// fork goes on from its parent's total, and has either a reference to the
    /// parent's lines or a copy of them, written anew at the time of the fork
    /// and closed by the fork's own settings.
    #[test]
    fn what_a_forked_session_carries_over_counts_once() {
        let parent = vec![
            codex_meta("p", None),
            codex_settings("p"),
            codex_line("2026-12-20T10:00:00Z", [100, 0, 10], [100, 0, 10]),
            codex_line("2026-12-20T10:00:05Z", [200, 0, 20], [100, 0, 10]),
        ];
        let first = codex_line("2026-12-20T11:01:00Z", [250, 0, 25], [50, 0, 5]);
        let referenced = vec![
            codex_meta("r", Some("p")),
            codex_settings("r"),
            first.clone(),
        ];
        assert_eq!(
            codex_total(&[("p.jsonl", parent.clone()), ("r.jsonl", referenced)]),
            220 + 55
        );
        let copied = vec![
            codex_meta("c", Some("p")),
            codex_settings("p"),
            codex_line("2026-12-20T11:00:00.001Z", [100, 0, 10], [100, 0, 10]),
            codex_line("2026-12-20T11:00:00.002Z", [200, 0, 20], [100, 0, 10]),
            codex_settings("c"),
            first,
            // Settings changed later close nothing.
            codex_settings("c"),
        ];
        assert_eq!(
            codex_total(&[("p.jsonl", parent), ("c.jsonl", copied)]),
            220 + 55
        );
    }
}
