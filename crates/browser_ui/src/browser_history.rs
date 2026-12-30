//! The pages each browser profile has been to, which the address bar suggests.

use std::{
    cmp::Reverse,
    collections::{HashMap, hash_map::Entry},
    io::Write as _,
    path::{Path, PathBuf},
    sync::{Arc, PoisonError},
};

use anyhow::{Context as _, Result};
use browser_data::profiles::ProfileId;
use futures::lock::Mutex;
use gpui::{App, AppContext as _, Task};
use serde::{Deserialize, Serialize};
use util::ResultExt as _;

use crate::{
    address_masking::{masked_address, masked_title},
    browser_url::is_web_url,
};

pub(crate) const MAX_SUGGESTIONS: usize = 8;
/// The most pages kept for a profile; the ones gone to longest ago go first.
const MAX_VISITED: usize = 2_000;
/// So that one site, however many addresses it makes up, leaves the others room.
const MAX_VISITED_PER_ORIGIN: usize = MAX_VISITED / 10;
/// A longer address is not kept.
const MAX_ADDRESS_BYTES: usize = 2 * 1024;
const MAX_TITLE_CHARACTERS: usize = 200;
const DAY: u64 = 24 * 60 * 60;
/// How long a visit may wait for others to be written with it.
const WRITE_AFTER: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Visit {
    pub(crate) url: String,
    pub(crate) title: String,
    pub(crate) visits: u32,
    /// Seconds since 1970.
    pub(crate) last_visit: u64,
}

