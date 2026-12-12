//! A saved view's filter, applied here: GitHub returns every item of a
//! project whatever the view's filter says. The syntax is GitHub's own:
//! terms separated by spaces all have to hold, `field:a,b` holds when the
//! field is `a` or `b`, a leading `-` turns a term round, `no:field` and
//! `has:field` ask about an empty field, and words without a colon look in
//! the title. Numbers and dates take `>`, `>=`, `<`, `<=` and `a..b`;
//! `@me`, `@today` (with `-7d` or `+2w`) and `@current`, `@next` and
//! `@previous` iterations mean what they mean on github.com.

use github::{
    ProjectDetails, ProjectField, ProjectFieldKind, ProjectItemContent, ProjectItemState,
    ProjectV2Item, ProjectValue,
};
use time::{Date, Duration, Month, OffsetDateTime, UtcOffset};

use crate::projects::project_layout::{cell_text, item_title, value_of};

/// What a filter needs besides the items: who is signed in, the day, and
/// the offset a time is read in to get its day, the user's own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilterScope {
    pub login: String,
    pub today: Date,
    pub offset: UtcOffset,
}

impl FilterScope {
    /// The signed-in `login`, today where the user is.
    pub fn now(login: String) -> Self {
        let offset = local_offset();
        Self {
            login,
            today: OffsetDateTime::now_utc().to_offset(offset).date(),
            offset,
        }
    }
}

/// `time` refuses to read the local offset once other threads run, which is
/// always the case here; the C library's own answer, through `chrono`, has
/// no such rule.
fn local_offset() -> UtcOffset {
    UtcOffset::current_local_offset()
        .ok()
        .or_else(|| {
            let seconds = chrono::Local::now().offset().local_minus_utc();
            UtcOffset::from_whole_seconds(seconds).ok()
        })
        .unwrap_or(UtcOffset::UTC)
}

const KINDS: [&str; 7] = [
    "open",
    "closed",
    "merged",
    "draft",
    "issue",
    "pr",
    "pull-request",
];

#[derive(Clone, Debug, PartialEq)]
pub struct ViewFilter {
    terms: Vec<Term>,
    /// Terms this filter cannot apply, as written; they let every item by.
    pub ignored: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct Term {
    negated: bool,
    test: Test,
}

#[derive(Clone, Debug, PartialEq)]
enum Test {
    /// Words looked for in the title.
    Text(String),
    /// `is:open`, `is:pr`, …
    Is(Vec<String>),
    /// `field:value,value`.
    Values {
        field: Qualifier,
        values: Vec<String>,
    },
    /// `no:field`, or `has:field` turned round.
    Empty(Qualifier),
}

/// The field a qualifier names.
#[derive(Clone, Debug, PartialEq)]
enum Qualifier {
    Assignees,
    Labels,
    Repository,
    Reviewers,
    ParentIssue,
    IssueType,
    Title,
    /// One of the project's fields, by id.
    Field(String),
}

impl ViewFilter {
    pub fn parse(filter: &str, details: &ProjectDetails) -> Self {
        let mut terms = Vec::new();
        let mut ignored = Vec::new();
        let (tokens, unbalanced) = tokens(filter);
        let last = tokens.len().saturating_sub(1);
        for (position, token) in tokens.into_iter().enumerate() {
            // A quote left open runs to the end; what it meant is unknown.
            if unbalanced && position == last {
                ignored.push(token);
                continue;
            }
            let (negated, body) = match token.strip_prefix('-') {
                Some(rest) if !rest.is_empty() => (true, rest),
                _ => (false, token.as_str()),
            };
            // `"fix: crash"` is words; `"Due date":…` a quoted name.
            let qualified = body
                .split_once(':')
                .filter(|(name, _)| !name.is_empty() && name.matches('"').count() % 2 == 0);
            let Some((name, value)) = qualified else {
                let words = unquote(body).to_lowercase();
                if !words.is_empty() {
                    terms.push(Term {
                        negated,
                        test: Test::Text(words),
                    });
                }
                continue;
            };
            let values = split_values(value);
            let name = unquote(name).to_lowercase();
            // `has:` is `no:` turned round.
            let (negated, test) = match name.as_str() {
                _ if values.is_empty() => (negated, None),
                "is" => (
                    negated,
                    values
                        .iter()
                        .all(|kind| KINDS.contains(&kind.to_lowercase().as_str()))
                        .then(|| Test::Is(values)),
                ),
                "no" | "has" if values.len() > 1 => (negated, None),
                "no" => (negated, qualifier(&values[0], details).map(Test::Empty)),
                "has" => (!negated, qualifier(&values[0], details).map(Test::Empty)),
                _ => (
                    negated,
                    qualifier(&name, details)
                        .filter(|field| applies(field, &values, details))
                        .map(|field| Test::Values { field, values }),
                ),
            };
            match test {
                Some(test) => terms.push(Term { negated, test }),
                None => ignored.push(token.clone()),
            }
        }
        Self { terms, ignored }
    }

