//! A key of a Team Coding Plan, which has no plan of its own: the team project
//! it spends from is looked up and remembered. Ported from Orca's
//! `zcode-team-plan.ts` (MIT).

use i18n::mark;
use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use serde_json::Value;

use crate::{
    Failure, FailureKind, Reading,
    usage_http::NoReply,
    zcode::{Attempt, Session, waiting},
};

const TEAMS_PATH: &str = "/api/biz/customer/getCustomerInfo";
const HINT: &str = mark(
    "No personal GLM Coding Plan found for this key. If this is a Team Coding \
                    Plan key, automatic team lookup did not return a Team project.",
);
/// How long a project that answered is asked first.
const FOUND_FOR: Duration = Duration::from_secs(30 * 60);
/// How long a key with no project left to try is not looked up again.
const NONE_FOR: Duration = Duration::from_secs(15 * 60);
const PROBES_PER_READ: usize = 3;
const MAX_TRIED: usize = 256;
const MAX_KEYS: usize = 16;

/// Which plan and key, without holding either.
type Account = [u8; 32];

/// A team's project, named as the quota request names it.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Scope {
    pub(crate) organization: String,
    pub(crate) project: String,
}

#[derive(Clone, Default)]
pub(crate) struct TeamMemory(Arc<Mutex<Memory>>);

#[derive(Default)]
struct Memory {
    found: Vec<(Account, (Scope, Instant))>,
    looked: Vec<(Account, Looked)>,
}

struct Looked {
    tried: Vec<Scope>,
    none_until: Option<Instant>,
    forgotten_at: Instant,
}

/// Puts `value` last under `account`, dropping the oldest where there is no room.
fn keep<T>(entries: &mut Vec<(Account, T)>, account: Account, value: T) {
    entries.retain(|(known, _)| *known != account);
    if entries.len() >= MAX_KEYS {
        entries.remove(0);
    }
    entries.push((account, value));
}

impl TeamMemory {
    fn lock(&self) -> MutexGuard<'_, Memory> {
        // Nothing here is left half written by a panic.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn found(&self, account: Account, now: Instant) -> Option<Scope> {
        let mut memory = self.lock();
        memory.found.retain(|(_, (_, until))| now < *until);
        memory
            .found
            .iter()
            .find(|(known, _)| *known == account)
            .map(|(_, (scope, _))| scope.clone())
    }

    fn remember(&self, account: Account, scope: Scope, now: Instant) {
        let mut memory = self.lock();
        memory.looked.retain(|(known, _)| *known != account);
        keep(&mut memory.found, account, (scope, now + FOUND_FOR));
    }

    fn forget(&self, account: Account) {
        self.lock().found.retain(|(known, _)| *known != account);
    }

    /// The projects already tried, or `None` while there is nothing to look for.
    fn tried(&self, account: Account, now: Instant) -> Option<Vec<Scope>> {
        let mut memory = self.lock();
        memory
            .looked
            .retain(|(_, looked)| now < looked.forgotten_at);
        match memory.looked.iter().find(|(known, _)| *known == account) {
            Some((_, looked)) if looked.none_until.is_some_and(|until| now < until) => None,
            Some((_, looked)) => Some(looked.tried.clone()),
            None => Some(Vec::new()),
        }
    }

    /// Notes what was tried, or with `None` that nothing is left to try.
    fn note(&self, account: Account, tried: Option<Vec<Scope>>, now: Instant) {
        let looked = Looked {
            none_until: tried.is_none().then(|| now + NONE_FOR),
            tried: tried.unwrap_or_default(),
            forgotten_at: now + FOUND_FOR,
        };
        keep(&mut self.lock().looked, account, looked);
    }
}

