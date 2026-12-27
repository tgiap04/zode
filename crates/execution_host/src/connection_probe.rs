//! Measures whether the connection to another machine is fast enough to run a
//! project's builds and language servers there while its code stays here.
//!
//! The thresholds are the ones that decide whether that is worth building on:
//! a first copy of a typical repository within minutes, a saved file landing on
//! the other side within a second, and round trips short enough for a
//! language server to feel interactive.

use i18n::{Message, mark, tr_message, translate};
use std::time::{Duration, Instant};

use anyhow::Result;
use futures::{StreamExt as _, future::BoxFuture, stream::FuturesUnordered};

const LARGE_CHUNK_BYTES: usize = 256 * 1024;
const SMALL_FILE_BYTES: usize = 4 * 1024;
const LATENCY_ROUNDS: usize = 50;
const SAVE_ROUNDS: usize = 20;
const UPLOAD_BYTES: usize = 64 * 1024 * 1024;
const DOWNLOAD_BYTES: usize = 32 * 1024 * 1024;
const SMALL_FILES: usize = 2_000;
/// Large transfers keep a few chunks in flight, as a copy would; small files
/// keep many, since each costs a round trip of its own.
const LARGE_WINDOW: usize = 4;
const SMALL_WINDOW: usize = 32;

const REFERENCE_REPOSITORY_BYTES: f64 = 200.0 * 1_000_000.0;
const REFERENCE_REPOSITORY_FILES: f64 = 5_000.0;
const MAX_FIRST_SYNC: Duration = Duration::from_secs(5 * 60);
const MAX_SAVE_P95: Duration = Duration::from_secs(1);
const MAX_ROUND_TRIP_P95: Duration = Duration::from_millis(300);

/// One request to the other machine: what it carries there, what it asks back,
/// and whether the other side writes it to disk first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Probe {
    pub(crate) payload_bytes: usize,
    pub(crate) reply_bytes: usize,
    pub(crate) write_to_disk: bool,
}

pub(crate) type SendProbe<'a> = &'a dyn Fn(Probe) -> BoxFuture<'static, Result<()>>;
pub(crate) type Clock<'a> = &'a dyn Fn() -> Instant;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Summary {
    pub(crate) p50: Duration,
    pub(crate) p95: Duration,
    pub(crate) max: Duration,
}

