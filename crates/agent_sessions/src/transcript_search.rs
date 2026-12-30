//! Finding a phrase inside what was said in a session, not only in what its
//! row shows.
//!
//! An on-demand streaming scan rather than an index. Measured on a real
//! history of 54 transcripts and 549 MB, a release build reads, lowercases and
//! tests every line in about 0.7 s, under the second an index would have to
//! save; the caps below keep the worst case near that.

use anyhow::Result;
use std::{
    fs::File,
    io::{BufRead, BufReader, ErrorKind, Read as _},
    path::Path,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

/// Bytes of one transcript a search reads before it gives up on that session.
/// The largest transcript measured was 163 MB, almost all of it tool output.
const SESSION_BYTE_CAP: u64 = 64 * 1024 * 1024;

/// Bytes one search reads across every session it is asked about.
const SEARCH_BYTE_CAP: u64 = 512 * 1024 * 1024;

/// A line longer than this is skipped unread. Such lines are pasted images and
/// whole files returned by tools, not something a person said, and holding one
/// in memory to parse it would cost more than everything else in the scan.
const MAX_LINE_BYTES: u64 = 2 * 1024 * 1024;

const READ_BUFFER_BYTES: usize = 256 * 1024;

/// Characters of context a snippet keeps on each side of the hit.
const SNIPPET_CONTEXT: usize = 60;

/// Where a session's conversation mentions the query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptHit {
    /// One line of text around the first hit, control characters removed and
    /// `…` where it was cut.
    pub snippet: String,
}

/// One query run over many sessions, with the budget and the cancellation they
/// share.
///
/// Held behind an `Arc` by the caller: every session is searched on a
/// background thread, and the next keystroke cancels the run by flipping one
/// flag here rather than waiting for a transcript to finish.
pub struct TranscriptSearch {
    needle: String,
    /// Whether a raw JSON line can be tested for the needle before it is
    /// parsed. JSON escapes quotes, backslashes and control characters, so a
    /// needle holding one of them does not appear verbatim in the line.
    raw_prefilter: bool,
    remaining: AtomicU64,
    cancelled: AtomicBool,
}

impl TranscriptSearch {
    /// `None` for a query with nothing to look for.
    pub fn new(query: &str) -> Option<Self> {
        Self::with_budget(query, SEARCH_BYTE_CAP)
    }