impl Visit {
    /// Takes in what was kept apart of the same address. `titled` is when the
    /// title held was seen, which a visit without one since does not change.
    fn merge(&mut self, other: Visit, titled: &mut u64) {
        if !other.title.is_empty() && (self.title.is_empty() || other.last_visit >= *titled) {
            self.title = other.title;
            *titled = other.last_visit;
        }
        self.visits = self.visits.saturating_add(other.visits);
        self.last_visit = self.last_visit.max(other.last_visit);
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct History {
    visited: Vec<Visit>,
}

impl History {
    /// Counts a visit to a web page. Other addresses are not kept.
    pub(crate) fn visit(&mut self, url: &str, title: &str, now: u64) {
        let Some(url) = address_to_keep(url) else {
            return;
        };
        let title = title_to_keep(title.trim(), &url);
        if let Some(visit) = self.visited.iter_mut().find(|visit| visit.url == url) {
            visit.visits = visit.visits.saturating_add(1);
            visit.last_visit = now;
            if !title.is_empty() {
                visit.title = title;
            }
            return;
        }
        let origin = origin_of(&url);
        let of_this_origin = self
            .visited
            .iter()
            .filter(|visit| origin_of(&visit.url) == origin)
            .count();
        if of_this_origin >= MAX_VISITED_PER_ORIGIN {
            self.forget_oldest(|visit| origin_of(&visit.url) == origin);
        } else if self.visited.len() >= MAX_VISITED {
            self.forget_oldest(|_| true);
        }
        self.visited.push(Visit {
            url,
            title,
            visits: 1,
            last_visit: now,
        });
    }

    /// What a file holds, as it would be kept now: one written by an earlier
    /// version has addresses with their secrets still in them.
    fn kept_as_now(self) -> Self {
        let mut visited: Vec<Visit> = Vec::with_capacity(self.visited.len());
        // Where each address is, and when its title was seen.
        let mut places = HashMap::<String, (usize, u64)>::new();
        for mut visit in self.visited {
            let Some(url) = address_to_keep(&visit.url) else {
                continue;
            };
            visit.title = title_to_keep(&visit.title, &url);
            visit.url = url;
            match places.entry(visit.url.clone()) {
                Entry::Occupied(mut place) => {
                    let (index, titled) = place.get_mut();
                    if let Some(held) = visited.get_mut(*index) {
                        held.merge(visit, titled);
                    }
                }
                Entry::Vacant(place) => {
                    place.insert((visited.len(), visit.last_visit));
                    visited.push(visit);
                }
            }
        }
        Self { visited }
    }

    fn forget_oldest(&mut self, among: impl Fn(&Visit) -> bool) {
        let oldest = self
            .visited
            .iter()
            .enumerate()
            .filter(|(_, visit)| among(visit))
            .min_by_key(|(_, visit)| visit.last_visit)
            .map(|(index, _)| index);
        if let Some(oldest) = oldest {
            self.visited.swap_remove(oldest);
        }
    }

    fn record(&mut self, visit: &NewVisit) {
        if let Some(replaced) = visit.replaces.as_deref().and_then(address_to_keep) {
            self.take_back(&replaced);
        }
        self.visit(&visit.url, &visit.title, visit.at);
    }

    /// Undoes one visit to `url`, which the page has since moved on from
    /// without loading anything.
    fn take_back(&mut self, url: &str) {
        let Some(index) = self.visited.iter().position(|visit| visit.url == url) else {
            return;
        };
        if let Some(visit) = self.visited.get_mut(index) {
            visit.visits = visit.visits.saturating_sub(1);
            if visit.visits == 0 {
                self.visited.swap_remove(index);
            }
        }
    }

    /// The pages whose title or address has every word of `typed`, the ones
    /// gone to most and most lately first.
    pub(crate) fn suggest(&self, typed: &str, now: u64) -> Vec<Visit> {
        let words: Vec<String> = typed.split_whitespace().map(str::to_lowercase).collect();
        if words.is_empty() {
            return Vec::new();
        }
        let mut found: Vec<&Visit> = self
            .visited
            .iter()
            .filter(|visit| {
                let text = format!("{} {}", visit.url, visit.title).to_lowercase();
                words.iter().all(|word| text.contains(word.as_str()))
            })
            .collect();
        found.sort_by_key(|visit| Reverse((rank(visit, now), visit.last_visit)));
        found.into_iter().take(MAX_SUGGESTIONS).cloned().collect()
    }
}

/// How much a page is likely to be wanted again: how often it was gone to,
/// counted for less the longer ago the last time was.
fn rank(visit: &Visit, now: u64) -> u64 {
    let weight = match now.saturating_sub(visit.last_visit) / DAY {
        0..=3 => 100,
        4..=13 => 70,
        14..=30 => 50,
        31..=89 => 30,
        _ => 10,
    };
    u64::from(visit.visits) * weight
}

/// The scheme, host and port of a web address.
fn origin_of(url: &str) -> &str {
    let host = url.find("://").map_or(0, |scheme| scheme + 3);
    let end = url
        .get(host..)
        .and_then(|rest| rest.find(['/', '?', '#']))
        .map_or(url.len(), |end| host + end);
    url.get(..end).unwrap_or(url)
}

/// `url` as it is kept: a web address, without the secrets it carries.
fn address_to_keep(url: &str) -> Option<String> {
    if !is_web_url(url) || url.len() > MAX_ADDRESS_BYTES {
        return None;
    }
    // A mask can be longer than what it stands for, and what is kept has to
    // pass here again when it is read back.
    masked_address(url).filter(|address| address.len() <= MAX_ADDRESS_BYTES)
}

/// `title` as it is kept for the page at `address`, itself as kept. Masked
/// before it is cut, which may leave too little of a secret to be told for one.
fn title_to_keep(title: &str, address: &str) -> String {
    masked_title(title, address)
        .chars()
        .take(MAX_TITLE_CHARACTERS)
        .collect()
}

/// The history of every profile, on disk or, in tests, in memory.
#[derive(Default)]
pub(crate) struct KeptHistory {
    folder: Option<PathBuf>,
    memory: HashMap<ProfileId, History>,
    /// Changes are made one at a time, in the order they were asked for.
    turn: Arc<Mutex<()>>,
    /// Visits not on disk yet, which are written together and not one by one.
    waiting: Waiting,
}

type Waiting = Arc<std::sync::Mutex<HashMap<ProfileId, Vec<NewVisit>>>>;

fn lock(waiting: &Waiting) -> std::sync::MutexGuard<'_, HashMap<ProfileId, Vec<NewVisit>>> {
    // Nothing is left half done under it.
    waiting.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A page that was stayed on long enough to count.
#[derive(Clone)]
pub(crate) struct NewVisit {
    pub(crate) url: String,
    pub(crate) title: String,
    pub(crate) at: u64,
    /// The address the same page had before, whose visit this one takes over.
    pub(crate) replaces: Option<String>,
}

impl KeptHistory {
    pub(crate) fn new(folder: Option<PathBuf>) -> Self {
        Self {
            folder,
            ..Self::default()
        }
    }

    /// Read from disk each time: another Zode may have added to it or cleared
    /// it.
    pub(crate) fn read(&self, profile: &ProfileId, cx: &App) -> Task<History> {
        let Some(folder) = &self.folder else {
            return Task::ready(self.memory.get(profile).cloned().unwrap_or_default());
        };
        let file = history_file(folder, profile);
        let (profile, turn, waiting) = (profile.clone(), self.turn.clone(), self.waiting.clone());
        cx.background_spawn(async move {
            let _turn = turn.lock().await;
            let mut history = load(&file)
                .context("reading the browser's history")
                .log_err()
                .unwrap_or_default();
            for visit in lock(&waiting).get(&profile).into_iter().flatten() {
                history.record(visit);
            }
            history
        })
    }

    /// Counts a visit, to be written with whatever else comes soon after.
    pub(crate) fn record(&mut self, profile: &ProfileId, visit: NewVisit, cx: &App) {
        if self.folder.is_none() {
            let history = self.memory.entry(profile.clone()).or_default();
            history.record(&visit);
            return;
        }
        let is_first = {
            let mut waiting = lock(&self.waiting);
            let is_first = waiting.is_empty();
            waiting.entry(profile.clone()).or_default().push(visit);
            is_first
        };
        if is_first {
            let wait = cx.background_executor().timer(WRITE_AFTER);
            let write = self.write_waiting(cx);
            cx.background_spawn(async move {
                wait.await;
                write.await;
            })
            .detach();
        }
    }

    /// Writes the visits that wait. Nothing is done until it is awaited.
    pub(crate) fn write_waiting(
        &self,
        cx: &App,
    ) -> impl Future<Output = ()> + Send + 'static + use<> {
        let (folder, turn, waiting) =
            (self.folder.clone(), self.turn.clone(), self.waiting.clone());
        let executor = cx.background_executor().clone();
        async move {
            let Some(folder) = folder else {
                return;
            };
            executor
                .spawn(async move {
                    let _turn = turn.lock().await;
                    let due = std::mem::take(&mut *lock(&waiting));
                    for (profile, visits) in due {
                        change_file(&history_file(&folder, &profile), |history| {
                            visits.iter().for_each(|visit| history.record(visit));
                        })
                        .context("keeping the browser's history")
                        .log_err();
                    }
                })
                .await
        }
    }

    pub(crate) fn clear(&mut self, profile: &ProfileId, cx: &App) -> Task<Result<()>> {
        self.forget(profile);
        let Some(folder) = &self.folder else {
            self.memory.remove(profile);
            return Task::ready(Ok(()));
        };
        let file = history_file(folder, profile);
        let turn = self.turn.clone();
        cx.background_spawn(async move {
            let _turn = turn.lock().await;
            change_file(&file, |history| *history = History::default())
                .context("clearing the browser's history")
        })
    }

    /// Drops the visits still to be written.
    pub(crate) fn forget(&self, profile: &ProfileId) {
        lock(&self.waiting).remove(profile);
    }
}

pub(crate) fn history_file(folder: &Path, profile: &ProfileId) -> PathBuf {
    folder
        .join("browser-history")
        .join(format!("{profile}.json"))
}

/// A damaged file is started over; one that cannot be read is an error, so
/// that it is not written over.
fn load(file: &Path) -> Result<History> {
    let contents = match std::fs::read(file) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(History::default());
        }
        Err(error) => return Err(error.into()),
    };
    Ok(serde_json::from_slice::<History>(&contents)
        .context("the browser's history is damaged; starting it over")
        .log_err()
        .unwrap_or_default()
        .kept_as_now())
}

