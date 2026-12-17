//! The host's side of `terminal_open` and `agent_open`: how often a device may
//! ask, and handing the request to [`project_open`] off the host's update.

use std::{
    cell::Cell,
    collections::VecDeque,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{Context, WeakEntity};

use super::{Hosting, MAX_QUEUED_REPLY_BYTES, RequestSlot};
use crate::{
    file_browse,
    project_open::{self, OpenRequest},
    remote_host::RemoteHost,
};

/// The most opens one device may start in [`OPEN_WINDOW`], across all of its
/// sessions. Each is a shell or an agent on this machine that the person at it
/// did not start.
pub(crate) const MAX_OPENS_PER_WINDOW: usize = 10;
/// The rolling window [`MAX_OPENS_PER_WINDOW`] is counted over.
pub(crate) const OPEN_WINDOW: Duration = Duration::from_secs(60);

/// One device's opens: when it started those still inside [`OPEN_WINDOW`],
/// oldest first, and how many are still running. Kept by device id on the
/// host, so it outlives the device's sessions.
#[derive(Default)]
pub(crate) struct OpenStarts(VecDeque<Instant>, Rc<Cell<usize>>);

/// One running open, counted for its device until the open is done: held by
/// the opening itself, not by the session or the answer, so neither a device
/// hanging up nor an answer running out of time frees the slot early. An open
/// that stalls therefore keeps its device from starting another until it
/// ends, which is the bound on what a device can leave running: one each.
pub(crate) struct RunningOpen(Rc<Cell<usize>>);

impl Drop for RunningOpen {
    fn drop(&mut self) {
        self.0.set(self.0.get().saturating_sub(1));
    }
}

impl OpenStarts {
    fn forget_before(&mut self, now: Instant) {
        while self
            .0
            .front()
            .is_some_and(|started| now.saturating_duration_since(*started) >= OPEN_WINDOW)
        {
            self.0.pop_front();
        }
    }

    fn running(&self) -> bool {
        self.1.get() > 0
    }

    /// Lets an open start at `now` unless one is already running for the
    /// device, `busy` says not to, or the window is full; a refused open is
    /// not counted.
    fn admit(&mut self, now: Instant, busy: bool) -> Option<RunningOpen> {
        self.forget_before(now);
        if busy || self.running() || self.0.len() >= MAX_OPENS_PER_WINDOW {
            return None;
        }
        self.0.push_back(now);
        self.1.set(self.1.get() + 1);
        Some(RunningOpen(self.1.clone()))
    }
}

impl Hosting {
    /// Opens what the device asked for in the folder it named, or refuses.
    /// Only error codes are logged: a folder's path is the user's business.
    pub(super) fn serve_open(
        &mut self,
        session_id: u32,
        request_id: u32,
        request: OpenRequest,
        cx: &mut Context<RemoteHost>,
    ) {
        let now = Self::now(cx);
        let Some(session) = self.sessions.get(&session_id) else {
            return;
        };
        let device_id = session.peer_device_id.clone();
        let device_name = session.peer_name.clone();
        // An open can be done before its answer is queued; one let in then
        // would replace that answer's task, and the answer would never go out.
        let answer_pending = self
            .sessions
            .values()
            .any(|other| other.peer_device_id == device_id && other.opening.is_some());
        let busy = answer_pending || session.outbound.bytes >= MAX_QUEUED_REPLY_BYTES;
        self.open_starts.retain(|_, starts| {
            starts.forget_before(now);
            !starts.0.is_empty() || starts.running()
        });
        let Some(running) = self
            .open_starts
            .entry(device_id)
            .or_default()
            .admit(now, busy)
        else {
            log::debug!("an open for a device was refused: rate_limited");
            self.queue_control(session_id, Self::rate_limited(request_id), cx);
            return;
        };
        // Started here, not in the session's task, so it happens even if the
        // session goes before that task first runs.
        #[cfg(test)]
        let gate = self.open_gate.clone();
        #[cfg(not(test))]
        let gate = None;
        let opening = project_open::open(
            request_id,
            request,
            device_name,
            self.agents.clone(),
            gate,
            Box::new(running),
            cx,
        );
        let task = cx.spawn(async move |this: WeakEntity<RemoteHost>, cx| {
            let deadline = cx
                .background_executor()
                .timer(file_browse::REQUEST_DEADLINE);
            let reply = file_browse::answer_within(deadline, opening).await;
            if let Err(error) = &reply {
                log::info!("an open for a device was refused: {}", error.code);
            }
            this.update(cx, |host, cx| {
                host.finish_session_request(session_id, RequestSlot::Open, request_id, reply, cx);
            })
            .ok();
        });
        if let Some(session) = self.sessions.get_mut(&session_id) {
            session.opening = Some(task);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_starts_while_one_is_being_opened_and_a_refusal_does_not_count() {
        let now = Instant::now();
        let mut starts = OpenStarts::default();
        for _ in 0..50 {
            assert!(starts.admit(now, true).is_none());
        }
        assert!(starts.0.is_empty());
        let running = starts.admit(now, false).expect("one may start");
        assert!(starts.admit(now, false).is_none(), "one is running");
        drop(running);
        assert!(starts.admit(now, false).is_some(), "it is done");
    }

    #[test]
    fn ten_opens_a_minute_counted_over_a_rolling_window() {
        let start = Instant::now();
        let mut starts = OpenStarts::default();
        for second in 0..MAX_OPENS_PER_WINDOW as u64 {
            assert!(
                starts
                    .admit(start + Duration::from_secs(second), false)
                    .is_some(),
                "open {second}"
            );
        }
        let last = start + Duration::from_secs(MAX_OPENS_PER_WINDOW as u64 - 1);
        assert!(
            starts.admit(last, false).is_none(),
            "the eleventh in the minute"
        );
        assert!(
            starts
                .admit(start + OPEN_WINDOW - Duration::from_millis(1), false)
                .is_none(),
            "the first has not left the window yet"
        );
        assert!(
            starts.admit(start + OPEN_WINDOW, false).is_some(),
            "the first has left the window, so there is room for one"
        );
        assert!(starts.admit(start + OPEN_WINDOW, false).is_none());
        assert_eq!(starts.0.len(), MAX_OPENS_PER_WINDOW);
    }
}