    pub fn matches(
        &self,
        details: &ProjectDetails,
        item: &ProjectV2Item,
        scope: &FilterScope,
    ) -> bool {
        // Nothing of a hidden item can be read, so no filter can rule it out;
        // nor can a term about what an item does not say of itself.
        item.content == ProjectItemContent::Redacted
            || self.terms.iter().all(|term| {
                term.test
                    .holds(details, item, scope)
                    .is_none_or(|holds| holds != term.negated)
            })
    }
}

/// Items of `order` the view's filter lets by, in the same order.
pub fn filtered(
    filter: Option<&str>,
    details: &ProjectDetails,
    items: &[ProjectV2Item],
    order: Vec<usize>,
    scope: &FilterScope,
) -> Vec<usize> {
    let Some(filter) = filter.filter(|filter| !filter.trim().is_empty()) else {
        return order;
    };
    let filter = ViewFilter::parse(filter, details);
    order
        .into_iter()
        .filter(|index| {
            items
                .get(*index)
                .is_some_and(|item| filter.matches(details, item, scope))
        })
        .collect()
}

/// Spaces split terms, except inside quotes. Also says whether the last
/// quote was left open.
fn tokens(filter: &str) -> (Vec<String>, bool) {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for character in filter.chars() {
        match character {
            '"' => {
                quoted = !quoted;
                current.push(character);
            }
            character if character.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            character => current.push(character),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    (tokens, quoted)
}

fn unquote(text: &str) -> String {
    text.replace('"', "")
}

/// `a,b` means either; a comma inside quotes is part of the name.
fn split_values(value: &str) -> Vec<String> {
    let mut values = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for character in value.chars() {
        match character {
            '"' => quoted = !quoted,
            ',' if !quoted => values.push(std::mem::take(&mut current)),
            character => current.push(character),
        }
    }
    values.push(current);
    values
        .into_iter()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect()
}

/// Whether every value is one this filter can apply to the field: a number
/// or a date that reads as one, an iteration by name or by `@current`,
/// `@next` and `@previous` (comparing iterations is left to github.com).
fn applies(field: &Qualifier, values: &[String], details: &ProjectDetails) -> bool {
    let Qualifier::Field(id) = field else {
        return true;
    };
    let any_day = time::macros::date!(2000 - 01 - 01);
    match details.field(id).map(|field| &field.kind) {
        Some(ProjectFieldKind::Iteration(_)) => values.iter().all(|value| {
            let value = value.to_lowercase();
            matches!(value.as_str(), "@current" | "@next" | "@previous")
                || !(value.starts_with(['<', '>', '@']) || value.contains(".."))
        }),
        Some(ProjectFieldKind::Number) => values
            .iter()
            .all(|value| readable(value, |text| text.parse::<f64>().ok())),
        Some(
            ProjectFieldKind::Date
            | ProjectFieldKind::Created
            | ProjectFieldKind::Updated
            | ProjectFieldKind::Closed,
        ) => values
            .iter()
            .all(|value| readable(value, |text| day_from(text, any_day))),
        _ => true,
    }
}

/// Whether `wanted` is a comparison [`compare`] can read.
fn readable<T>(wanted: &str, read: impl Fn(&str) -> Option<T>) -> bool {
    if let Some((low, high)) = wanted.split_once("..") {
        let side = |side: &str| side == "*" || read(side).is_some();
        return side(low) && side(high);
    }
    let bare = [">=", "<=", ">", "<"]
        .iter()
        .find_map(|prefix| wanted.strip_prefix(prefix))
        .unwrap_or(wanted);
    read(bare).is_some()
}

/// GitHub writes a field's name in a filter lowercased, spaces as hyphens.
fn qualifier_name(name: &str) -> String {
    name.trim().to_lowercase().replace(' ', "-")
}

/// The project's own fields are looked up first: an older project can have
/// a field of its own named like one of GitHub's, `Type` say.
fn qualifier(name: &str, details: &ProjectDetails) -> Option<Qualifier> {
    let name = qualifier_name(name);
    let own = details
        .fields
        .iter()
        .find(|field| qualifier_name(&field.name) == name)
        .map(|field| match field.kind {
            ProjectFieldKind::Assignees => Qualifier::Assignees,
            ProjectFieldKind::Labels => Qualifier::Labels,
            ProjectFieldKind::Repository => Qualifier::Repository,
            ProjectFieldKind::Reviewers => Qualifier::Reviewers,
            ProjectFieldKind::ParentIssue => Qualifier::ParentIssue,
            ProjectFieldKind::IssueType => Qualifier::IssueType,
            ProjectFieldKind::Title => Qualifier::Title,
            _ => Qualifier::Field(field.id.clone()),
        });
    own.or(match name.as_str() {
        "assignee" | "assignees" => Some(Qualifier::Assignees),
        "label" | "labels" => Some(Qualifier::Labels),
        "repo" | "repository" => Some(Qualifier::Repository),
        "reviewer" | "reviewers" => Some(Qualifier::Reviewers),
        "parent-issue" => Some(Qualifier::ParentIssue),
        "type" => Some(Qualifier::IssueType),
        "title" => Some(Qualifier::Title),
        _ => None,
    })
}

impl Test {
    /// `None` when the item does not say: an issue whose state did not
    /// come back.
    fn holds(
        &self,
        details: &ProjectDetails,
        item: &ProjectV2Item,
        scope: &FilterScope,
    ) -> Option<bool> {
        Some(match self {
            Test::Text(words) => item_title(item).to_lowercase().contains(words.as_str()),
            Test::Is(kinds) => {
                let answers = kinds.iter().map(|kind| is(item, kind)).collect::<Vec<_>>();
                if answers.contains(&Some(true)) {
                    true
                } else if answers.contains(&None) {
                    return None;
                } else {
                    false
                }
            }
            Test::Empty(field) => field.texts(details, item).is_empty(),
            Test::Values { field, values } => {
                let field_kind = match field {
                    Qualifier::Field(id) => details.field(id),
                    _ => None,
                };
                values.iter().any(|value| match field_kind {
                    Some(field) => field_holds(field, item, value, scope),
                    None if *field == Qualifier::Title => item_title(item)
                        .to_lowercase()
                        .contains(&value.to_lowercase()),
                    None => {
                        let wanted = if value.eq_ignore_ascii_case("@me") {
                            scope.login.to_lowercase()
                        } else {
                            value.to_lowercase()
                        };
                        field
                            .texts(details, item)
                            .iter()
                            .any(|text| text.to_lowercase() == wanted)
                    }
                })
            }
        })
    }
}

impl Qualifier {
    /// What the item holds in the field, one text per value.
    fn texts(&self, details: &ProjectDetails, item: &ProjectV2Item) -> Vec<String> {
        let single =
            |text: Option<String>| text.into_iter().filter(|text| !text.is_empty()).collect();
        match self {
            Qualifier::Assignees => item.assignees.clone(),
            Qualifier::Labels => item.labels.iter().map(|label| label.name.clone()).collect(),
            Qualifier::Reviewers => item.info.reviewers.clone(),
            Qualifier::Repository => single(match &item.content {
                ProjectItemContent::Issue { repository, .. }
                | ProjectItemContent::PullRequest { repository, .. } => Some(repository.clone()),
                _ => None,
            }),
            Qualifier::ParentIssue => single(
                item.info
                    .parent
                    .as_ref()
                    .map(|(reference, _)| reference.clone()),
            ),
            Qualifier::IssueType => single(item.info.issue_type.clone()),
            Qualifier::Title => single(Some(item_title(item).to_string())),
            Qualifier::Field(id) => single(details.field(id).map(|field| cell_text(field, item))),
        }
    }
}

/// `None` for a term about the state of an issue or pull request whose
/// state did not come back.
fn is(item: &ProjectV2Item, kind: &str) -> Option<bool> {
    let state = item.state;
    let draft_issue = matches!(item.content, ProjectItemContent::DraftIssue { .. });
    let kind = kind.to_lowercase();
    let pull_request = matches!(item.content, ProjectItemContent::PullRequest { .. });
    let asks_state = match kind.as_str() {
        "open" | "closed" | "merged" => true,
        // Only a pull request can be a draft by its state; an issue never is.
        "draft" => pull_request,
        _ => false,
    };
    if asks_state && state.is_none() && !draft_issue {
        return None;
    }
    Some(match kind.as_str() {
        "open" => {
            matches!(
                state,
                Some(ProjectItemState::Open | ProjectItemState::Draft)
            ) || draft_issue
        }
        "closed" => matches!(
            state,
            Some(ProjectItemState::Closed | ProjectItemState::NotPlanned)
        ),
        "merged" => state == Some(ProjectItemState::Merged),
        "draft" => state == Some(ProjectItemState::Draft) || draft_issue,
        "issue" => matches!(item.content, ProjectItemContent::Issue { .. }),
        _ => matches!(item.content, ProjectItemContent::PullRequest { .. }),
    })
}

/// A value of one of the project's own fields: a number or a date compared,
/// an iteration by name or by `@current`, the rest by name.
fn field_holds(
    field: &ProjectField,
    item: &ProjectV2Item,
    wanted: &str,
    scope: &FilterScope,
) -> bool {
    match (&field.kind, value_of(item, &field.id)) {
        (ProjectFieldKind::Number, Some(ProjectValue::Number(number))) => {
            compare(wanted, *number, |text| text.parse::<f64>().ok())
        }
        (ProjectFieldKind::Date, Some(ProjectValue::Date(date))) => parse_day(date)
            .is_some_and(|date| compare(wanted, date, |text| day_from(text, scope.today))),
        (
            ProjectFieldKind::Iteration(iterations),
            Some(ProjectValue::Iteration {
                iteration_id,
                title,
                ..
            }),
        ) => match wanted.to_lowercase().as_str() {
            relative @ ("@current" | "@next" | "@previous") => {
                relative_iteration(iterations, relative, scope.today)
                    .is_some_and(|iteration| &iteration.id == iteration_id)
            }
            wanted => title.to_lowercase() == wanted,
        },
        (ProjectFieldKind::Created | ProjectFieldKind::Updated | ProjectFieldKind::Closed, _) => {
            let time = match field.kind {
                ProjectFieldKind::Created => item.info.created_at.as_deref(),
                ProjectFieldKind::Updated => item.info.updated_at.as_deref(),
                _ => item.info.closed_at.as_deref(),
            };
            time.and_then(|time| local_day(time, scope.offset))
                .is_some_and(|date| compare(wanted, date, |text| day_from(text, scope.today)))
        }
        (ProjectFieldKind::Text, Some(ProjectValue::Text(text))) => {
            text.to_lowercase().contains(&wanted.to_lowercase())
        }
        _ => cell_text(field, item).to_lowercase() == wanted.to_lowercase(),
    }
}

/// `5`, `>5`, `>=5`, `<5`, `<=5` or `1..5`.
fn compare<T: PartialOrd + Copy>(wanted: &str, have: T, read: impl Fn(&str) -> Option<T>) -> bool {
    if let Some((low, high)) = wanted.split_once("..") {
        let low = if low == "*" { None } else { read(low) };
        let high = if high == "*" { None } else { read(high) };
        return low.is_none_or(|low| have >= low) && high.is_none_or(|high| have <= high);
    }
    for (prefix, test) in [
        (">=", (|have: T, want: T| have >= want) as fn(T, T) -> bool),
        ("<=", |have, want| have <= want),
        (">", |have, want| have > want),
        ("<", |have, want| have < want),
    ] {
        if let Some(rest) = wanted.strip_prefix(prefix) {
            return read(rest).is_some_and(|want| test(have, want));
        }
    }
    read(wanted).is_some_and(|want| have == want)
}

fn parse_day(text: &str) -> Option<Date> {
    let format = time::macros::format_description!("[year]-[month]-[day]");
    Date::parse(text, &format).ok()
}

/// The day an ISO 8601 time falls on at `offset`.
pub fn local_day(time: &str, offset: UtcOffset) -> Option<Date> {
    let format = time::format_description::well_known::Rfc3339;
    OffsetDateTime::parse(time, &format)
        .ok()?
        .checked_to_offset(offset)
        .map(|time| time.date())
}

/// `YYYY-MM-DD`, or `@today` moved by `-7d`, `+2w`, `-1m` or `+1y`.
fn day_from(text: &str, today: Date) -> Option<Date> {
    let lowered = text.to_lowercase();
    let Some(offset) = lowered.strip_prefix("@today") else {
        return parse_day(text);
    };
    if offset.is_empty() {
        return Some(today);
    }
    let (sign, rest) = if let Some(rest) = offset.strip_prefix('-') {
        (-1, rest)
    } else {
        (1, offset.strip_prefix('+')?)
    };
    let unit = rest.chars().last()?;
    // Digits only: `--5d` is no offset, and a count past ten thousand
    // years is no day at all.
    let digits = rest.strip_suffix(unit)?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let count = digits
        .parse::<i64>()
        .ok()
        .filter(|count| *count <= 3_650_000)?;
    let count = sign * count;
    match unit {
        'd' => today.checked_add(Duration::days(count)),
        'w' => today.checked_add(Duration::weeks(count)),
        'm' => add_months(today, count),
        'y' => add_months(today, count.checked_mul(12)?),
        _ => None,
    }
}

/// The same day `months` later, or the month's last day when it is shorter.
fn add_months(day: Date, months: i64) -> Option<Date> {
    let index = i64::from(day.year()) * 12 + i64::from(u8::from(day.month())) - 1 + months;
    let year = i32::try_from(index.div_euclid(12)).ok()?;
    let month = Month::try_from(u8::try_from(index.rem_euclid(12) + 1).ok()?).ok()?;
    let last = time::util::days_in_month(month, year);
    Date::from_calendar_date(year, month, day.day().min(last)).ok()
}

/// `@current`: the open iteration under way today; `@next` the first open
/// one after it; `@previous` the last one before it.
fn relative_iteration<'a>(
    iterations: &'a [github::ProjectIteration],
    which: &str,
    today: Date,
) -> Option<&'a github::ProjectIteration> {
    let mut dated = iterations
        .iter()
        .filter_map(|iteration| Some((parse_day(&iteration.start_date)?, iteration)))
        .collect::<Vec<_>>();
    dated.sort_by_key(|(start, _)| *start);
    let current = dated
        .iter()
        .rposition(|(start, iteration)| *start <= today && !iteration.completed);
    let found = match which {
        "@current" => dated.get(current?),
        "@next" => dated
            .iter()
            .find(|(start, iteration)| *start > today && !iteration.completed),
        _ => {
            let before = current.unwrap_or(dated.partition_point(|(start, _)| *start <= today));
            before
                .checked_sub(1)
                .and_then(|position| dated.get(position))
        }
    };
    found.map(|(_, iteration)| *iteration)
}