fn change_file(file: &Path, change: impl FnOnce(&mut History)) -> Result<()> {
    let _turn = browser_data::lock(file)?;
    let mut history = load(file)?;
    change(&mut history);
    let folder = file.parent().context("The history file has no folder")?;
    let mut written = tempfile::NamedTempFile::new_in(folder)?;
    written.write_all(&serde_json::to_vec(&history)?)?;
    written.persist(file)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn urls(found: Vec<Visit>) -> Vec<String> {
        found.into_iter().map(|visit| visit.url).collect()
    }

    #[test]
    fn typed_words_are_looked_for_in_the_title_and_the_address() {
        let mut history = History::default();
        history.visit("https://docs.test/guide", "Rust Guide", 10);
        history.visit("https://shop.test/", "Shoes", 10);

        assert_eq!(
            urls(history.suggest("GUIDE", 10)),
            ["https://docs.test/guide"]
        );
        assert_eq!(
            urls(history.suggest("docs rust", 10)),
            ["https://docs.test/guide"]
        );
        assert_eq!(urls(history.suggest("shoes", 10)), ["https://shop.test/"]);
        assert!(history.suggest("rust shoes", 10).is_empty());
        assert!(history.suggest("  ", 10).is_empty());
    }

    #[test]
    fn what_was_gone_to_often_and_lately_comes_first_and_eight_at_most() {
        let now = 200 * DAY;
        let mut history = History::default();
        for _ in 0..3 {
            history.visit("https://often.test/", "", now - 100 * DAY);
        }
        history.visit("https://lately.test/", "", now - DAY);
        for _ in 0..4 {
            history.visit("https://both.test/", "", now - DAY);
        }
        assert_eq!(
            urls(history.suggest("test", now)),
            [
                "https://both.test/",
                "https://lately.test/",
                "https://often.test/"
            ]
        );
        for number in 0..20 {
            history.visit(&format!("https://page{number}.test/"), "", now);
        }
        assert_eq!(history.suggest("test", now).len(), MAX_SUGGESTIONS);
    }

    #[test]
    fn a_page_is_counted_once_however_often_and_no_password_is_kept() {
        let mut history = History::default();
        history.visit("https://me:hunter2@site.test/a", "First", 10);
        history.visit("https://site.test/a", "", 20);
        history.visit("about:blank", "Blank", 20);
        history.visit("file:///etc/passwd", "File", 20);
        history.visit(&format!("https://long.test/{}", "x".repeat(3000)), "", 20);

        assert_eq!(
            history.visited,
            [Visit {
                url: "https://site.test/a".into(),
                title: "First".into(),
                visits: 2,
                last_visit: 20,
            }],
            "a visit without a title keeps the one the page had"
        );
    }

    #[test]
    fn no_secret_of_an_address_is_written_down_or_suggested() {
        let folder = tempfile::tempdir().unwrap();
        let file = history_file(folder.path(), &ProfileId::default());
        for (code, token, at) in [
            ("first-code-0123456789", "first-token", 10),
            ("next-code-01234567890", "next-token", 20),
        ] {
            change_file(&file, |history| {
                let url = format!("https://a.test/cb?code={code}&q=rust#access_token={token}");
                history.visit(&url, "Callback", at)
            })
            .unwrap();
        }

        let written = std::fs::read_to_string(&file).unwrap();
        for secret in [
            "first-code-0123456789",
            "first-token",
            "next-code-01234567890",
            "next-token",
        ] {
            assert!(!written.contains(secret), "{written}");
        }
        let history = load(&file).unwrap();
        assert_eq!(
            history.visited,
            [Visit {
                url: "https://a.test/cb?code=***&q=rust#access_token=***".into(),
                title: "Callback".into(),
                visits: 2,
                last_visit: 20,
            }]
        );
        assert_eq!(history.suggest("rust", 20).len(), 1);
        assert!(history.suggest("next-code-01234567890", 20).is_empty());
    }

    #[test]
    fn what_an_older_zode_wrote_down_is_masked_when_it_is_read() {
        let folder = tempfile::tempdir().unwrap();
        let file = history_file(folder.path(), &ProfileId::default());
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let visit = |url: &str, title: &str, visits: u32, last_visit: u64| Visit {
            url: url.into(),
            title: title.into(),
            visits,
            last_visit,
        };
        let too_long = format!("https://long.test/{}", "x".repeat(MAX_ADDRESS_BYTES));
        let old = History {
            visited: vec![
                visit(
                    "https://a.test/#access_token=abcdef0123456789",
                    "Old",
                    2,
                    10,
                ),
                visit("https://me:hunter2@b.test/", "B", 1, 5),
                visit(
                    "https://a.test/#access_token=fedcba9876543210",
                    "New",
                    3,
                    20,
                ),
                visit("file:///home/me/notes", "Notes", 1, 5),
                // Gone to since, so already masked, by a page without a title.
                visit("https://a.test/#access_token=***", "", 1, 30),
                visit(&too_long, "Long", 1, 5),
            ],
        };
        std::fs::write(&file, serde_json::to_vec(&old).unwrap()).unwrap();

        let history = load(&file).unwrap();

        assert_eq!(
            history.visited,
            [
                visit("https://a.test/#access_token=***", "New", 6, 30),
                visit("https://b.test/", "B", 1, 5),
            ]
        );
        assert_eq!(
            urls(history.suggest("a.test", 30)),
            ["https://a.test/#access_token=***"]
        );
        for secret in ["abcdef0123456789", "fedcba9876543210", "hunter2"] {
            assert!(history.suggest(secret, 30).is_empty(), "{secret}");
        }

        change_file(&file, |history| history.visit("https://c.test/", "C", 40)).unwrap();
        let written = std::fs::read_to_string(&file).unwrap();
        for gone in ["abcdef0123456789", "fedcba9876543210", "hunter2", "notes"] {
            assert!(!written.contains(gone), "{gone} in {written}");
        }
        assert!(written.contains("https://c.test/"), "{written}");
    }

    #[test]
    fn entries_that_become_one_keep_the_newest_title_in_whatever_order_they_are() {
        let entry = |token: u32, title: &str, last_visit: u64| Visit {
            url: format!("https://a.test/#token={token}"),
            title: title.into(),
            visits: 1,
            last_visit,
        };
        let entries = [entry(1, "Old", 10), entry(2, "", 30), entry(3, "New", 20)];
        for order in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            let visited = order.map(|place: usize| entries[place].clone()).to_vec();
            assert_eq!(
                History { visited }.kept_as_now().visited,
                [Visit {
                    url: "https://a.test/#token=***".into(),
                    title: "New".into(),
                    visits: 3,
                    last_visit: 30,
                }],
                "{order:?}"
            );
        }
    }

    #[test]
    fn an_address_given_for_a_title_is_masked_as_the_address_is() {
        let url = "https://a.test/cb?code=0123456789abcdef&q=1#access_token=abc";
        let masked = "https://a.test/cb?code=***&q=1#access_token=***";
        let without_scheme = |url: &'static str| &url["https://".len()..];
        for (url, title, kept) in [
            (url, url, masked),
            (url, without_scheme(url), without_scheme(masked)),
            (
                url,
                "https://b.test/a b?token=abc",
                "https://b.test/a b?token=***",
            ),
            // Another address than the page's own.
            (
                url,
                "https://me:hunter2@b.test/?token=abc",
                "https://b.test/?token=***",
            ),
            // As a browser shows it, with what was percent-encoded read.
            (
                "https://a.test/caf%C3%A9?token=abc",
                "a.test/caf\u{e9}?token=abc",
                "a.test/caf\u{e9}?token=***",
            ),
            // Without its scheme, with another address as a parameter's value.
            (
                "https://a.test/cb?next=https://b.test/&token=abc123",
                "a.test/cb?next=https://b.test/&token=abc123",
                "a.test/cb?next=https://b.test/&token=***",
            ),
            (url, "Sign in - Example", "Sign in - Example"),
            (url, "Error: no #token=abc", "Error: no #token=abc"),
            (url, "Why ?token=abc", "Why ?token=abc"),
            (url, "a.test", "a.test"),
            ("https://home/", "Home", "Home"),
        ] {
            let mut history = History::default();
            history.visit(url, title, 10);
            let titles: Vec<&str> = history
                .visited
                .iter()
                .map(|visit| visit.title.as_str())
                .collect();
            assert_eq!(titles, [kept], "{title}");
        }
    }

    #[test]
    fn a_title_an_older_zode_took_from_the_address_is_masked_when_it_is_read() {
        let folder = tempfile::tempdir().unwrap();
        let file = history_file(folder.path(), &ProfileId::default());
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let visit = |url: &str, title: &str| Visit {
            url: url.into(),
            title: title.into(),
            visits: 1,
            last_visit: 10,
        };
        let filling = "x".repeat(180);
        let long = format!("https://long.test/{filling}?code={}", "c".repeat(60));
        // Titles were cut, here inside the value, which leaves too little of
        // it to be told for a secret.
        let cut: String = long["https://".len()..]
            .chars()
            .take(MAX_TITLE_CHARACTERS)
            .collect();
        let old = History {
            visited: vec![
                visit(
                    "https://a.test/data?token=abc123",
                    "a.test/data?token=abc123",
                ),
                visit(&long, &cut),
                // Its address masked already, by a build that left the title.
                visit("https://b.test/?sig=***", "b.test/?sig=plain-signature"),
            ],
        };
        std::fs::write(&file, serde_json::to_vec(&old).unwrap()).unwrap();

        let history = load(&file).unwrap();

        let titles: Vec<&str> = history
            .visited
            .iter()
            .map(|visit| visit.title.as_str())
            .collect();
        assert_eq!(
            titles,
            [
                "a.test/data?token=***",
                &format!("long.test/{filling}?code=***"),
                "b.test/?sig=***",
            ]
        );
        for secret in ["abc123", "ccccc", "plain-signature"] {
            assert!(history.suggest(secret, 10).is_empty(), "{secret}");
        }
        change_file(&file, |_| {}).unwrap();
        assert_eq!(load(&file).unwrap(), history);
    }

    #[test]
    fn an_address_that_masking_makes_too_long_is_not_kept() {
        let longest = |parameter: &str| {
            let start = "https://a.test/";
            let filled = MAX_ADDRESS_BYTES - start.len() - parameter.len();
            format!("{start}{}{parameter}", "x".repeat(filled))
        };
        let mut history = History::default();
        // Masked, it is two bytes longer, and could not be read back.
        history.visit(&longest("?pwd=1"), "", 10);
        assert_eq!(history.visited, []);

        history.visit(&longest("?pwd=123"), "", 10);
        assert_eq!(history.visited.len(), 1);
    }

    #[test]
    fn a_visit_to_an_address_with_a_secret_is_taken_back_too() {
        let mut history = History::default();
        history.visit("https://a.test/cb?token=abc", "", 10);
        history.record(&NewVisit {
            url: "https://a.test/done".into(),
            title: String::new(),
            at: 11,
            replaces: Some("https://a.test/cb?token=abc".into()),
        });
        assert_eq!(urls(history.suggest("test", 11)), ["https://a.test/done"]);
    }

    #[test]
    fn the_pages_gone_to_longest_ago_make_room() {
        let mut history = History::default();
        for number in 0..MAX_VISITED as u64 + 5 {
            // Of as many sites as it takes for none to have more than its share.
            history.visit(
                &format!("https://a{}.test/{number}", number % 20),
                "",
                number,
            );
        }
        assert_eq!(history.visited.len(), MAX_VISITED);
        assert!(history.visited.iter().all(|visit| visit.last_visit >= 5));
    }

    #[test]
    fn one_site_cannot_push_the_others_out() {
        let mut history = History::default();
        history.visit("https://mine.test/", "", 1);
        for number in 0..MAX_VISITED as u64 {
            history.visit(&format!("https://flood.test/{number}"), "", 10 + number);
        }
        // Its own name and password in the address make it no other site.
        history.visit("https://me@flood.test/again", "", 100_000);

        assert_eq!(history.visited.len(), 1 + 200);
        assert_eq!(history.suggest("mine", 100_000).len(), 1);
        assert!(
            history
                .visited
                .iter()
                .any(|visit| visit.url == "https://flood.test/again"),
            "its newest is kept"
        );
    }

    #[gpui::test]
    async fn visits_are_written_together_and_read_back_before_that(cx: &mut gpui::TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let profile = ProfileId::default();
        let file = history_file(folder.path(), &profile);
        let mut kept = KeptHistory::new(Some(folder.path().to_path_buf()));
        let visit = |url: &str| NewVisit {
            url: url.to_string(),
            title: String::new(),
            at: 5,
            replaces: None,
        };

        cx.update(|cx| kept.record(&profile, visit("https://a.test/"), cx));
        cx.update(|cx| kept.record(&profile, visit("https://b.test/"), cx));
        cx.run_until_parked();
        assert!(!file.exists(), "one write a visit");
        let read = cx.update(|cx| kept.read(&profile, cx)).await;
        assert_eq!(read.suggest("test", 5).len(), 2);

        cx.executor().advance_clock(WRITE_AFTER);
        cx.run_until_parked();
        assert_eq!(load(&file).unwrap().visited.len(), 2);

        // Clearing takes what still waits with it.
        cx.update(|cx| kept.record(&profile, visit("https://c.test/"), cx));
        cx.update(|cx| kept.clear(&profile, cx)).await.unwrap();
        cx.executor().advance_clock(WRITE_AFTER);
        cx.run_until_parked();
        assert_eq!(load(&file).unwrap(), History::default());
    }

    #[test]
    fn what_is_kept_on_disk_is_read_back_and_a_damaged_file_is_started_over() {
        let folder = tempfile::tempdir().unwrap();
        let file = history_file(folder.path(), &ProfileId::default());
        change_file(&file, |history| history.visit("https://a.test/", "A", 5)).unwrap();
        change_file(&file, |history| history.visit("https://b.test/", "B", 6)).unwrap();
        assert_eq!(load(&file).unwrap().visited.len(), 2);

        std::fs::write(&file, "{").unwrap();
        assert_eq!(load(&file).unwrap(), History::default());
        change_file(&file, |history| history.visit("https://c.test/", "C", 7)).unwrap();
        assert_eq!(load(&file).unwrap().visited.len(), 1);
    }
}
