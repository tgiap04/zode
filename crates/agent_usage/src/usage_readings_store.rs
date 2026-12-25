//! Where the series are kept between runs: one file beside the saved numbers,
//! written as they are, under a lock other processes of Zode take too. What has
//! been read since the last write waits in memory and is merged into the file,
//! so that no process writes over another's points.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::Duration,
};

use agent_toolkit::store;
use anyhow::{Context as _, Result};
use chrono::Utc;
use gpui::{App, AppContext as _, Context, Entity, Global, Subscription, Task};
use serde::{Deserialize, Serialize};
use util::ResultExt as _;

use crate::{
    usage_readings::{ReadingPoint, Series, age_out, limit, name_part, prune, thin},
    usage_sign_in,
};

const WRITE_EVERY: Duration = Duration::from_secs(5 * 60);
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const VERSION: u32 = 1;
const THIS_MACHINE: &str = "local";

/// Which series a reading belongs to, with its host as this run knows it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Place {
    /// A remote host's connection, `None` for this machine. Never written as is.
    pub(crate) connection: Option<String>,
    pub(crate) agent: String,
    /// Already a keyed hash, or `default`.
    pub(crate) account: String,
    pub(crate) window: String,
}

/// What has been read and not yet written.
#[derive(Clone, Default)]
pub(crate) struct Unwritten {
    points: BTreeMap<Place, Series>,
    /// The accounts removed in this run, which a read that was out when one
    /// went must not bring back.
    removed: BTreeSet<String>,
}

impl Unwritten {
    /// Takes up a reading, and says whether it is news.
    pub(crate) fn add(
        &mut self,
        place: Place,
        tag: &str,
        host: Option<&str>,
        point: ReadingPoint,
    ) -> bool {
        if self.removed.contains(&place.account) {
            return false;
        }
        let series = self.points.entry(place).or_default();
        series.tag = tag.to_string();
        series.host = host.map(str::to_string);
        series.add(point)
    }

    pub(crate) fn remove_account(&mut self, account: String) {
        self.points.retain(|place, _| place.account != account);
        self.removed.insert(account);
    }

    fn is_empty(&self) -> bool {
        self.points.is_empty() && self.removed.is_empty()
    }