    pub fn with_budget(query: &str, total_bytes: u64) -> Option<Self> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return None;
        }
        let raw_prefilter = !needle
            .chars()
            .any(|character| character == '"' || character == '\\' || character.is_control());
        Some(Self {
            needle,
            raw_prefilter,
            remaining: AtomicU64::new(total_bytes),
            cancelled: AtomicBool::new(false),
        })
    }

    /// The query as it is compared: trimmed and lowercased.
    pub fn needle(&self) -> &str {
        &self.needle
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// Takes `bytes` from the shared budget. `false` once it was already spent;
    /// the read that crosses the line is still allowed, so no session is cut
    /// off in the middle of a line it already paid for.
    pub(crate) fn spend(&self, bytes: u64) -> bool {
        self.remaining
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                (left > 0).then(|| left.saturating_sub(bytes))
            })
            .is_ok()
    }

    /// A snippet around the first place `text` contains the query,
    /// case-insensitively.
    pub fn snippet_in(&self, text: &str) -> Option<String> {
        let lowered = text.to_lowercase();
        let hit_start = lowered.find(&self.needle)?;
        let hit_end = hit_start + self.needle.len();

        // Lowercasing can change a character's length ('İ' becomes two
        // characters), so the hit's offsets in `lowered` are walked back to
        // offsets in `text` rather than reused.
        let mut lowered_offset = 0;
        let mut start = None;
        let mut end = text.len();
        for (index, character) in text.char_indices() {
            if lowered_offset >= hit_end {
                end = index;
                break;
            }
            let width: usize = character.to_lowercase().map(char::len_utf8).sum();
            if start.is_none() && lowered_offset + width > hit_start {
                start = Some(index);
            }
            lowered_offset += width;
        }
        let start = start?;

        let window_start = text[..start]
            .char_indices()
            .rev()
            .take(SNIPPET_CONTEXT)
            .last()
            .map_or(start, |(index, _)| index);
        let window_end = text[end..]
            .char_indices()
            .nth(SNIPPET_CONTEXT)
            .map_or(text.len(), |(index, _)| end + index);

        let mut snippet = String::new();
        if window_start > 0 {
            snippet.push('…');
        }
        snippet.push_str(crate::claude_log::one_line(&text[window_start..window_end]).trim_start());
        if window_end < text.len() {
            snippet.push('…');
        }
        Some(snippet)
    }

    /// Searches the JSONL transcript at `path`. A transcript that is gone is no
    /// hit rather than an error: the list it came from may be older than the
    /// disk.
    pub(crate) fn search_file(
        &self,
        path: Option<&Path>,
        texts_of: impl FnMut(&str) -> Vec<String>,
    ) -> Result<Option<TranscriptHit>> {
        let Some(path) = path else {
            return Ok(None);
        };
        let Some(file) = open(path)? else {
            return Ok(None);
        };
        self.search_lines(BufReader::with_capacity(READ_BUFFER_BYTES, file), texts_of)
    }

    /// [`Self::read_lines`] over the transcript at `path`, for a store that has
    /// to put its messages together before it can look in them. Nothing past
    /// the session cap is read, not even the rest of a line.
    pub(crate) fn read_transcript(
        &self,
        path: &Path,
        read_line: impl FnMut(&str) -> bool,
    ) -> Result<()> {
        let Some(file) = open(path)? else {
            return Ok(());
        };
        let file = file.take(SESSION_BYTE_CAP);
        self.read_lines(BufReader::with_capacity(READ_BUFFER_BYTES, file), read_line)
    }

    /// The first hit in what `texts_of` says each line holds, reading one line
    /// at a time until the hit, the end, a cap, or a cancel.
    ///
    /// `texts_of` is the provider's knowledge of its format: it gets a line
    /// that is valid UTF-8 and returns the spoken text in it, or nothing for a
    /// line that is not a message or cannot be parsed.
    pub(crate) fn search_lines<R: BufRead>(
        &self,
        reader: R,
        mut texts_of: impl FnMut(&str) -> Vec<String>,
    ) -> Result<Option<TranscriptHit>> {
        let mut hit = None;
        self.read_lines(reader, |line| {
            if self.raw_prefilter && !line.to_lowercase().contains(&self.needle) {
                return true;
            }
            hit = texts_of(line)
                .iter()
                .find_map(|spoken| self.snippet_in(spoken))
                .map(|snippet| TranscriptHit { snippet });
            hit.is_none()
        })?;
        Ok(hit)
    }

    /// Hands `read_line` each line of `reader` that is UTF-8 and short enough to
    /// hold, until it answers `false`, or the end, a cap, or a cancel. Every
    /// byte read is charged to the budget, those of a line passed over too.
    fn read_lines<R: BufRead>(
        &self,
        mut reader: R,
        mut read_line: impl FnMut(&str) -> bool,
    ) -> Result<()> {
        let mut line = Vec::new();
        let mut session_read = 0u64;
        loop {
            // Spending nothing asks whether anything is left, before a line that
            // may be very long is read for a search that cannot pay for it.
            if self.is_cancelled() || session_read >= SESSION_BYTE_CAP || !self.spend(0) {
                return Ok(());
            }
            line.clear();
            let mut read = (&mut reader)
                .take(MAX_LINE_BYTES + 1)
                .read_until(b'\n', &mut line)? as u64;
            if read == 0 {
                return Ok(());
            }
            let whole = line.last() == Some(&b'\n') || read <= MAX_LINE_BYTES;
            if !whole {
                read += reader.skip_until(b'\n')? as u64;
            }
            session_read += read;
            if !self.spend(read) {
                return Ok(());
            }
            if !whole {
                continue;
            }
            if let Ok(text) = std::str::from_utf8(&line)
                && !read_line(text)
            {
                return Ok(());
            }
        }
    }

    /// The first hit among texts a store hands over already split, such as
    /// rows of a database. Charged against the same budget as a file.
    pub(crate) fn search_texts(
        &self,
        texts: impl IntoIterator<Item = Result<String>>,
    ) -> Result<Option<TranscriptHit>> {
        let mut session_read = 0u64;
        for text in texts {
            if self.is_cancelled() || session_read >= SESSION_BYTE_CAP {
                return Ok(None);
            }
            let text = text?;
            session_read += text.len() as u64;
            if !self.spend(text.len() as u64) {
                return Ok(None);
            }
            if let Some(snippet) = self.snippet_in(&text) {
                return Ok(Some(TranscriptHit { snippet }));
            }
        }
        Ok(None)
    }
}

