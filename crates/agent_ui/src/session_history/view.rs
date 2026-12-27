//! What the history shows and how it is grouped: this project or every one,
//! the filters over it, and the heading each session is listed under.

use agent_sessions::{AgentKind, SessionSummary};
use chrono::{DateTime, Datelike as _, Days, Local, NaiveDate};
use collections::HashSet;
use gpui::{App, AppContext as _, SharedString, Task};
use i18n::t;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};
use util::ResultExt as _;

const VIEW_KEY: &str = "agent-history-view";

/// The tabs that have a session open, as [`crate::agent_tabs::open_sessions`]
/// names them.
pub(crate) type OpenSessions = HashSet<(project::AgentId, SharedString)>;

/// How every project's sessions are gathered together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Grouping {
    #[default]
    Project,
    Day,
}

/// The part of the view that is remembered from one run to the next.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Scope {
    pub(crate) every_project: bool,
    pub(crate) grouping: Grouping,
}

impl Scope {
    pub(crate) fn load(cx: &App) -> Self {
        db::kvp::KeyValueStore::global(cx)
            .read_kvp(VIEW_KEY)
            .log_err()
            .flatten()
            .and_then(|raw| serde_json::from_str(&raw).log_err())
            .unwrap_or_default()
    }

    pub(crate) fn save(self, cx: &App) -> Task<()> {
        let kvp = db::kvp::KeyValueStore::global(cx);
        cx.background_spawn(async move {
            if let Some(raw) = serde_json::to_string(&self).log_err() {
                kvp.write_kvp(VIEW_KEY.to_string(), raw).await.log_err();
            }
        })
    }
}

/// How long ago a session was last written to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Age {
    Today,
    Week,
    Month,
}

impl Age {
    pub(crate) const ALL: [Self; 3] = [Self::Today, Self::Week, Self::Month];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Today => t("Today"),
            Self::Week => t("Past 7 Days"),
            Self::Month => t("Past 30 Days"),
        }
    }

    fn days_before_today(self) -> u64 {
        match self {
            Self::Today => 0,
            Self::Week => 6,
            Self::Month => 29,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Filters {
    pub(crate) agent: Option<AgentKind>,
    pub(crate) age: Option<Age>,
    /// Only sessions a tab is showing, or only those none is.
    pub(crate) in_a_tab: Option<bool>,
}

impl Filters {
    pub(crate) fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Everything that decides which sessions are listed and under what, apart
/// from the search box.
#[derive(Clone, Debug)]
pub(crate) struct Listing {
    pub(crate) roots: Vec<PathBuf>,
    pub(crate) scope: Scope,
    pub(crate) filters: Filters,
    pub(crate) open: OpenSessions,
    pub(crate) today: NaiveDate,
}

impl Listing {
    pub(crate) fn keeps(&self, session: &SessionSummary) -> bool {
        if !self.scope.every_project && !session.is_within(&self.roots) {
            return false;
        }
        if self
            .filters
            .agent
            .is_some_and(|agent| agent != session.agent)
        {
            return false;
        }
        if let Some(age) = self.filters.age {
            let earliest = self
                .today
                .checked_sub_days(Days::new(age.days_before_today()))
                .unwrap_or(NaiveDate::MIN);
            if day_of(session.updated_at) < earliest {
                return false;
            }
        }
        match self.filters.in_a_tab {
            Some(wanted) => self.open.contains(&open_key(session)) == wanted,
            None => true,
        }
    }

    pub(crate) fn group_of(&self, session: &SessionSummary) -> Group {
        if !self.scope.every_project {
            return Group::Agent(session.agent);
        }
        match self.scope.grouping {
            Grouping::Project => Group::Project(session.cwd.clone()),
            Grouping::Day => Group::Day(day_of(session.updated_at)),
        }
    }
}

pub(crate) fn open_key(session: &SessionSummary) -> (project::AgentId, SharedString) {
    (
        project::AgentId::new(session.agent.builtin_agent_id()),
        SharedString::from(session.id.to_string()),
    )
}

pub(crate) fn day_of(time: SystemTime) -> NaiveDate {
    DateTime::<Local>::from(time).date_naive()
}

/// The heading a run of sessions is listed under.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Group {
    Agent(AgentKind),
    Project(PathBuf),
    Day(NaiveDate),
}

/// The name a project's folder goes by: its last part, or the whole of a path
/// that has none.
pub(crate) fn project_name(folder: &Path) -> String {
    match folder.file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None => folder.to_string_lossy().into_owned(),
    }
}

pub(crate) fn day_label(day: NaiveDate, today: NaiveDate) -> String {
    if day == today {
        t("Today").to_string()
    } else if today.pred_opt() == Some(day) {
        t("Yesterday").to_string()
    } else if day.year() == today.year() {
        day.format("%A, %B %-d").to_string()
    } else {
        day.format("%B %-d, %Y").to_string()
    }
}
