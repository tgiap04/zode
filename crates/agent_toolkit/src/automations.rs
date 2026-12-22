//! Prompts an agent is given on a schedule, or when something new appears on
//! GitHub.

use std::{
    collections::{BTreeSet, VecDeque},
    fs::File,
    path::{Path, PathBuf},
    str::FromStr,
};

use anyhow::{Context as _, Result, bail, ensure};
use chrono::{DateTime, Datelike as _, Duration, NaiveDate, NaiveDateTime, Timelike as _, Utc};
use serde::{Deserialize, Serialize};

/// Runs kept in the history, over every automation.
const MAX_RUNS: usize = 200;
pub const DEFAULT_GRACE_MINUTES: u32 = 60;
pub const MAX_GRACE_MINUTES: u32 = 24 * 60;
/// New issues or pull requests one check starts agents for. A repository
/// import can bring hundreds.
pub const MAX_STARTS_PER_CHECK: usize = 3;

/// Five cron fields: minute, hour, day of month, month, day of week.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Cron {
    source: String,
    minutes: BTreeSet<u32>,
    hours: BTreeSet<u32>,
    days: BTreeSet<u32>,
    months: BTreeSet<u32>,
    /// Sunday is 0.
    weekdays: BTreeSet<u32>,
    any_day: bool,
    any_weekday: bool,
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const WEEKDAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

impl FromStr for Cron {
    type Err = anyhow::Error;

    fn from_str(source: &str) -> Result<Self> {
        let source = source.trim();
        let expanded = match source.to_ascii_lowercase().as_str() {
            "hourly" | "@hourly" => "0 * * * *",
            "daily" | "@daily" => "0 9 * * *",
            "weekdays" => "0 9 * * 1-5",
            "weekly" | "@weekly" => "0 9 * * 1",
            _ => source,
        };
        let fields: Vec<&str> = expanded.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = fields[..] else {
            bail!(
                "A schedule has five parts, such as \"0 9 * * 1-5\", or is hourly, daily, \
                 weekdays or weekly"
            );
        };
        let mut weekdays = field(weekday, 0, 7, &WEEKDAYS, 0).context("day of week")?;
        if weekdays.remove(&7) {
            weekdays.insert(0);
        }
        let cron = Self {
            source: expanded.to_string(),
            minutes: field(minute, 0, 59, &[], 0).context("minute")?,
            hours: field(hour, 0, 23, &[], 0).context("hour")?,
            days: field(day, 1, 31, &[], 0).context("day of month")?,
            months: field(month, 1, 12, &MONTHS, 1).context("month")?,
            weekdays,
            any_day: day.starts_with('*'),
            any_weekday: weekday.starts_with('*'),
        };
        // "0 0 31 2 *" reads well and never comes.
        ensure!(
            cron.next_after(
                NaiveDate::from_ymd_opt(2024, 1, 1)
                    .unwrap_or_default()
                    .into()
            )
            .is_some(),
            "No day matches that schedule"
        );
        Ok(cron)
    }
}

impl TryFrom<String> for Cron {
    type Error = anyhow::Error;

    fn try_from(source: String) -> Result<Self> {
        source.parse()
    }
}

impl From<Cron> for String {
    fn from(cron: Cron) -> Self {
        cron.source
    }
}

impl std::fmt::Display for Cron {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.source)
    }
}

fn field(text: &str, low: u32, high: u32, names: &[&str], first: u32) -> Result<BTreeSet<u32>> {
    let number = |text: &str| -> Result<u32> {
        let named = names
            .iter()
            .position(|name| text.eq_ignore_ascii_case(name))
            .map(|index| index as u32 + first);
        let number = match named {
            Some(number) => number,
            None => text
                .parse()
                .map_err(|_| anyhow::anyhow!("{text:?} is not a number"))?,
        };
        ensure!(
            (low..=high).contains(&number),
            "{number} is not between {low} and {high}"
        );
        Ok(number)
    };
    let mut values = BTreeSet::new();
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (
                range,
                step.parse::<u32>()
                    .ok()
                    .filter(|step| *step > 0)
                    .with_context(|| format!("{step:?} is not a step"))?,
            ),
            None => (part, 1),
        };
        let (from, to) = match range.split_once('-') {
            _ if range == "*" => (low, high),
            Some((from, to)) => (number(from)?, number(to)?),
            // `5/10` runs on from 5; a bare `5` is itself.
            None if part.contains('/') => (number(range)?, high),
            None => (number(range)?, number(range)?),
        };
        ensure!(from <= to, "{range:?} runs backwards");
        values.extend((from..=to).step_by(step as usize));
    }
    Ok(values)
}

