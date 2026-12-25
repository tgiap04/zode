//! Reading, from what a CLI tells its user, that it stopped at a usage limit
//! and when that limit resets.
//!
//! The wording belongs to the CLIs. A line that reads otherwise is no limit,
//! and one without a time it can be read from is a limit with no known reset.

use chrono::{DateTime, Datelike as _, Days, NaiveDate, NaiveTime, TimeZone, Utc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsageLimit {
    pub resets_at: Option<DateTime<Utc>>,
    /// The one model the limit counts against, while the others go on. `None`
    /// is the whole account.
    pub model: Option<&'static str>,
}

/// The models Claude Code names a limit of their own after.
const ONE_MODEL_METERS: [&str; 4] = ["opus", "sonnet", "haiku", "fable"];

/// What Claude writes in place of a reply when it is out: "You've hit your
/// session limit \u{b7} resets 3pm (Asia/Tokyo)", with "Nov 20 at 3pm" for one
/// further off, and in older versions "Claude AI usage limit reached|<epoch>".
///
/// `text` has to be an error the CLI reported, never something the model said.
/// `zone` is this machine's, which is the one the CLI writes in unless it
/// names another.
pub fn claude<Z: TimeZone>(text: &str, at: DateTime<Utc>, zone: &Z) -> Option<UsageLimit> {
    claude_in(text, at, zone, zone_name)
}

fn claude_in<Z: TimeZone>(
    text: &str,
    at: DateTime<Utc>,
    zone: &Z,
    zone_name: fn() -> Option<String>,
) -> Option<UsageLimit> {
    let text = text.trim().replace('\u{2019}', "'");
    if let Some(epoch) = text.strip_prefix("Claude AI usage limit reached|") {
        let resets_at = epoch
            .trim()
            .parse()
            .ok()
            .and_then(|seconds| DateTime::from_timestamp(seconds, 0));
        return Some(UsageLimit {
            resets_at,
            model: None,
        });
    }
    let named = text.strip_prefix("You've hit your ")?;
    let (meter, rest) = named.split_once("limit")?;
    // "You've hit your weekly limit", not a sentence that gets to a limit.
    if meter.split_whitespace().count() > 3 {
        return None;
    }
    let resets_at = rest
        .split_once("resets ")
        .and_then(|(_, when)| reset(when, at, zone, zone_name));
    let meter = meter.to_ascii_lowercase();
    let model = ONE_MODEL_METERS
        .into_iter()
        .find(|model| meter.contains(model));
    Some(UsageLimit { resets_at, model })
}

/// What Codex shows: "You've hit your usage limit. Upgrade to Pro (\u{2026}) or try
/// again at 3:05 PM.", with "Jan 2nd, 2027 3:05 PM" for one further off.
///
/// Looked for on its screen, where long lines are wrapped, and only where the
/// CLI marks it as its own notice, which it does in the first column: what a
/// model or a command wrote is indented. It counts while it is the last thing
/// said, with nothing but the prompt below.
pub fn codex_screen<Z: TimeZone>(
    screen: &str,
    now: DateTime<Utc>,
    zone: &Z,
) -> Option<(String, UsageLimit)> {
    const NOTICE: &str = "\u{25a0} You've hit your usage limit";
    let lines: Vec<String> = screen
        .lines()
        .map(|line| line.trim_end().replace('\u{2019}', "'"))
        .collect();
    let start = lines.iter().rposition(|line| line.starts_with(NOTICE))?;
    let below = &lines[start + 1..];
    // The prompt is one of these; a second one is a message sent since.
    let prompts = below.iter().filter(|line| line.starts_with('\u{203a}'));
    // The notice itself may be wrapped to the first column. All else there, but
    // for the prompt, came later.
    let went_on = below
        .iter()
        .skip_while(|line| !line.is_empty())
        .any(|line| !line.is_empty() && !line.starts_with([' ', '\u{203a}']));
    if prompts.count() > 1 || went_on {
        return None;
    }
    let notice = lines[start..]
        .iter()
        .map(|line| line.trim())
        .take_while(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let resets_at = notice
        .split_once("try again at ")
        .and_then(|(_, when)| reset(when, now, zone, zone_name));
    let limit = UsageLimit {
        resets_at,
        model: None,
    };
    Some((notice, limit))
}

/// The time `when` starts with, in the zone it names in brackets. `None` when
/// that is neither UTC nor `zone`, whose name `zone_name` gives: read as if it
/// were, the time would be off by hours.
fn reset<Z: TimeZone>(
    when: &str,
    after: DateTime<Utc>,
    zone: &Z,
    zone_name: fn() -> Option<String>,
) -> Option<DateTime<Utc>> {
    let named = when
        .split_once('(')
        .and_then(|(_, rest)| rest.split_once(')'))
        .map(|(name, _)| name)
        .filter(|name| !name.contains(char::is_whitespace));
    match named {
        None => reset_time(when, after, zone),
        Some("UTC" | "Etc/UTC" | "GMT" | "Etc/GMT") => reset_time(when, after, &Utc),
        Some(named) if zone_name().is_some_and(|name| is_same_zone(&name, named)) => {
            reset_time(when, after, zone)
        }
        Some(_) => None,
    }
}

/// The name of this machine's zone, as `chrono::Local` picks it.
fn zone_name() -> Option<String> {
    match std::env::var("TZ") {
        Ok(name) if !name.is_empty() => Some(name.trim_start_matches(':').to_string()),
        _ => iana_time_zone::get_timezone()
            .inspect_err(|error| log::warn!("this machine's time zone has no name: {error}"))
            .ok(),
    }
}

/// Node, which some CLIs run on, still says a few zones' former names.
fn is_same_zone(one: &str, other: &str) -> bool {
    const RENAMED: [(&str, &str); 12] = [
        ("America/Buenos_Aires", "America/Argentina/Buenos_Aires"),
        ("America/Godthab", "America/Nuuk"),
        ("America/Indianapolis", "America/Indiana/Indianapolis"),
        ("America/Louisville", "America/Kentucky/Louisville"),
        ("Asia/Calcutta", "Asia/Kolkata"),
        ("Asia/Katmandu", "Asia/Kathmandu"),
        ("Asia/Rangoon", "Asia/Yangon"),
        ("Asia/Saigon", "Asia/Ho_Chi_Minh"),
        ("Atlantic/Faeroe", "Atlantic/Faroe"),
        ("Africa/Asmera", "Africa/Asmara"),
        ("Europe/Kiev", "Europe/Kyiv"),
        ("Pacific/Enderbury", "Pacific/Kanton"),
    ];
    let current = |name: &str| {
        RENAMED
            .iter()
            .find(|(former, _)| name.eq_ignore_ascii_case(former))
            .map_or(name.to_ascii_lowercase(), |(_, name)| {
                name.to_ascii_lowercase()
            })
    };
    current(one) == current(other)
}

/// `3pm`, `3:05 PM`, `Nov 20, 3pm`, `Nov 20 at 3pm`, `Jan 2nd, 2027 3:05 PM` at
/// the start of `text`, as the first such time after `after`.
fn reset_time<Z: TimeZone>(text: &str, after: DateTime<Utc>, zone: &Z) -> Option<DateTime<Utc>> {
    let mut words = text
        .split(|character: char| character.is_whitespace() || character == ',')
        .filter(|word| !word.is_empty() && *word != "at")
        .peekable();
    let today = after.with_timezone(zone).date_naive();
    let mut date = None;
    if let Some(month) = words.peek().and_then(|word| month(word)) {
        words.next();
        let day: u32 = words
            .next()?
            .trim_end_matches(|character: char| character.is_ascii_alphabetic())
            .parse()
            .ok()?;
        let year = words
            .next_if(|word| word.len() == 4 && word.chars().all(|c| c.is_ascii_digit()))
            .and_then(|year| year.parse().ok());
        date = Some((year, month, day));
    }
    let clock = words.next()?;
    let time = time_of_day(clock, words.next())?;
    let on = |date: NaiveDate| {
        zone.from_local_datetime(&date.and_time(time))
            .earliest()
            .map(|at| at.with_timezone(&Utc))
            .filter(|at| *at > after)
    };
    match date {
        Some((Some(year), month, day)) => on(NaiveDate::from_ymd_opt(year, month, day)?),
        Some((None, month, day)) => on(NaiveDate::from_ymd_opt(today.year(), month, day)?)
            .or_else(|| on(NaiveDate::from_ymd_opt(today.year() + 1, month, day)?)),
        None => on(today).or_else(|| on(today.checked_add_days(Days::new(1))?)),
    }
}

fn month(word: &str) -> Option<u32> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    MONTHS
        .iter()
        .position(|month| word.eq_ignore_ascii_case(month))
        .and_then(|index| u32::try_from(index + 1).ok())
}

/// `3pm`, `3:05pm`, or `3:05` with `next` being `PM`.
fn time_of_day(clock: &str, next: Option<&str>) -> Option<NaiveTime> {
    let clock = clock.trim_end_matches('.').to_ascii_lowercase();
    let next = next.map(|next| next.trim_end_matches('.').to_ascii_lowercase());
    let (clock, afternoon) = if let Some(clock) = clock.strip_suffix("pm") {
        (clock, true)
    } else if let Some(clock) = clock.strip_suffix("am") {
        (clock, false)
    } else {
        match next.as_deref() {
            Some("pm") => (clock.as_str(), true),
            Some("am") => (clock.as_str(), false),
            _ => return None,
        }
    };
    let (hour, minute) = clock.split_once(':').unwrap_or((clock, "0"));
    let hour: u32 = hour.parse().ok().filter(|hour| (1..=12).contains(hour))?;
    let hour = hour % 12 + if afternoon { 12 } else { 0 };
    NaiveTime::from_hms_opt(hour, minute.parse().ok()?, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    fn hanoi() -> FixedOffset {
        FixedOffset::east_opt(7 * 3600).unwrap()
    }

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text).unwrap().to_utc()
    }

    /// Two in the afternoon, there.
    fn now() -> DateTime<Utc> {
        at("2026-12-22T14:00:00+07:00")
    }

    fn claude_reset(text: &str) -> Option<DateTime<Utc>> {
        let zone_name = || Some("Asia/Ho_Chi_Minh".to_string());
        claude_in(text, now(), &hanoi(), zone_name)
            .expect(text)
            .resets_at
    }

    #[test]
    fn claudes_reset_is_the_next_such_time() {
        for (text, reset) in [
            (
                "You've hit your session limit \u{b7} resets 3pm (Asia/Saigon)",
                "2026-12-22T15:00:00+07:00",
            ),
            (
                "You\u{2019}ve hit your limit \u{b7} resets 2:30pm",
                "2026-12-22T14:30:00+07:00",
            ),
            // Not one that has passed, the minute it was written included.
            (
                "You've hit your session limit \u{b7} resets 2pm",
                "2026-12-23T14:00:00+07:00",
            ),
            (
                "You've hit your session limit \u{b7} resets 12am",
                "2026-12-23T00:00:00+07:00",
            ),
            (
                "You've hit your weekly limit \u{b7} resets Dec 25 at 9am",
                "2026-12-25T09:00:00+07:00",
            ),
            (
                "You've hit your Opus limit \u{b7} resets Jan 2, 12pm",
                "2027-01-02T12:00:00+07:00",
            ),
        ] {
            assert_eq!(claude_reset(text), Some(at(reset)), "{text}");
        }
        assert_eq!(
            claude_reset("Claude AI usage limit reached|1798000000"),
            DateTime::from_timestamp(1_798_000_000, 0)
        );
    }

    #[test]
    fn a_limit_of_one_model_is_told_from_the_account_s() {
        let model = |text: &str| claude_in(text, now(), &hanoi(), || None).expect(text).model;
        for (text, expected) in [
            ("You've hit your Opus limit \u{b7} resets 3pm", "opus"),
            ("You've hit your weekly Sonnet limit", "sonnet"),
            ("You've hit your Fable 5 limit", "fable"),
        ] {
            assert_eq!(model(text), Some(expected), "{text}");
        }
        for text in [
            "You've hit your session limit \u{b7} resets 3pm",
            "You've hit your weekly limit",
            "You've hit your limit",
            "Claude AI usage limit reached|1798000000",
        ] {
            assert_eq!(model(text), None, "{text}");
        }
    }

    #[test]
    fn a_limit_whose_reset_cannot_be_read_is_still_one() {
        for text in [
            "You've hit your weekly limit",
            "You've hit your session limit \u{b7} resets soon",
            "You've hit your session limit \u{b7} resets 25pm",
            "You've hit your session limit \u{b7} resets Feb 30 at 3pm",
            "Claude AI usage limit reached|",
        ] {
            assert_eq!(claude_reset(text), None, "{text}");
        }
    }

    #[test]
    fn other_errors_and_prose_are_no_limit() {
        for text in [
            "API Error: 529 Overloaded",
            "I think you've hit your session limit",
            "You've hit your target and we should now talk about the limit",
            "",
        ] {
            assert_eq!(claude(text, now(), &hanoi()), None, "{text}");
        }
    }

    #[test]
    fn codexs_notice_is_read_off_a_wrapped_screen() {
        let screen = "\u{203a} fix it\n\n\u{25a0} You've hit your usage limit. Upgrade to Pro\n  \
                      (https://x.y/z) or try again at 3:05\n  PM.\n\n\u{203a} Write tests\n";
        let (notice, limit) = codex_screen(screen, now(), &hanoi()).unwrap();
        assert!(notice.ends_with("3:05 PM."));
        assert_eq!(limit.resets_at, Some(at("2026-12-22T15:05:00+07:00")));

        let far = "\u{25a0} You've hit your usage limit. Try later or try again at Jan 2nd, 2027 3:05 PM.";
        assert_eq!(
            codex_screen(far, now(), &hanoi()).unwrap().1.resets_at,
            Some(at("2027-01-02T15:05:00+07:00"))
        );
        assert_eq!(
            codex_screen(
                "\u{2022} You've hit your usage limit. (quoted)",
                now(),
                &hanoi()
            ),
            None
        );
    }

    #[test]
    fn a_notice_quoted_or_long_past_is_no_limit() {
        let notice = "\u{25a0} You've hit your usage limit. Try again at 3:05 PM.";
        let read = |screen: &str| codex_screen(screen, now(), &hanoi());
        assert!(read(&format!("{notice}\n\n\u{203a} again\n")).is_some());
        for screen in [
            format!("\u{2022} It printed:\n  {notice}\n\n\u{203a} \n"),
            format!("{notice}\n\n\u{203a} again\n\n\u{2022} Done.\n\n\u{203a} \n"),
            format!("{notice}\n\n/status\n\n\u{256d}\u{2500}\u{256e}\n\n\u{203a} \n"),
            // Sent, and being worked on.
            format!("{notice}\n\n\u{203a} again\n\n\u{203a} \n"),
        ] {
            assert_eq!(read(&screen), None, "{screen}");
        }
    }

    #[test]
    fn a_time_in_another_zone_is_not_read_in_this_one() {
        let limit =
            |zone: &str| format!("You've hit your session limit \u{b7} resets 3pm ({zone})");
        for unknown in ["Pacific/Kiritimati", "XYZ"] {
            assert_eq!(claude_reset(&limit(unknown)), None, "{unknown}");
        }
        for utc in ["UTC", "Etc/UTC"] {
            assert_eq!(
                claude_reset(&limit(utc)),
                Some(at("2026-12-22T15:00:00Z")),
                "{utc}"
            );
        }
        // A remark is no zone.
        assert_eq!(
            claude_reset(&limit("in an hour")),
            Some(at("2026-12-22T15:00:00+07:00"))
        );
        let screen =
            "\u{25a0} You've hit your usage limit, or try again at 3:05 PM (Pacific/Kiritimati).";
        assert_eq!(
            codex_screen(screen, now(), &hanoi()).unwrap().1.resets_at,
            None
        );
    }
}
