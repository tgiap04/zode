//! `Retry-After`, which names a wait as seconds or as an HTTP date.

use std::time::Duration;

use chrono::{DateTime, Utc};

/// However long a server says to wait, no longer than this.
const MAX_WAIT: Duration = Duration::from_secs(24 * 60 * 60);

/// The wait `value` names, counted from `now`. `None` where it names none, so
/// that the caller keeps its own back-off.
pub(crate) fn parse(value: &str, now: DateTime<Utc>) -> Option<Duration> {
    let value = value.trim();
    let wait = match value.parse::<f64>() {
        Ok(seconds) if seconds.is_finite() => {
            let seconds = seconds.ceil().min(MAX_WAIT.as_secs_f64());
            Duration::try_from_secs_f64(seconds).ok()?
        }
        _ => (DateTime::parse_from_rfc2822(value)
            .ok()?
            .with_timezone(&Utc)
            - now)
            .to_std()
            .ok()?,
    };
    (!wait.is_zero()).then(|| wait.min(MAX_WAIT))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_is_read_as_seconds_or_as_a_date_and_capped_at_a_day() {
        let now = DateTime::parse_from_rfc3339("2026-12-01T00:00:00Z")
            .expect("a fixed instant")
            .with_timezone(&Utc);
        let wait = |value: &str| parse(value, now).map(|wait| wait.as_secs());
        assert_eq!(wait("90"), Some(90));
        assert_eq!(wait(" 1.5 "), Some(2));
        assert_eq!(wait("Tue, 01 Dec 2026 00:02:00 GMT"), Some(120));
        assert_eq!(wait("999999999"), Some(86_400));
        assert_eq!(wait("Fri, 01 Jan 2100 00:00:00 GMT"), Some(86_400));
        for value in [
            "0",
            "-5",
            "Mon, 30 Nov 2026 00:00:00 GMT",
            "soon",
            "",
            "NaN",
        ] {
            assert_eq!(wait(value), None, "{value}");
        }
    }
}