/// `None` for a transcript that is gone.
fn open(path: &Path) -> Result<Option<File>> {
    match File::open(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn search(query: &str) -> TranscriptSearch {
        TranscriptSearch::new(query).expect("a query with text in it")
    }

    /// Every line is one message whose text is the `text` field.
    fn texts_of(line: &str) -> Vec<String> {
        serde_json::from_str::<serde_json::Value>(line)
            .ok()
            .and_then(|value| value.get("text")?.as_str().map(str::to_owned))
            .into_iter()
            .collect()
    }

    fn line(text: &str) -> String {
        format!("{}\n", serde_json::json!({ "text": text }))
    }

    fn first_hit(search: &TranscriptSearch, transcript: &str) -> Option<String> {
        search
            .search_lines(Cursor::new(transcript.as_bytes()), texts_of)
            .expect("an in-memory read cannot fail")
            .map(|hit| hit.snippet)
    }

    #[test]
    fn a_blank_query_searches_nothing() {
        assert!(TranscriptSearch::new("").is_none());
        assert!(TranscriptSearch::new("   ").is_none());
    }

    #[test]
    fn a_word_said_in_a_message_is_found_case_insensitively() {
        let transcript = [line("first"), line("We fixed the Flaky Relay test today")].concat();
        assert_eq!(
            first_hit(&search("flaky relay"), &transcript).as_deref(),
            Some("We fixed the Flaky Relay test today")
        );
        assert_eq!(first_hit(&search("never said"), &transcript), None);
    }

    #[test]
    fn a_key_of_the_json_is_not_something_said() {
        assert_eq!(first_hit(&search("text"), &line("hello")), None);
    }

    #[test]
    fn a_long_message_is_cut_around_the_hit() {
        let text = format!("{}needle{}", "a".repeat(200), "b".repeat(200));
        let snippet = first_hit(&search("NEEDLE"), &line(&text)).expect("a hit");
        assert_eq!(
            snippet,
            format!("…{}needle{}…", "a".repeat(60), "b".repeat(60))
        );
    }

    #[test]
    fn a_snippet_is_one_line_without_control_characters() {
        let snippet = search("bell")
            .snippet_in("line one\n\tthe bell\u{7} rang\r\nline two")
            .expect("a hit");
        assert_eq!(snippet, "line one the bell rang line two");
    }

    #[test]
    fn multibyte_text_is_cut_on_character_boundaries() {
        let text = format!("{}Lỗi kết nối relay{}", "ệ".repeat(100), "ữ".repeat(100));
        let snippet = search("KẾT NỐI").snippet_in(&text).expect("a hit");
        assert_eq!(
            snippet,
            format!("…{}Lỗi kết nối relay{}…", "ệ".repeat(56), "ữ".repeat(54))
        );
    }

    #[test]
    fn a_character_that_grows_when_lowercased_still_maps_back() {
        // 'İ' lowercases to two characters, so offsets in the lowered text run
        // ahead of the original.
        let text = format!("{}needle", "İ".repeat(100));
        let snippet = search("needle").snippet_in(&text).expect("a hit");
        assert_eq!(snippet, format!("…{}needle", "İ".repeat(60)));
    }

    #[test]
    fn a_query_json_escapes_is_still_found() {
        let transcript = line(r#"she said "deploy now" twice"#);
        assert_eq!(
            first_hit(&search(r#""deploy now""#), &transcript).as_deref(),
            Some(r#"she said "deploy now" twice"#)
        );
    }

    #[test]
    fn a_malformed_or_non_utf8_line_is_skipped_and_the_rest_still_read() {
        let mut transcript = b"{not json at all needle\n".to_vec();
        transcript.extend_from_slice(b"\xff\xfe needle\n");
        transcript.extend_from_slice(line("the needle is here").as_bytes());
        let hit = search("needle")
            .search_lines(Cursor::new(transcript), texts_of)
            .expect("an in-memory read cannot fail");
        assert_eq!(
            hit.map(|hit| hit.snippet).as_deref(),
            Some("the needle is here")
        );
    }

    #[test]
    fn a_huge_line_is_skipped_without_losing_the_next_one() {
        let huge = line(&format!("needle {}", "x".repeat(MAX_LINE_BYTES as usize)));
        let transcript = [huge, line("a later needle")].concat();
        assert_eq!(
            first_hit(&search("needle"), &transcript).as_deref(),
            Some("a later needle")
        );
    }

    #[test]
    fn a_final_line_without_a_newline_is_read() {
        let transcript = line("the needle").trim_end().to_string();
        assert_eq!(
            first_hit(&search("needle"), &transcript).as_deref(),
            Some("the needle")
        );
    }

    #[test]
    fn a_spent_budget_stops_every_session_after_it() {
        let transcript = [line("filler filler filler"), line("needle")].concat();
        let search = TranscriptSearch::with_budget("needle", 10).expect("a query");
        assert_eq!(
            first_hit(&search, &transcript),
            None,
            "the first line spent the budget"
        );
        assert_eq!(
            first_hit(&search, &line("needle")),
            None,
            "and nothing is left for the next session"
        );
    }

    #[test]
    fn a_cancelled_search_reads_nothing_more() {
        let search = search("needle");
        search.cancel();
        assert_eq!(first_hit(&search, &line("needle")), None);
        assert_eq!(
            search
                .search_texts([Ok("needle".to_string())])
                .expect("texts in memory"),
            None
        );
    }

    #[test]
    fn texts_handed_over_whole_are_searched_in_order() {
        let hit = search("second")
            .search_texts([Ok("first one".into()), Ok("the second one".into())])
            .expect("texts in memory");
        assert_eq!(
            hit.map(|hit| hit.snippet).as_deref(),
            Some("the second one")
        );
    }

    /// The measurement behind scanning on demand instead of keeping an index.
    /// Run it in release to see what a user would.
    #[test]
    #[ignore = "reads every agent's real history on this machine"]
    fn searching_the_real_history_takes() {
        let providers = crate::default_providers();
        let sessions = crate::list_all(&providers);
        let bytes: u64 = sessions.iter().map(|session| session.log_bytes).sum();
        let search = TranscriptSearch::new("zz-a-phrase-nobody-said-zz").unwrap();
        let started = std::time::Instant::now();
        let mut hits = 0;
        for session in &sessions {
            let provider = crate::provider_for(session.agent);
            if provider
                .search_transcript(session, &search)
                .unwrap()
                .is_some()
            {
                hits += 1;
            }
        }
        eprintln!(
            "{} sessions, {bytes} transcript bytes, {hits} hits in {:?}",
            sessions.len(),
            started.elapsed()
        );
        assert_eq!(hits, 0);
    }

    #[test]
    fn a_missing_transcript_is_no_hit() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let hit = search("needle")
            .search_file(Some(&directory.path().join("gone.jsonl")), texts_of)
            .expect("a missing file is not an error");
        assert_eq!(hit, None);
        assert_eq!(
            search("needle")
                .search_file(None, texts_of)
                .expect("no path is not an error"),
            None
        );
    }
}
