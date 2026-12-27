//! What one browser tab has collected from its page, kept within fixed caps:
//! a page that logs without pause costs a bounded amount of memory.

use std::collections::{HashMap, VecDeque};

use gpui::SharedString;

use super::devtools_protocol::{
    ConsoleLevel, DevtoolsBatch, DevtoolsEntry, MAX_TEXT_BYTES, RequestKind, VitalName, cut,
};

pub(crate) const MAX_CONSOLE_ENTRIES: usize = 1_000;
pub(crate) const MAX_REQUESTS: usize = 500;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ConsoleEntry {
    pub(crate) level: ConsoleLevel,
    pub(crate) text: SharedString,
    pub(crate) stack: Option<SharedString>,
    pub(crate) source: Option<SharedString>,
    pub(crate) time: f64,
    /// How many identical messages in a row this entry stands for.
    pub(crate) repeats: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RequestEntry {
    /// The page's id for a request a script made by the document shown now.
    /// Requests of documents left behind, and resources, get ids of their own
    /// that no page id reaches.
    pub(crate) id: u64,
    /// Which document of the tab made it, counted up on each navigation.
    pub(crate) epoch: u64,
    pub(crate) method: SharedString,
    pub(crate) url: SharedString,
    pub(crate) kind: RequestKind,
    pub(crate) request_headers: Vec<(SharedString, SharedString)>,
    pub(crate) response_headers: Vec<(SharedString, SharedString)>,
    /// `None` while the request is still running.
    pub(crate) status: Option<u16>,
    /// True for a resource the browser loaded itself: it does not say how that
    /// went, so `status` is only what a finished load is taken for.
    pub(crate) status_assumed: bool,
    pub(crate) status_text: SharedString,
    pub(crate) error: Option<SharedString>,
    pub(crate) size: Option<u64>,
    pub(crate) start: f64,
    pub(crate) duration: Option<f64>,
    pub(crate) has_body: bool,
    pub(crate) frames: Option<u64>,
}

impl RequestEntry {
    pub(crate) fn failed(&self) -> bool {
        self.error.is_some() || self.status.is_some_and(|status| status >= 400)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct NavigationTiming {
    pub(crate) dns: f64,
    pub(crate) connect: f64,
    pub(crate) ttfb: f64,
    pub(crate) dom_content_loaded: f64,
    pub(crate) load: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Vitals {
    pub(crate) values: HashMap<VitalName, f64>,
    pub(crate) long_tasks: u32,
    /// The part of each long task past 50 ms, summed, as Lighthouse counts it.
    pub(crate) total_blocking_time: f64,
    pub(crate) navigation: Option<NavigationTiming>,
}

const RESOURCE_IDS: u64 = 1 << 62;
const PRESERVED_IDS: u64 = 1 << 61;
/// Documents navigated away from, remembered so what they still send is known
/// for theirs.
const MAX_OLD_DOCUMENTS: usize = 16;

#[derive(Default)]
pub(crate) struct DevtoolsStore {
    console: VecDeque<ConsoleEntry>,
    /// How many console entries were ever before the first one kept, so a
    /// position counted from it keeps naming the same entry as old ones go.
    console_start: u64,
    requests: HashMap<u64, RequestEntry>,
    request_order: VecDeque<u64>,
    next_resource_id: u64,
    next_preserved_id: u64,
    /// The document shown now, as its capture script names itself.
    document: Option<u64>,
    old_documents: VecDeque<u64>,
    epoch: u64,
    vitals: Vitals,
    dropped: u64,
    error_count: usize,
    pub(crate) preserve_log: bool,
}

impl DevtoolsStore {
    pub(crate) fn console(&self) -> &VecDeque<ConsoleEntry> {
        &self.console
    }

    /// Requests oldest first.
    pub(crate) fn requests(&self) -> impl DoubleEndedIterator<Item = &RequestEntry> + '_ {
        self.request_order
            .iter()
            .filter_map(|id| self.requests.get(id))
    }

    pub(crate) fn request(&self, id: u64) -> Option<&RequestEntry> {
        self.requests.get(&id)
    }

    pub(crate) fn request_count(&self) -> usize {
        self.request_order.len()
    }

    pub(crate) fn vitals(&self) -> &Vitals {
        &self.vitals
    }

    pub(crate) fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Console errors held now, repeats included.
    pub(crate) fn error_count(&self) -> usize {
        self.error_count
    }

    pub(crate) fn failed_request_count(&self) -> usize {
        self.requests().filter(|request| request.failed()).count()
    }

    pub(crate) fn clear(&mut self) {
        let console_start = self.console_start + self.console.len() as u64;
        *self = Self {
            preserve_log: self.preserve_log,
            console_start,
            next_preserved_id: self.next_preserved_id,
            document: self.document,
            old_documents: std::mem::take(&mut self.old_documents),
            epoch: self.epoch,
            ..Self::default()
        };
    }

    /// The page's id for `request`'s body, while the document that kept it is
    /// still the one shown: once the page moved on, the same id names another
    /// document's request.
    pub(crate) fn page_body_id(&self, request: &RequestEntry) -> Option<u64> {
        (request.has_body && request.epoch == self.epoch && request.id < PRESERVED_IDS)
            .then_some(request.id)
    }

    /// The console's Clear: the other panels keep what they hold.
    pub(crate) fn clear_console(&mut self) {
        self.console_start += self.console.len() as u64;
        self.console.clear();
        self.error_count = 0;
    }

    /// The Network panel's Clear.
    pub(crate) fn clear_requests(&mut self) {
        self.requests.clear();
        self.request_order.clear();
    }

    /// The console entry at a position that stays the same while older
    /// entries are dropped: `console_start() + index` when it was listed.
    pub(crate) fn console_entry(&self, position: u64) -> Option<&ConsoleEntry> {
        let index = usize::try_from(position.checked_sub(self.console_start)?).ok()?;
        self.console.get(index)
    }

    /// A line the console prompt writes: what was typed and what it gave, cut
    /// as the page's own lines are.
    pub(crate) fn push_prompt_line(&mut self, level: ConsoleLevel, text: String) {
        let mut text = text;
        cut(&mut text, MAX_TEXT_BYTES);
        let time = self.console.back().map_or(0., |entry| entry.time);
        self.push_console(ConsoleEntry {
            level,
            text: text.into(),
            stack: None,
            source: None,
            time,
            repeats: 1,
        });
    }

    pub(crate) fn console_start(&self) -> u64 {
        self.console_start
    }

    /// The page moved to another document: start over, unless asked not to.
    pub(crate) fn navigated(&mut self) {
        if !self.preserve_log {
            self.clear();
        }
        self.retire_document();
    }

    /// What is held stays, but the next document's ids, which start again
    /// from one, can no longer reach it.
    fn retire_document(&mut self) {
        if let Some(document) = self.document.take() {
            if self.old_documents.len() == MAX_OLD_DOCUMENTS {
                self.old_documents.pop_front();
            }
            self.old_documents.push_back(document);
        }
        self.epoch += 1;
        for id in self.request_order.iter_mut() {
            if *id >= PRESERVED_IDS {
                continue;
            }
            let preserved = PRESERVED_IDS + self.next_preserved_id;
            self.next_preserved_id += 1;
            if let Some(mut request) = self.requests.remove(id) {
                request.id = preserved;
                self.requests.insert(preserved, request);
            }
            *id = preserved;
        }
    }

    pub(crate) fn apply(&mut self, batch: DevtoolsBatch) {
        if let Some(document) = batch.document {
            if self.old_documents.contains(&document) {
                // A document already left: its requests' ids now name the next
                // document's, so only its console lines are kept, and only
                // while the log is.
                if self.preserve_log {
                    for entry in batch.entries {
                        if matches!(entry, DevtoolsEntry::Console { .. }) {
                            self.apply_entry(entry);
                        }
                    }
                }
                return;
            }
            if self.document != Some(document) {
                // A new document whose navigation was not reported first.
                if self.document.is_some() {
                    self.retire_document();
                }
                self.document = Some(document);
            }
        }
        self.dropped = self.dropped.saturating_add(batch.dropped);
        for entry in batch.entries {
            self.apply_entry(entry);
        }
    }

    fn apply_entry(&mut self, entry: DevtoolsEntry) {
        match entry {
            DevtoolsEntry::Console {
                level,
                text,
                stack,
                source,
                time,
            } => self.push_console(ConsoleEntry {
                level,
                text: text.into(),
                stack: stack.map(Into::into),
                source: source.map(Into::into),
                time,
                repeats: 1,
            }),
            DevtoolsEntry::RequestStart {
                id,
                method,
                url,
                request_kind,
                headers,
                time,
            } => {
                if id >= PRESERVED_IDS {
                    return;
                }
                self.push_request(RequestEntry {
                    id,
                    epoch: self.epoch,
                    method: method.into(),
                    url: url.into(),
                    kind: request_kind,
                    request_headers: shared_headers(headers),
                    response_headers: Vec::new(),
                    status: None,
                    status_assumed: false,
                    status_text: SharedString::default(),
                    error: None,
                    size: None,
                    start: time,
                    duration: None,
                    has_body: false,
                    frames: None,
                });
            }
            DevtoolsEntry::RequestEnd {
                id,
                status,
                status_text,
                headers,
                size,
                time,
                error,
                has_body,
                frames,
            } => {
                // An end whose start was dropped or evicted has nothing to
                // finish; showing half a request would only mislead.
                let Some(request) = self.requests.get_mut(&id).filter(|_| id < PRESERVED_IDS)
                else {
                    return;
                };
                request.status = (error.is_none()).then_some(status);
                request.status_text = status_text.into();
                request.response_headers = shared_headers(headers);
                request.size = size;
                request.duration = Some((time - request.start).max(0.));
                request.error = error.map(Into::into);
                request.has_body = has_body;
                request.frames = frames;
            }
            DevtoolsEntry::Resource {
                url,
                request_kind,
                start,
                duration,
                size,
            } => {
                let id = RESOURCE_IDS + self.next_resource_id;
                self.next_resource_id += 1;
                self.push_request(RequestEntry {
                    id,
                    epoch: self.epoch,
                    method: "GET".into(),
                    url: url.into(),
                    kind: request_kind,
                    request_headers: Vec::new(),
                    response_headers: Vec::new(),
                    // The browser does not tell a page the status of what it
                    // loaded for it; what finished loaded.
                    status: Some(200),
                    status_assumed: true,
                    status_text: SharedString::default(),
                    error: None,
                    size,
                    start,
                    duration: Some(duration.max(0.)),
                    has_body: false,
                    frames: None,
                });
            }
            DevtoolsEntry::Vital { name, value } => {
                self.vitals.values.insert(name, value);
            }
            DevtoolsEntry::LongTask { duration } => {
                self.vitals.long_tasks = self.vitals.long_tasks.saturating_add(1);
                self.vitals.total_blocking_time += (duration - 50.).max(0.);
            }
            DevtoolsEntry::Navigation {
                dns,
                connect,
                ttfb,
                dom_content_loaded,
                load,
            } => {
                self.vitals.navigation = Some(NavigationTiming {
                    dns,
                    connect,
                    ttfb,
                    dom_content_loaded,
                    load,
                });
            }
        }
    }

    fn push_console(&mut self, entry: ConsoleEntry) {
        if entry.level == ConsoleLevel::Error {
            self.error_count += 1;
        }
        if let Some(last) = self.console.back_mut()
            && last.level == entry.level
            && last.text == entry.text
            && last.source == entry.source
        {
            last.repeats = last.repeats.saturating_add(1);
            last.time = entry.time;
            return;
        }
        if self.console.len() == MAX_CONSOLE_ENTRIES
            && let Some(evicted) = self.console.pop_front()
        {
            self.console_start += 1;
            if evicted.level == ConsoleLevel::Error {
                self.error_count = self.error_count.saturating_sub(evicted.repeats as usize);
            }
        }
        self.console.push_back(entry);
    }

    fn push_request(&mut self, entry: RequestEntry) {
        if self.requests.insert(entry.id, entry.clone()).is_some() {
            // The page reused an id: keep the newer request in its old place.
            return;
        }
        self.request_order.push_back(entry.id);
        if self.request_order.len() > MAX_REQUESTS
            && let Some(evicted) = self.request_order.pop_front()
        {
            self.requests.remove(&evicted);
        }
    }
}

fn shared_headers(headers: Vec<(String, String)>) -> Vec<(SharedString, SharedString)> {
    headers
        .into_iter()
        .map(|(name, value)| (name.into(), value.into()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn console(level: ConsoleLevel, text: &str) -> DevtoolsEntry {
        DevtoolsEntry::Console {
            level,
            text: text.into(),
            stack: None,
            source: None,
            time: 0.,
        }
    }

    fn start(id: u64) -> DevtoolsEntry {
        DevtoolsEntry::RequestStart {
            id,
            method: "GET".into(),
            url: format!("https://a.test/{id}"),
            request_kind: RequestKind::Fetch,
            headers: Vec::new(),
            time: 10.,
        }
    }

    fn end(id: u64, status: u16, error: Option<&str>) -> DevtoolsEntry {
        DevtoolsEntry::RequestEnd {
            id,
            status,
            status_text: String::new(),
            headers: Vec::new(),
            size: Some(5),
            time: 35.,
            error: error.map(str::to_string),
            has_body: true,
            frames: None,
        }
    }

    fn batch(entries: Vec<DevtoolsEntry>) -> DevtoolsBatch {
        DevtoolsBatch {
            dropped: 0,
            document: None,
            entries,
        }
    }

    fn from_document(document: u64, entries: Vec<DevtoolsEntry>) -> DevtoolsBatch {
        DevtoolsBatch {
            dropped: 0,
            document: Some(document),
            entries,
        }
    }

    fn urls(store: &DevtoolsStore) -> Vec<String> {
        store
            .requests()
            .map(|request| request.url.to_string())
            .collect()
    }

    #[test]
    fn a_preserved_request_keeps_its_row_when_the_next_document_reuses_its_id() {
        let mut store = DevtoolsStore::default();
        store.preserve_log = true;
        store.apply(from_document(10, vec![start(1), end(1, 200, None)]));
        store.navigated();
        store.apply(from_document(
            20,
            vec![DevtoolsEntry::RequestStart {
                id: 1,
                method: "GET".into(),
                url: "https://b.test/1".into(),
                request_kind: RequestKind::Fetch,
                headers: Vec::new(),
                time: 50.,
            }],
        ));
        assert_eq!(urls(&store), vec!["https://a.test/1", "https://b.test/1"]);
        let old = store.requests().next().cloned().expect("kept");
        assert_eq!(old.status, Some(200), "finished as it was");
        assert_eq!(
            store.page_body_id(&old),
            None,
            "the page asked for id 1 would answer with the new document's body"
        );
        let new = store.request(1).cloned().expect("the new request");
        assert_eq!(new.url.as_ref(), "https://b.test/1");
        assert_eq!(new.status, None);
    }

    #[test]
    fn what_a_document_sends_after_it_was_left_lands_on_none_of_the_next_ones_rows() {
        let mut store = DevtoolsStore::default();
        store.preserve_log = true;
        store.apply(from_document(10, vec![start(1)]));
        store.navigated();
        store.apply(from_document(20, vec![start(1)]));
        store.apply(from_document(
            10,
            vec![
                end(1, 500, None),
                start(2),
                console(ConsoleLevel::Log, "late"),
            ],
        ));
        assert_eq!(store.request_count(), 2);
        assert_eq!(store.request(1).and_then(|request| request.status), None);
        assert!(store.request(2).is_none());
        assert_eq!(
            store.console().back().map(|entry| entry.text.as_ref()),
            Some("late")
        );

        store.preserve_log = false;
        store.navigated();
        store.apply(from_document(
            20,
            vec![start(5), console(ConsoleLevel::Log, "x")],
        ));
        assert_eq!(store.request_count(), 0);
        assert!(store.console().is_empty());
    }

    #[test]
    fn a_body_is_asked_of_the_page_only_for_the_document_shown() {
        let mut store = DevtoolsStore::default();
        store.apply(from_document(10, vec![start(3), end(3, 200, None)]));
        let request = store.request(3).cloned().expect("kept");
        assert_eq!(store.page_body_id(&request), Some(3));
        store.preserve_log = true;
        store.navigated();
        assert_eq!(store.page_body_id(&request), None);
    }

    #[test]
    fn a_new_document_unannounced_still_gets_rows_of_its_own() {
        let mut store = DevtoolsStore::default();
        store.apply(from_document(10, vec![start(1)]));
        store.apply(from_document(20, vec![start(1)]));
        assert_eq!(store.request_count(), 2);
    }

    #[test]
    fn a_page_cannot_finish_a_resource_or_a_preserved_request() {
        let mut store = DevtoolsStore::default();
        store.apply(batch(vec![DevtoolsEntry::Resource {
            url: "https://a.test/a.png".into(),
            request_kind: RequestKind::Image,
            start: 0.,
            duration: 3.,
            size: None,
        }]));
        store.apply(batch(vec![end(RESOURCE_IDS, 500, None)]));
        assert_eq!(store.requests().next().and_then(|r| r.status), Some(200));
    }

    #[test]
    fn a_prompt_line_is_cut_as_the_pages_lines_are() {
        let mut store = DevtoolsStore::default();
        store.push_prompt_line(ConsoleLevel::Log, "x".repeat(10 * MAX_TEXT_BYTES));
        let text = &store.console().back().expect("written").text;
        assert!(text.len() <= MAX_TEXT_BYTES);
        assert!(text.ends_with('…'));
    }

    #[test]
    fn the_oldest_console_entry_goes_first_and_its_errors_with_it() {
        let mut store = DevtoolsStore::default();
        store.apply(batch(vec![console(ConsoleLevel::Error, "first")]));
        store.apply(batch(
            (0..MAX_CONSOLE_ENTRIES)
                .map(|index| console(ConsoleLevel::Log, &index.to_string()))
                .collect(),
        ));
        assert_eq!(store.console().len(), MAX_CONSOLE_ENTRIES);
        assert_eq!(
            store.console().front().map(|entry| entry.text.as_ref()),
            Some("0")
        );
        assert_eq!(store.error_count(), 0);
    }

    #[test]
    fn a_console_position_keeps_naming_its_entry_as_old_ones_go() {
        let mut store = DevtoolsStore::default();
        store.apply(batch(vec![
            console(ConsoleLevel::Log, "a"),
            console(ConsoleLevel::Log, "b"),
        ]));
        let position_of_b = store.console_start() + 1;
        store.apply(batch(
            (0..MAX_CONSOLE_ENTRIES - 1)
                .map(|index| console(ConsoleLevel::Log, &index.to_string()))
                .collect(),
        ));
        assert_eq!(
            store
                .console_entry(position_of_b)
                .map(|entry| entry.text.as_ref()),
            Some("b"),
            "\"a\" was dropped, \"b\" stays where it was"
        );
        store.apply(batch(vec![console(ConsoleLevel::Log, "next")]));
        assert_eq!(store.console_entry(position_of_b), None, "now dropped too");
        store.clear();
        assert_eq!(store.console_entry(position_of_b), None);
        store.apply(batch(vec![console(ConsoleLevel::Log, "fresh")]));
        assert_eq!(
            store
                .console_entry(store.console_start())
                .map(|entry| entry.text.as_ref()),
            Some("fresh")
        );
    }

    #[test]
    fn identical_messages_in_a_row_collapse_into_one() {
        let mut store = DevtoolsStore::default();
        store.apply(batch(vec![
            console(ConsoleLevel::Error, "boom"),
            console(ConsoleLevel::Error, "boom"),
            console(ConsoleLevel::Warn, "boom"),
            console(ConsoleLevel::Error, "boom"),
        ]));
        let repeats: Vec<u32> = store.console().iter().map(|entry| entry.repeats).collect();
        assert_eq!(repeats, vec![2, 1, 1]);
        assert_eq!(store.error_count(), 3);
    }

    #[test]
    fn a_request_is_finished_by_its_end_and_an_orphan_end_is_ignored() {
        let mut store = DevtoolsStore::default();
        store.apply(batch(vec![start(1), end(1, 404, None), end(7, 200, None)]));
        let request = store.request(1).expect("kept");
        assert_eq!(request.status, Some(404));
        assert_eq!(request.duration, Some(25.));
        assert!(request.failed());
        assert_eq!(store.request_count(), 1);
    }

    #[test]
    fn a_network_error_has_no_status_and_counts_as_failed() {
        let mut store = DevtoolsStore::default();
        store.apply(batch(vec![start(1), end(1, 0, Some("Failed to fetch"))]));
        let request = store.request(1).expect("kept");
        assert_eq!(request.status, None);
        assert!(request.failed());
        assert_eq!(store.failed_request_count(), 1);
    }

    #[test]
    fn the_oldest_request_goes_first() {
        let mut store = DevtoolsStore::default();
        store.apply(batch((0..=MAX_REQUESTS as u64).map(start).collect()));
        assert_eq!(store.request_count(), MAX_REQUESTS);
        assert!(store.request(0).is_none());
        assert_eq!(store.requests().next().map(|request| request.id), Some(1));
    }

    #[test]
    fn a_page_cannot_pass_a_request_off_as_a_resource() {
        let mut store = DevtoolsStore::default();
        store.apply(batch(vec![
            start(RESOURCE_IDS),
            DevtoolsEntry::Resource {
                url: "https://a.test/a.png".into(),
                request_kind: RequestKind::Image,
                start: 0.,
                duration: 3.,
                size: None,
            },
        ]));
        assert_eq!(store.request_count(), 1);
        assert_eq!(
            store.requests().next().map(|request| request.kind),
            Some(RequestKind::Image)
        );
    }

    #[test]
    fn navigating_clears_unless_the_log_is_preserved() {
        let mut store = DevtoolsStore::default();
        store.apply(DevtoolsBatch {
            dropped: 4,
            document: None,
            entries: vec![console(ConsoleLevel::Error, "x"), start(1)],
        });
        store.preserve_log = true;
        store.navigated();
        assert_eq!(store.console().len(), 1);

        store.preserve_log = false;
        store.navigated();
        assert!(store.console().is_empty());
        assert_eq!(store.request_count(), 0);
        assert_eq!(store.dropped(), 0);
        assert_eq!(store.error_count(), 0);
    }

    #[test]
    fn clearing_keeps_the_preserve_choice() {
        let mut store = DevtoolsStore::default();
        store.preserve_log = true;
        store.clear();
        assert!(store.preserve_log);
    }

    #[test]
    fn long_tasks_add_their_time_past_fifty_milliseconds() {
        let mut store = DevtoolsStore::default();
        store.apply(batch(vec![
            DevtoolsEntry::LongTask { duration: 80. },
            DevtoolsEntry::LongTask { duration: 50. },
        ]));
        assert_eq!(store.vitals().long_tasks, 2);
        assert_eq!(store.vitals().total_blocking_time, 30.);
    }
}