    /// Drops what `written` has put in the file.
    fn forget(&mut self, written: &Self) {
        self.points.retain(|place, series| {
            if let Some(written) = written.points.get(place) {
                series
                    .points
                    .retain(|point| !written.points.contains(point));
            }
            !series.points.is_empty()
        });
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Contents {
    version: u32,
    /// By `host|agent|account|window`.
    series: BTreeMap<String, Series>,
}

impl Default for Contents {
    fn default() -> Self {
        Self {
            version: VERSION,
            series: BTreeMap::new(),
        }
    }
}

/// The part of a history every version of it has.
#[derive(Deserialize)]
struct Versioned {
    version: u32,
}

/// What a history that is not understood is renamed to end in.
const OTHER_VERSION: &str = "other-version.json";
const DAMAGED: &str = "damaged.json";

/// What is in the file.
enum Found {
    Series(Contents),
    /// Nothing this version understands, to be set aside under this ending.
    Unknown(&'static str),
}

#[derive(Clone)]
pub(crate) struct ReadingsFile {
    pub(crate) file: PathBuf,
    /// The saved numbers, whose key hashes a host's name too.
    numbers: PathBuf,
}

impl ReadingsFile {
    pub(crate) fn beside(numbers: &Path) -> Self {
        Self {
            file: numbers.with_file_name("agent_usage_readings.json"),
            numbers: numbers.to_path_buf(),
        }
    }

    /// Merges `unwritten` into the file, and says whether that changed it.
    /// Blocking.
    pub(crate) fn write(&self, unwritten: &Unwritten) -> Result<bool> {
        // Before the locks: making the key takes the saved numbers' own.
        let named = self.named(unwritten);
        let _locked = store::lock(&self.file.with_extension("lock"))?;
        self.write_locked(named, &unwritten.removed)
    }

    /// [`Self::write`] for a Zode that is closing, which waits for no other
    /// process: one that is stopped with the lock would keep this one open.
    fn write_if_free(&self, unwritten: &Unwritten) -> Result<bool> {
        let named = self.named(unwritten);
        let Some(_locked) = store::try_lock(&self.file.with_extension("lock"))? else {
            log::warn!("agent usage: the last readings are not written: the file is in use");
            return Ok(false);
        };
        self.write_locked(named, &unwritten.removed)
    }

    fn write_locked(
        &self,
        named: Vec<(String, &Series)>,
        removed: &BTreeSet<String>,
    ) -> Result<bool> {
        let _exclusive = store::exclusive();
        let before = match self.load()? {
            Found::Series(contents) => contents,
            Found::Unknown(suffix) => {
                self.set_aside(suffix)?;
                Contents::default()
            }
        };
        let mut after = before.clone();
        merge(&mut after.series, &named, removed);
        age_out(&mut after.series);
        if after == before {
            return Ok(false);
        }
        // Handed over already set out: with a line to each value, the most that
        // is kept would be too large to be read back.
        store::save(&self.file, &serde_json::value::to_raw_value(&after)?)?;
        Ok(true)
    }

    /// The series as they would be written, by `host|agent|account|window`.
    /// Blocking.
    pub(crate) fn read(&self, unwritten: &Unwritten, now: i64) -> BTreeMap<String, Series> {
        let named = self.named(unwritten);
        let mut contents = match self.load().log_err() {
            Some(Found::Series(contents)) => contents,
            Some(Found::Unknown(_)) | None => Contents::default(),
        };
        merge(&mut contents.series, &named, &unwritten.removed);
        prune(&mut contents.series, now);
        contents.series
    }

    /// What is waiting, under the names the file uses.
    fn named<'a>(&self, unwritten: &'a Unwritten) -> Vec<(String, &'a Series)> {
        unwritten
            .points
            .iter()
            .filter_map(|(place, series)| {
                let host = match &place.connection {
                    Some(connection) => usage_sign_in::hashed(connection, &self.numbers)?,
                    None => THIS_MACHINE.to_string(),
                };
                let name = [&host, &place.agent, &place.account, &place.window]
                    .map(|part| name_part(part))
                    .join("|");
                Some((name, series))
            })
            .collect()
    }

    /// Moves the file out of the way under a name of its own, in the place of
    /// one moved there before, so that a new history can begin.
    fn set_aside(&self, suffix: &str) -> Result<()> {
        let aside = self.file.with_extension(suffix);
        log::warn!(
            "agent usage: the history of readings is not understood and starts again; what was \
             there is kept as {}",
            aside.display()
        );
        std::fs::rename(&self.file, &aside)
            .with_context(|| format!("setting {} aside", self.file.display()))
    }

    /// A file too large or not understood is set aside at the next write; one
    /// that cannot be read is an error, so that it is left as it is.
    fn load(&self) -> Result<Found> {
        let reading = || format!("reading {}", self.file.display());
        match std::fs::metadata(&self.file) {
            Ok(found) if found.len() > MAX_FILE_BYTES => {
                return Ok(Found::Unknown(DAMAGED));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Found::Series(Contents::default()));
            }
            Err(error) => return Err(error).with_context(reading),
        }
        let bytes = std::fs::read(&self.file).with_context(reading)?;
        Ok(match serde_json::from_slice::<Contents>(&bytes) {
            Ok(contents) if contents.version == VERSION => Found::Series(contents),
            _ => match serde_json::from_slice::<Versioned>(&bytes) {
                Ok(other) if other.version != VERSION => Found::Unknown(OTHER_VERSION),
                _ => Found::Unknown(DAMAGED),
            },
        })
    }
}

fn merge(
    kept: &mut BTreeMap<String, Series>,
    named: &[(String, &Series)],
    removed: &BTreeSet<String>,
) {
    kept.retain(|name, _| {
        name.split('|')
            .nth(2)
            .is_none_or(|account| !removed.contains(account))
    });
    for (name, waiting) in named {
        let series = kept.entry(name.clone()).or_default();
        series.tag.clone_from(&waiting.tag);
        series.host.clone_from(&waiting.host);
        for point in &waiting.points {
            series.add_in_order(*point);
        }
    }
    for series in kept.values_mut() {
        thin(&mut series.points);
    }
    limit(kept);
}

struct GlobalReadingLog(Entity<ReadingLog>);

impl Global for GlobalReadingLog {}

/// The series of this run: what is waiting, and the timer that writes it, at
/// most every five minutes and as Zode quits.
pub(crate) struct ReadingLog {
    file: ReadingsFile,
    unwritten: Unwritten,
    timer: Option<Task<()>>,
    /// The writes under way, each waiting for the one before.
    writing: Option<Task<()>>,
    _quit: Subscription,
    #[cfg(test)]
    writes: usize,
}

impl ReadingLog {
    pub(crate) fn new(file: ReadingsFile, cx: &mut Context<Self>) -> Self {
        Self {
            file,
            unwritten: Unwritten::default(),
            timer: None,
            writing: None,
            // Written here and not in the future: quitting waits very briefly.
            _quit: cx.on_app_quit(|this, _| {
                this.write_now();
                std::future::ready(())
            }),
            #[cfg(test)]
            writes: 0,
        }
    }