impl Cron {
    fn matches_day(&self, date: NaiveDate) -> bool {
        if !self.months.contains(&date.month()) {
            return false;
        }
        let day = self.days.contains(&date.day());
        let weekday = self
            .weekdays
            .contains(&date.weekday().num_days_from_sunday());
        // Cron's own rule: with both given, either will do.
        match (self.any_day, self.any_weekday) {
            (false, false) => day || weekday,
            _ => day && weekday,
        }
    }

    /// The first moment after `after`, on the user's clock.
    pub fn next_after(&self, after: NaiveDateTime) -> Option<NaiveDateTime> {
        let start = (after + Duration::minutes(1))
            .with_second(0)?
            .with_nanosecond(0)?;
        // A leap day is at most eight years away.
        for offset in 0..366 * 8 + 1 {
            let date = start.date().checked_add_signed(Duration::days(offset))?;
            if !self.matches_day(date) {
                continue;
            }
            for hour in &self.hours {
                for minute in &self.minutes {
                    let at = date.and_hms_opt(*hour, *minute, 0)?;
                    if at >= start {
                        return Some(at);
                    }
                }
            }
        }
        None
    }

    /// The last moment after `after` and up to `until`.
    fn last_between(&self, after: NaiveDateTime, until: NaiveDateTime) -> Option<NaiveDateTime> {
        let mut date = until.date();
        while date >= after.date() {
            if self.matches_day(date) {
                for hour in self.hours.iter().rev() {
                    for minute in self.minutes.iter().rev() {
                        let at = date.and_hms_opt(*hour, *minute, 0)?;
                        if at <= until {
                            return (at > after).then_some(at);
                        }
                    }
                }
            }
            date = date.pred_opt()?;
        }
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "on", rename_all = "snake_case")]
pub enum Trigger {
    Schedule {
        cron: Cron,
    },
    /// Every issue opened in `repo` (`owner/name`) from now on.
    NewIssue {
        repo: String,
    },
    NewPullRequest {
        repo: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Automation {
    pub id: String,
    pub name: String,
    pub agent: String,
    pub project: PathBuf,
    pub prompt: String,
    pub trigger: Trigger,
    /// A shell command run in the project first. Anything but success skips
    /// the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precheck: Option<String>,
    pub enabled: bool,
    /// How late a run missed while Zode was closed may still start.
    #[serde(default = "default_grace")]
    pub grace_minutes: u32,
    pub created_at: DateTime<Utc>,
    /// The scheduled moment last dealt with, run or not.
    #[serde(default)]
    pub last_slot: Option<DateTime<Utc>>,
    /// The newest issue or pull request last seen.
    #[serde(default)]
    pub last_number: Option<u64>,
}

fn default_grace() -> u32 {
    DEFAULT_GRACE_MINUTES
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RunStatus {
    Started,
    /// Zode was not running at the time, and it is too late now.
    Missed,
    SkippedByPrecheck,
    Failed {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub automation: String,
    pub at: DateTime<Utc>,
    #[serde(flatten)]
    pub status: RunStatus,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Automations {
    pub automations: Vec<Automation>,
    /// Newest last.
    pub runs: VecDeque<Run>,
}

pub fn file() -> PathBuf {
    paths::data_dir().join("agent_automations.json")
}

/// The list as it is on disk. Blocking, like the two below.
pub fn read(file: &Path) -> Result<Automations> {
    let _changing = crate::store::lock(&file.with_extension("lock"))?;
    crate::store::load(file)
}

/// Changes the list as it is on disk, where another Zode may have changed it
/// since this one read it, and gives what it is now.
pub fn change(file: &Path, change: impl FnOnce(&mut Automations)) -> Result<Automations> {
    let _changing = crate::store::lock(&file.with_extension("lock"))?;
    crate::store::update(file, |automations| {
        change(automations);
        Ok(())
    })
}

/// The right to run what is in the list, for as long as what this gives is
/// kept. `None` while another Zode has it: two would run everything twice.
pub fn claim(file: &Path) -> Result<Option<File>> {
    crate::store::try_lock(&file.with_extension("running"))
}

/// What a schedule calls for right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Due {
    No,
    Run(DateTime<Utc>),
    Missed(DateTime<Utc>),
}

/// The user's clock: a moment on it, and the moment a time on it stands for,
/// which the hour skipped in spring has none of.
pub trait Clock {
    fn local(&self, at: DateTime<Utc>) -> NaiveDateTime;
    fn utc(&self, local: NaiveDateTime) -> Option<DateTime<Utc>>;
}

impl<Z: chrono::TimeZone> Clock for Z {
    fn local(&self, at: DateTime<Utc>) -> NaiveDateTime {
        at.with_timezone(self).naive_local()
    }

    fn utc(&self, local: NaiveDateTime) -> Option<DateTime<Utc>> {
        // The hour lived twice in autumn counts the first time.
        self.from_local_datetime(&local)
            .earliest()
            .map(|at| at.with_timezone(&Utc))
    }
}

impl Automation {
    /// Whether the schedule has come round. Several moments passed while Zode
    /// was closed count as one: the latest.
    pub fn due(&self, now: DateTime<Utc>, clock: &impl Clock) -> Due {
        let Trigger::Schedule { cron } = &self.trigger else {
            return Due::No;
        };
        if !self.enabled {
            return Due::No;
        }
        let handled = self.last_slot.unwrap_or(self.created_at);
        // Anything older than this is missed whatever the grace, and an
        // every-minute schedule left for months is not worth counting through.
        let from = handled.max(now - Duration::minutes(i64::from(MAX_GRACE_MINUTES) + 60));
        let mut latest = None;
        let mut local = clock.local(from);
        while let Some(next) = cron.next_after(local) {
            local = next;
            let Some(at) = clock.utc(next) else { continue };
            if at > now {
                break;
            }
            // The clock went back over it: already dealt with.
            if at > handled {
                latest = Some(at);
            }
        }
        if latest.is_none() {
            // A weekly run can lie days before the time looked through.
            let after = clock.local(handled);
            let mut until = clock.local(from);
            while let Some(last) = cron.last_between(after, until) {
                latest = clock.utc(last).filter(|at| *at > handled);
                if latest.is_some() {
                    break;
                }
                until = last - Duration::minutes(1);
            }
        }
        match latest {
            None => Due::No,
            Some(at)
                if now - at
                    <= Duration::minutes(i64::from(self.grace_minutes.min(MAX_GRACE_MINUTES))) =>
            {
                Due::Run(at)
            }
            Some(at) => Due::Missed(at),
        }
    }

    pub fn next_run(&self, now: DateTime<Utc>, clock: &impl Clock) -> Option<DateTime<Utc>> {
        let Trigger::Schedule { cron } = &self.trigger else {
            return None;
        };
        let mut local = clock.local(now);
        for _ in 0..200 {
            local = cron.next_after(local)?;
            if let Some(at) = clock.utc(local) {
                return Some(at);
            }
        }
        None
    }

    /// The numbers to start agents for, given the open ones GitHub listed. The
    /// first look only remembers where things stand. One counts as dealt with
    /// once [`Self::saw`] is told, so that one that could not be started is
    /// there at the next look.
    pub fn new_numbers(&mut self, listed: &[u64]) -> Vec<u64> {
        let newest = listed.iter().copied().max().unwrap_or(0);
        let Some(seen) = self.last_number else {
            self.last_number = Some(newest);
            return Vec::new();
        };
        let mut new: Vec<u64> = listed
            .iter()
            .copied()
            .filter(|number| *number > seen)
            .collect();
        new.sort_unstable();
        new.dedup();
        // The rest are taken at the next check rather than dropped.
        new.truncate(MAX_STARTS_PER_CHECK);
        new
    }

    pub fn saw(&mut self, number: u64) {
        self.last_number = self.last_number.max(Some(number));
    }

    /// The prompt for issue or pull request `number`, which is at `url`.
    ///
    /// Only the number and the address go in. What the issue says was written
    /// by a stranger; an agent that reads it does so with its own prompts and
    /// permissions, rather than being handed it as the user's words.
    pub fn prompt_for(&self, number: u64, url: &str) -> String {
        if matches!(self.trigger, Trigger::Schedule { .. }) {
            return self.prompt.clone();
        }
        if self.prompt.contains("{{number}}") || self.prompt.contains("{{url}}") {
            self.prompt
                .replace("{{number}}", &number.to_string())
                .replace("{{url}}", url)
        } else {
            format!("{}\n\n{url}", self.prompt)
        }
    }
}

pub fn check_repo(repo: &str) -> Result<()> {
    let valid = |part: &str| {
        !part.is_empty()
            && !part.starts_with(['-', '.'])
            && part
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    };
    ensure!(
        repo.split_once('/')
            .is_some_and(|(owner, name)| valid(owner) && valid(name)),
        "{repo:?} is not a repository: give owner/name"
    );
    Ok(())
}

impl Automations {
    pub fn record(&mut self, automation: &str, at: DateTime<Utc>, status: RunStatus) {
        self.runs.push_back(Run {
            automation: automation.to_string(),
            at,
            status,
        });
        while self.runs.len() > MAX_RUNS {
            self.runs.pop_front();
        }
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Automation> {
        self.automations
            .iter_mut()
            .find(|automation| automation.id == id)
    }

    pub fn remove(&mut self, id: &str) {
        self.automations.retain(|automation| automation.id != id);
        self.runs.retain(|run| run.automation != id);
    }

    pub fn last_run(&self, id: &str) -> Option<&Run> {
        self.runs.iter().rfind(|run| run.automation == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{FixedOffset, TimeZone as _};

    fn cron(source: &str) -> Cron {
        source.parse().unwrap()
    }

    fn local(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap()
    }

    fn next(source: &str, after: &str) -> String {
        cron(source)
            .next_after(local(after))
            .unwrap()
            .format("%Y-%m-%d %H:%M")
            .to_string()
    }

    #[test]
    fn schedules_come_round_when_they_say() {
        // 22 December 2026 is a Tuesday.
        for (source, after, expected) in [
            ("hourly", "2026-12-22 10:00", "2026-12-22 11:00"),
            ("0 9 * * *", "2026-12-22 08:59", "2026-12-22 09:00"),
            ("0 9 * * *", "2026-12-22 09:00", "2026-12-23 09:00"),
            ("weekdays", "2026-12-25 09:00", "2026-12-28 09:00"),
            ("*/15 * * * *", "2026-12-31 23:50", "2027-01-01 00:00"),
            ("5/20 8 * * *", "2026-12-22 08:06", "2026-12-22 08:25"),
            ("0 0 29 2 *", "2026-12-22 00:00", "2028-02-29 00:00"),
            ("0 0 1 jan mon", "2026-12-22 00:00", "2027-01-01 00:00"),
            ("0 0 1 jan mon", "2027-01-01 00:00", "2027-01-04 00:00"),
            ("0 12 * * 7", "2026-12-22 00:00", "2026-12-27 12:00"),
            ("30 6 1,15 * *", "2026-12-02 00:00", "2026-12-15 06:30"),
        ] {
            assert_eq!(next(source, after), expected, "{source} after {after}");
        }
    }

    #[test]
    fn a_schedule_that_cannot_be_is_refused() {
        for source in [
            "",
            "0 9 * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "5-1 * * * *",
            "*/0 * * * *",
            "x * * * *",
            "0 0 31 2 *",
            "0 0 * 13 *",
            "0 0 * * 8",
            "-1 * * * *",
        ] {
            assert!(source.parse::<Cron>().is_err(), "{source}");
        }
        let stored = serde_json::to_string(&cron("weekdays")).unwrap();
        assert_eq!(stored, "\"0 9 * * 1-5\"");
        assert_eq!(
            serde_json::from_str::<Cron>(&stored).unwrap(),
            cron("weekdays")
        );
        assert!(serde_json::from_str::<Cron>("\"nope\"").is_err());
    }

    fn at(text: &str) -> DateTime<Utc> {
        local(text).and_utc()
    }

    fn automation(trigger: Trigger) -> Automation {
        Automation {
            id: "a".into(),
            name: "n".into(),
            agent: "claude-acp".into(),
            project: "/p".into(),
            prompt: "Do it".into(),
            trigger,
            precheck: None,
            enabled: true,
            grace_minutes: 30,
            created_at: at("2026-12-20 00:00"),
            last_slot: None,
            last_number: None,
        }
    }

    fn daily() -> Automation {
        automation(Trigger::Schedule {
            cron: cron("0 9 * * *"),
        })
    }

    #[test]
    fn each_moment_runs_once_and_a_late_one_within_its_grace() {
        let mut daily = daily();
        daily.last_slot = Some(at("2026-12-21 09:00"));
        assert_eq!(daily.due(at("2026-12-22 08:59"), &Utc), Due::No);
        let slot = at("2026-12-22 09:00");
        assert_eq!(daily.due(slot, &Utc), Due::Run(slot));
        assert_eq!(daily.due(at("2026-12-22 09:30"), &Utc), Due::Run(slot));
        assert_eq!(daily.due(at("2026-12-22 09:31"), &Utc), Due::Missed(slot));
        daily.last_slot = Some(slot);
        assert_eq!(daily.due(at("2026-12-22 09:10"), &Utc), Due::No);
        daily.last_slot = None;
        daily.enabled = false;
        assert_eq!(daily.due(slot, &Utc), Due::No);
    }

    #[test]
    fn a_new_automation_does_not_run_for_a_time_before_it() {
        let mut daily = daily();
        daily.created_at = at("2026-12-22 09:05");
        assert_eq!(daily.due(at("2026-12-22 09:06"), &Utc), Due::No);
    }

    #[test]
    fn months_away_come_back_as_one_run() {
        let mut every_minute = automation(Trigger::Schedule {
            cron: cron("* * * * *"),
        });
        every_minute.last_slot = Some(at("2026-01-01 00:00"));
        let now = at("2026-12-22 12:00");
        assert_eq!(every_minute.due(now, &Utc), Due::Run(now));
    }

    #[test]
    fn the_schedule_follows_the_users_clock() {
        let hanoi = FixedOffset::east_opt(7 * 3600).unwrap();
        let daily = daily();
        assert_eq!(
            daily.next_run(at("2026-12-22 00:00"), &hanoi),
            Some(at("2026-12-22 02:00"))
        );
        assert_eq!(
            daily.due(at("2026-12-22 02:00"), &hanoi),
            Due::Run(
                hanoi
                    .with_ymd_and_hms(2026, 12, 22, 9, 0, 0)
                    .unwrap()
                    .to_utc()
            )
        );
    }

    /// New York in 2026, by hand: forward on 8 March, back on 1 November.
    struct NewYork;

    impl Clock for NewYork {
        fn local(&self, moment: DateTime<Utc>) -> NaiveDateTime {
            let summer = moment >= at("2026-03-08 07:00") && moment < at("2026-11-01 06:00");
            moment.naive_utc() - Duration::hours(if summer { 4 } else { 5 })
        }

        fn utc(&self, moment: NaiveDateTime) -> Option<DateTime<Utc>> {
            [4, 5]
                .into_iter()
                .map(|hours| (moment + Duration::hours(hours)).and_utc())
                .find(|candidate| self.local(*candidate) == moment)
        }
    }

    #[test]
    fn a_skipped_hour_is_passed_over_and_a_repeated_one_runs_once() {
        let mut nightly = automation(Trigger::Schedule {
            cron: cron("30 2 * * *"),
        });
        // 02:30 does not exist on 8 March.
        nightly.last_slot = Some(at("2026-03-07 07:30"));
        assert_eq!(nightly.due(at("2026-03-08 12:00"), &NewYork), Due::No);
        assert_eq!(
            nightly.next_run(at("2026-03-08 00:00"), &NewYork),
            Some(at("2026-03-09 06:30"))
        );

        // 01:30 comes twice on 1 November.
        nightly.trigger = Trigger::Schedule {
            cron: cron("30 1 * * *"),
        };
        nightly.last_slot = Some(at("2026-10-31 05:30"));
        let first = at("2026-11-01 05:30");
        assert_eq!(nightly.due(first, &NewYork), Due::Run(first));
        nightly.last_slot = Some(first);
        assert_eq!(nightly.due(at("2026-11-01 06:31"), &NewYork), Due::No);
    }

    #[test]
    fn only_what_is_opened_after_the_first_look_starts_an_agent() {
        let mut issues = automation(Trigger::NewIssue {
            repo: "me/app".into(),
        });
        assert!(issues.new_numbers(&[3, 7, 5]).is_empty());
        assert!(issues.new_numbers(&[3, 7, 5]).is_empty());
        assert_eq!(issues.new_numbers(&[9, 8, 7]), [8, 9]);
        issues.saw(8);
        assert_eq!(
            issues.new_numbers(&[9, 8, 7]),
            [9],
            "one that failed is there again"
        );
        issues.saw(9);
        assert_eq!(issues.new_numbers(&[10, 11, 12, 13, 14]), [10, 11, 12]);
        issues.saw(12);
        assert_eq!(issues.new_numbers(&[10, 11, 12, 13, 14]), [13, 14]);
        issues.saw(14);
        issues.saw(3);
        // Everything closed, then a new one.
        assert!(issues.new_numbers(&[]).is_empty());
        assert_eq!(issues.new_numbers(&[15]), [15]);

        let mut empty = automation(Trigger::NewIssue {
            repo: "me/new".into(),
        });
        assert!(empty.new_numbers(&[]).is_empty());
        assert_eq!(empty.new_numbers(&[1]), [1]);
    }

    #[test]
    fn the_prompt_names_the_issue_and_quotes_none_of_it() {
        let mut pull = automation(Trigger::NewPullRequest {
            repo: "me/app".into(),
        });
        // Where `gh` found it, which is not always github.com.
        let url = "https://git.work.example/me/app/pull/4";
        assert_eq!(pull.prompt_for(4, url), format!("Do it\n\n{url}"));
        pull.prompt = "Review #{{number}} at {{url}}".into();
        assert_eq!(pull.prompt_for(4, url), format!("Review #4 at {url}"));
        assert_eq!(daily().prompt_for(4, url), "Do it");
        assert!(check_repo("me/app").is_ok());
        for repo in ["", "me", "me/", "-x/y", "a/b/c", "a/../b", "a b/c"] {
            assert!(check_repo(repo).is_err(), "{repo}");
        }
    }

    #[test]
    fn history_is_bounded_and_goes_with_its_automation() {
        let mut automations = Automations {
            automations: vec![daily()],
            ..Automations::default()
        };
        for minute in 0..MAX_RUNS as i64 + 5 {
            automations.record(
                "a",
                at("2026-12-22 00:00") + Duration::minutes(minute),
                RunStatus::Started,
            );
        }
        assert_eq!(automations.runs.len(), MAX_RUNS);
        automations.record(
            "a",
            at("2026-12-23 00:00"),
            RunStatus::Failed { reason: "x".into() },
        );
        let stored = serde_json::to_vec(&automations).unwrap();
        assert_eq!(
            serde_json::from_slice::<Automations>(&stored).unwrap(),
            automations
        );
        assert_eq!(
            automations.last_run("a").unwrap().at,
            at("2026-12-23 00:00")
        );
        automations.remove("a");
        assert_eq!(automations, Automations::default());
    }

    #[test]
    fn a_weekly_or_monthly_run_missed_days_ago_is_still_missed() {
        // 22 December 2026 is a Tuesday.
        let mut weekly = automation(Trigger::Schedule {
            cron: cron("0 9 * * 1"),
        });
        weekly.last_slot = Some(at("2026-12-07 09:00"));
        let monday = at("2026-12-21 09:00");
        let wednesday = at("2026-12-23 12:00");
        assert_eq!(
            weekly.due(wednesday, &Utc),
            Due::Missed(monday),
            "the latest of the two"
        );
        weekly.last_slot = Some(monday);
        assert_eq!(weekly.due(wednesday, &Utc), Due::No);

        let mut monthly = automation(Trigger::Schedule {
            cron: cron("0 9 1 * *"),
        });
        monthly.created_at = at("2026-11-15 00:00");
        assert_eq!(
            monthly.due(wednesday, &Utc),
            Due::Missed(at("2026-12-01 09:00"))
        );
        monthly.created_at = at("2026-12-02 00:00");
        assert_eq!(monthly.due(wednesday, &Utc), Due::No);
    }

    #[test]
    fn one_process_runs_the_list_and_every_one_may_change_it() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("automations.json");
        let held = claim(&file).unwrap().expect("nobody has it");
        assert!(claim(&file).unwrap().is_none());

        change(&file, |list| list.automations.push(daily())).unwrap();
        let mut another = daily();
        another.id = "b".into();
        let now = change(&file, |list| list.automations.push(another)).unwrap();
        assert_eq!(now.automations.len(), 2, "what the first added is kept");
        assert_eq!(read(&file).unwrap(), now);

        drop(held);
        assert!(claim(&file).unwrap().is_some());
    }
}