impl Summary {
    /// Nearest-rank percentiles, so every reported value is one that was seen.
    pub(crate) fn of(mut samples: Vec<Duration>) -> Self {
        samples.sort_unstable();
        let rank = |percentile: f64| -> Duration {
            let Some(last) = samples.len().checked_sub(1) else {
                return Duration::ZERO;
            };
            let index = (percentile * samples.len() as f64).ceil() as usize;
            samples[index.saturating_sub(1).min(last)]
        };
        Self {
            p50: rank(0.50),
            p95: rank(0.95),
            max: samples.last().copied().unwrap_or_default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ProbeReport {
    pub(crate) round_trip: Summary,
    pub(crate) save: Summary,
    pub(crate) upload_bytes_per_second: f64,
    pub(crate) download_bytes_per_second: f64,
    pub(crate) small_files_per_second: f64,
}

pub(crate) struct Verdict {
    pub(crate) passed: bool,
    pub(crate) line: Message,
}

impl ProbeReport {
    /// How long the first copy of the reference repository would take: its
    /// bytes at the upload rate, plus a file's own cost for each of its files.
    pub(crate) fn first_sync_estimate(&self) -> Duration {
        let seconds = REFERENCE_REPOSITORY_BYTES / self.upload_bytes_per_second
            + REFERENCE_REPOSITORY_FILES / self.small_files_per_second;
        Duration::try_from_secs_f64(seconds).unwrap_or(Duration::MAX)
    }

    pub(crate) fn verdicts(&self) -> [Verdict; 3] {
        let first_sync = self.first_sync_estimate();
        [
            Verdict {
                passed: self.round_trip.p95 < MAX_ROUND_TRIP_P95,
                line: tr_message!(
                    "Round trip: p50 {p50}, p95 {p95}, max {max} (p95 must stay under {format_duration})",
                    p50 = format_duration(self.round_trip.p50),
                    p95 = format_duration(self.round_trip.p95),
                    max = format_duration(self.round_trip.max),
                    format_duration = format_duration(MAX_ROUND_TRIP_P95)
                ),
            },
            Verdict {
                passed: self.save.p95 < MAX_SAVE_P95,
                line: tr_message!(
                    "A saved file written there: p50 {p50}, p95 {p95} (p95 must stay under {format_duration})",
                    p50 = format_duration(self.save.p50),
                    p95 = format_duration(self.save.p95),
                    format_duration = format_duration(MAX_SAVE_P95)
                ),
            },
            Verdict {
                passed: first_sync < MAX_FIRST_SYNC,
                line: tr_message!(
                    "First copy of 200 MB in 5,000 files: about {first_sync} (must stay under {format_duration})",
                    first_sync = format_duration(first_sync),
                    format_duration = format_duration(MAX_FIRST_SYNC)
                ),
            },
        ]
    }

    pub(crate) fn render(&self, host: &str) -> Message {
        let verdicts = self.verdicts();
        let mut lines = vec![tr_message!("Connection to {host}", host)];
        for verdict in &verdicts {
            let outcome = if verdict.passed {
                mark("PASS")
            } else {
                mark("FAIL")
            };
            lines.push(Message::new(
                format!("{outcome}  {}", verdict.line),
                format!("{}  {:#}", translate(outcome), verdict.line),
            ));
        }
        lines.push(tr_message!(
            "Upload {upload} MB/s, download {download} MB/s, {files} small files written per second",
            upload = format_args!("{:.1}", self.upload_bytes_per_second / 1_000_000.0),
            download = format_args!("{:.1}", self.download_bytes_per_second / 1_000_000.0),
            files = format_args!("{:.0}", self.small_files_per_second)
        ));
        let go = verdicts.iter().all(|verdict| verdict.passed);
        lines.push(Message::from(if go {
            mark("Verdict: GO")
        } else {
            mark("Verdict: NO-GO")
        }));
        Message::separated(lines, "\n")
    }
}

fn format_duration(duration: Duration) -> Message {
    if duration < Duration::from_secs(1) {
        format!("{} ms", duration.as_millis()).into()
    } else if duration < Duration::from_secs(60) {
        format!("{:.1} s", duration.as_secs_f64()).into()
    } else if duration == Duration::MAX {
        mark("forever").into()
    } else {
        let seconds = duration.as_secs();
        tr_message!(
            "{minutes} min {seconds} s",
            minutes = seconds / 60,
            seconds = seconds % 60
        )
    }
}

pub(crate) async fn run_probe(send: SendProbe<'_>, now: Clock<'_>) -> Result<ProbeReport> {
    let round_trip = one_at_a_time(send, now, LATENCY_ROUNDS, &probe(0, 0, false)).await?;
    let save = one_at_a_time(send, now, SAVE_ROUNDS, &probe(SMALL_FILE_BYTES, 0, true)).await?;
    let upload = in_flight(
        send,
        now,
        UPLOAD_BYTES / LARGE_CHUNK_BYTES,
        LARGE_WINDOW,
        &probe(LARGE_CHUNK_BYTES, 0, false),
    )
    .await?;
    let download = in_flight(
        send,
        now,
        DOWNLOAD_BYTES / LARGE_CHUNK_BYTES,
        LARGE_WINDOW,
        &probe(0, LARGE_CHUNK_BYTES, false),
    )
    .await?;
    let small_files = in_flight(
        send,
        now,
        SMALL_FILES,
        SMALL_WINDOW,
        &probe(SMALL_FILE_BYTES, 0, true),
    )
    .await?;
    Ok(ProbeReport {
        round_trip: Summary::of(round_trip),
        save: Summary::of(save),
        upload_bytes_per_second: per_second(UPLOAD_BYTES as f64, upload),
        download_bytes_per_second: per_second(DOWNLOAD_BYTES as f64, download),
        small_files_per_second: per_second(SMALL_FILES as f64, small_files),
    })
}

fn probe(payload_bytes: usize, reply_bytes: usize, write_to_disk: bool) -> Probe {
    Probe {
        payload_bytes,
        reply_bytes,
        write_to_disk,
    }
}

/// A clock too coarse to see the work must not turn into a division by zero.
fn per_second(amount: f64, elapsed: Duration) -> f64 {
    amount / elapsed.as_secs_f64().max(1e-6)
}

async fn one_at_a_time(
    send: SendProbe<'_>,
    now: Clock<'_>,
    rounds: usize,
    probe: &Probe,
) -> Result<Vec<Duration>> {
    let mut samples = Vec::with_capacity(rounds);
    for _ in 0..rounds {
        let start = now();
        send(probe.clone()).await?;
        samples.push(now().saturating_duration_since(start));
    }
    Ok(samples)
}

async fn in_flight(
    send: SendProbe<'_>,
    now: Clock<'_>,
    count: usize,
    window: usize,
    probe: &Probe,
) -> Result<Duration> {
    let start = now();
    let mut pending = FuturesUnordered::new();
    let mut sent = 0;
    while sent < count || !pending.is_empty() {
        while sent < count && pending.len() < window {
            pending.push(send(probe.clone()));
            sent += 1;
        }
        if let Some(result) = pending.next().await {
            result?;
        }
    }
    Ok(now().saturating_duration_since(start))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt as _;
    use std::{
        cell::RefCell,
        sync::{Arc, Mutex},
        task::Poll,
    };

    /// Lets the other requests in flight run before this one finishes.
    async fn yield_once() {
        let mut yielded = false;
        futures::future::poll_fn(move |cx| {
            if yielded {
                Poll::Ready(())
            } else {
                yielded = true;
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        })
        .await
    }

    fn millis(values: &[u64]) -> Vec<Duration> {
        values.iter().copied().map(Duration::from_millis).collect()
    }

    #[test]
    fn percentiles_are_values_that_were_seen() {
        let summary = Summary::of(millis(&[50, 10, 40, 20, 30, 60, 70, 80, 90, 100]));
        assert_eq!(summary.p50, Duration::from_millis(50));
        assert_eq!(summary.p95, Duration::from_millis(100));
        assert_eq!(summary.max, Duration::from_millis(100));
    }

    #[test]
    fn one_sample_is_every_percentile_and_none_is_zero() {
        let one = Summary::of(millis(&[7]));
        assert_eq!(
            (one.p50, one.p95, one.max),
            (millis(&[7])[0], millis(&[7])[0], millis(&[7])[0])
        );
        assert_eq!(Summary::of(Vec::new()), Summary::default());
    }

    fn report(round_trip_p95: u64, save_p95: u64, upload: f64, files: f64) -> ProbeReport {
        ProbeReport {
            round_trip: Summary {
                p95: Duration::from_millis(round_trip_p95),
                ..Summary::default()
            },
            save: Summary {
                p95: Duration::from_millis(save_p95),
                ..Summary::default()
            },
            upload_bytes_per_second: upload,
            download_bytes_per_second: upload,
            small_files_per_second: files,
        }
    }

    #[test]
    fn the_first_copy_counts_bytes_and_files() {
        // 200 MB at 2 MB/s is 100 s, 5,000 files at 100 a second is 50 s.
        let estimate = report(0, 0, 2_000_000.0, 100.0).first_sync_estimate();
        assert_eq!(estimate, Duration::from_secs(150));
    }

    #[test]
    fn each_threshold_fails_at_its_limit() {
        let passing = report(299, 999, 2_000_000.0, 100.0);
        assert!(passing.verdicts().iter().all(|verdict| verdict.passed));
        assert!(passing.render("B").ends_with("Verdict: GO"));

        let at_limits = report(300, 1000, 2_000_000.0 / 3.0, 100.0 / 3.0);
        let passed: Vec<bool> = at_limits.verdicts().iter().map(|v| v.passed).collect();
        assert_eq!(passed, vec![false, false, false]);
        assert!(at_limits.render("B").ends_with("Verdict: NO-GO"));
    }

    #[test]
    fn a_dead_link_is_reported_as_never_finishing() {
        let report = report(0, 0, 0.0, 0.0);
        assert_eq!(report.first_sync_estimate(), Duration::MAX);
        assert!(report.render("B").contains("about forever"));
    }

    #[test]
    fn the_probe_sends_every_measurement_and_keeps_its_windows() {
        let sent = Arc::new(Mutex::new(Vec::<Probe>::new()));
        let send = {
            let sent = sent.clone();
            move |probe: Probe| -> BoxFuture<'static, Result<()>> {
                sent.lock().unwrap().push(probe);
                async { Ok(()) }.boxed()
            }
        };
        let start = Instant::now();
        let ticks = RefCell::new(0u64);
        let now = || {
            *ticks.borrow_mut() += 1;
            start + Duration::from_millis(*ticks.borrow())
        };
        let report = futures::executor::block_on(run_probe(&send, &now)).unwrap();

        let sent = sent.lock().unwrap();
        let count = |payload: usize, reply: usize, disk: bool| {
            sent.iter()
                .filter(|probe| **probe == super::probe(payload, reply, disk))
                .count()
        };
        assert_eq!(count(0, 0, false), LATENCY_ROUNDS);
        assert_eq!(count(SMALL_FILE_BYTES, 0, true), SAVE_ROUNDS + SMALL_FILES);
        assert_eq!(
            count(LARGE_CHUNK_BYTES, 0, false),
            UPLOAD_BYTES / LARGE_CHUNK_BYTES
        );
        assert_eq!(
            count(0, LARGE_CHUNK_BYTES, false),
            DOWNLOAD_BYTES / LARGE_CHUNK_BYTES
        );
        assert_eq!(report.round_trip.p95, Duration::from_millis(1));
    }

    #[test]
    fn a_failed_request_ends_the_measurement() {
        let send = |_probe: Probe| -> BoxFuture<'static, Result<()>> {
            async { Err(anyhow::anyhow!("connection lost")) }.boxed()
        };
        let now = Instant::now;
        let error = futures::executor::block_on(run_probe(&send, &now)).unwrap_err();
        assert_eq!(error.to_string(), "connection lost");
    }

    #[test]
    fn never_more_than_a_window_is_in_flight() {
        let in_flight_now = Arc::new(Mutex::new((0usize, 0usize)));
        let send = {
            let in_flight_now = in_flight_now.clone();
            move |_probe: Probe| -> BoxFuture<'static, Result<()>> {
                {
                    let mut counts = in_flight_now.lock().unwrap();
                    counts.0 += 1;
                    counts.1 = counts.1.max(counts.0);
                }
                let in_flight_now = in_flight_now.clone();
                async move {
                    yield_once().await;
                    in_flight_now.lock().unwrap().0 -= 1;
                    Ok(())
                }
                .boxed()
            }
        };
        let now = Instant::now;
        futures::executor::block_on(in_flight(&send, &now, 100, 4, &probe(1, 0, false))).unwrap();
        assert_eq!(in_flight_now.lock().unwrap().1, 4);
    }
}