    /// The one every store of this app adds to, over `file` when it is the first.
    pub(crate) fn of_the_app(file: ReadingsFile, cx: &mut App) -> Entity<Self> {
        if let Some(global) = cx.try_global::<GlobalReadingLog>() {
            return global.0.clone();
        }
        let log = cx.new(|cx| Self::new(file, cx));
        cx.set_global(GlobalReadingLog(log.clone()));
        log
    }

    pub(crate) fn add(
        &mut self,
        place: Place,
        tag: &str,
        host: Option<&str>,
        point: ReadingPoint,
        cx: &mut Context<Self>,
    ) {
        if self.unwritten.add(place, tag, host, point) {
            self.write_later(cx);
        }
    }

    /// Written at once: what was removed is not left for later.
    pub(crate) fn remove_account(&mut self, account: String, cx: &mut Context<Self>) {
        self.unwritten.remove_account(account);
        self.write(cx);
    }

    pub(crate) fn snapshot(&self, cx: &App) -> Task<BTreeMap<String, Series>> {
        let (file, unwritten) = (self.file.clone(), self.unwritten.clone());
        cx.background_spawn(async move { file.read(&unwritten, Utc::now().timestamp()) })
    }

    fn write_later(&mut self, cx: &mut Context<Self>) {
        if self.timer.is_some() {
            return;
        }
        self.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(WRITE_EVERY).await;
            this.update(cx, |this, cx| {
                this.timer = None;
                this.write(cx);
            })
            .ok();
        }));
    }

    fn write(&mut self, cx: &mut Context<Self>) {
        let file = self.file.clone();
        let batch = self.unwritten.clone();
        let previous = self.writing.take();
        self.writing = Some(cx.spawn(async move |this, cx| {
            if let Some(previous) = previous {
                previous.await;
            }
            let written = cx
                .background_spawn(async move { file.write(&batch).map(|changed| (changed, batch)) })
                .await;
            this.update(cx, |this, cx| match written {
                Ok((_changed, batch)) => {
                    this.unwritten.forget(&batch);
                    #[cfg(test)]
                    if _changed {
                        this.writes += 1;
                    }
                }
                // What is waiting stays, and goes with the next write, which a
                // number that stands still would not bring.
                Err(error) => {
                    log::warn!("agent usage: the readings are not written: {error:#}");
                    this.write_later(cx);
                }
            })
            .ok();
        }));
    }

    fn write_now(&mut self) {
        if !self.unwritten.is_empty() {
            self.file.write_if_free(&self.unwritten).log_err();
        }
    }

    #[cfg(test)]
    pub(crate) fn writes(&self) -> usize {
        self.writes
    }
}

#[cfg(test)]
#[path = "usage_readings_store_tests.rs"]
mod tests;