/// The quota of the key's own plan, or of the team project it belongs to.
pub(crate) async fn quota(session: &Session<'_>, memory: &TeamMemory) -> Result<Reading, Failure> {
    let account = session.plan.identity;
    let now = || session.reach.executor.now();
    let mut rejected: Option<(Scope, Failure)> = None;
    if let Some(scope) = memory.found(account, now()) {
        match session.quota(Some(&scope)).await {
            Attempt::Read(reading) => {
                memory.remember(account, scope, now());
                return Ok(reading);
            }
            Attempt::Transient(failure) => return Err(failure),
            Attempt::NoPersonalPlan(failure) | Attempt::Refused(failure) => {
                memory.forget(account);
                rejected = Some((scope, failure));
            }
        }
    }
    match session.quota(None).await {
        Attempt::Read(reading) => return Ok(reading),
        Attempt::NoPersonalPlan(_) => {}
        Attempt::Transient(failure) | Attempt::Refused(failure) => return Err(failure),
    }

    let (excluded, mut last) = rejected.unzip();
    let otherwise =
        |last: Option<Failure>| last.unwrap_or_else(|| Failure::new(FailureKind::Parse, HINT));
    let Some(mut tried) = memory.tried(account, now()) else {
        return Err(otherwise(last));
    };
    let Some(listed) = listed_projects(session).await? else {
        return Err(otherwise(last));
    };
    let mut untried: Vec<Scope> = Vec::new();
    for scope in listed {
        if excluded.as_ref() != Some(&scope) && !tried.contains(&scope) && !untried.contains(&scope)
        {
            untried.push(scope);
        }
    }
    if untried.is_empty() {
        memory.note(account, None, now());
        return Err(otherwise(last));
    }
    let more = untried.len() > PROBES_PER_READ;
    for (probed, scope) in untried.into_iter().take(PROBES_PER_READ).enumerate() {
        match session.quota(Some(&scope)).await {
            Attempt::Read(reading) => {
                memory.remember(account, scope, now());
                return Ok(reading);
            }
            Attempt::Transient(failure) => {
                if probed > 0 {
                    memory.note(account, Some(tried), now());
                }
                return Err(failure);
            }
            Attempt::NoPersonalPlan(failure) | Attempt::Refused(failure) => {
                if tried.len() < MAX_TRIED {
                    tried.push(scope);
                }
                last = Some(failure);
            }
        }
    }
    let left = more && tried.len() < MAX_TRIED;
    memory.note(account, left.then_some(tried), now());
    Err(otherwise(last))
}

/// The team projects of the key's account, `None` where the lookup was answered
/// with no list.
async fn listed_projects(session: &Session<'_>) -> Result<Option<Vec<Scope>>, Failure> {
    let failed = || Failure::new(FailureKind::Network, mark("ZCode team lookup failed"));
    let reply = match session.get(TEAMS_PATH, None).await {
        Ok(reply) => reply,
        Err(NoReply::TooLarge) => return Ok(None),
        Err(NoReply::TimedOut | NoReply::Unreachable) => return Err(failed()),
    };
    match reply.status.as_u16() {
        200..=299 => {}
        300..=399 => return Err(failed()),
        429 => {
            let limited = Failure::new(
                FailureKind::RateLimited,
                mark("ZCode team lookup rate limited (429)"),
            );
            return Err(waiting(limited, &reply));
        }
        500.. => return Err(waiting(failed(), &reply)),
        _ => return Ok(None),
    }
    Ok(serde_json::from_slice(&reply.body)
        .ok()
        .and_then(|payload| team_projects(&payload)))
}

fn team_projects(payload: &Value) -> Option<Vec<Scope>> {
    if !payload.is_object() {
        return None;
    }
    if let Some(code) = payload.get("code")
        && !matches!(code.as_f64(), Some(code) if code == 0.0 || code == 200.0)
    {
        return None;
    }
    let listed = |value: Option<&Value>| value.and_then(Value::as_array).cloned();
    // A value that goes into a header is printable ASCII or is left out.
    let named = |value: Option<&Value>| {
        let text = value?.as_str()?.trim();
        let printable = text.bytes().all(|byte| (0x20..=0x7e).contains(&byte));
        (!text.is_empty() && printable).then(|| text.to_string())
    };
    let organizations = listed(
        payload
            .get("data")
            .and_then(|data| data.get("organizations")),
    );
    let mut scopes = Vec::new();
    for organization in organizations.unwrap_or_default() {
        let Some(id) = named(organization.get("organizationId")) else {
            continue;
        };
        for project in listed(organization.get("projects")).unwrap_or_default() {
            let kind = project.get("projectType");
            let is_team = kind.and_then(Value::as_f64) == Some(2.0)
                || kind.and_then(Value::as_str) == Some("2");
            if let Some(project) = named(project.get("projectId")).filter(|_| is_team) {
                scopes.push(Scope {
                    organization: id.clone(),
                    project,
                });
            }
        }
    }
    Some(scopes)
}
