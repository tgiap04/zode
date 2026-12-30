//! What became of the changes devices asked for, by the name each device gave
//! them, so that one whose answer was lost is answered again and never carried
//! out again.

use std::{
    collections::{HashMap, VecDeque},
    hash::{DefaultHasher, Hash as _, Hasher as _},
    pin::pin,
};

use futures::{
    FutureExt as _,
    channel::oneshot,
    future::{Either, Shared, ready, select},
};
use remote_relay_protocol::{MAX_OPERATION_LEN, WorkspaceChange, error_code, workspace_error};

use crate::file_browse::BrowseError;

/// The most finished changes remembered for one device. A device asks about
/// the one it lost the answer to, and has one at a time in a repository.
pub(crate) const MAX_REMEMBERED_WRITES: usize = 64;

/// What a change came to: the version of the file it saved, if it saved one.
pub(crate) type WriteOutcome = Result<Option<String>, BrowseError>;

enum Write {
    Running {
        outcome: Shared<oneshot::Receiver<WriteOutcome>>,
        /// Taken when the write is asked to stop. Dropping it, with the ledger,
        /// stops the write too: nobody could ask it to any more.
        stop: Option<oneshot::Sender<()>>,
    },
    Finished(WriteOutcome),
}

struct Remembered {
    operation: String,
    /// Tells a change that is sent again from another one under its name.
    asked: u64,
    /// The repository it changes, or the folder that is in none.
    place: String,
    write: Write,
}

/// One device's changes, oldest first. Kept by device on the host, so a
/// session that ends takes nothing with it.
#[derive(Default)]
pub(crate) struct DeviceWrites(VecDeque<Remembered>);

/// Every device's changes. Bounded by the number of paired devices, since only
/// a paired one has a session.
#[derive(Default)]
pub(crate) struct WriteLedger(HashMap<String, DeviceWrites>);

/// What to do with a change that arrived.
pub(crate) enum Admission {
    /// Carry it out.
    Start(Started),
    /// It was asked for before.
    AlreadyAsked,
}

/// A write that may start.
pub(crate) struct Started {
    finished: oneshot::Sender<WriteOutcome>,
    stopped: oneshot::Receiver<()>,
}

impl Started {
    /// Lets `making` make the change until it is asked to stop or `deadline`
    /// is over, and notes down what it came to. Dropping `making` ends it.
    pub(crate) async fn carry_out(
        self,
        making: impl Future<Output = WriteOutcome>,
        deadline: impl Future<Output = ()>,
    ) {
        let Self { finished, stopped } = self;
        let (stopped, deadline) = (pin!(stopped), pin!(deadline));
        // Over once it is asked to stop, or once nobody could ask it to.
        let over = select(stopped, deadline);
        // Looked at first, so that nothing more of the change is done after.
        let outcome = match select(over, pin!(making)).await {
            Either::Left(_) => Err(given_up()),
            Either::Right((outcome, _)) => outcome,
        };
        if let Err(error) = &outcome {
            log::info!("a change for a device was not made: {}", error.code);
        }
        // Nobody may be waiting; the ledger reads it then.
        finished.send(outcome).ok();
    }
}

fn fingerprint(root: &str, change: &WorkspaceChange) -> u64 {
    let mut hasher = DefaultHasher::new();
    (root, change).hash(&mut hasher);
    hasher.finish()
}

impl DeviceWrites {
    fn find(&self, operation: &str) -> Option<&Remembered> {
        self.0.iter().find(|write| write.operation == operation)
    }

    /// Notes down those that are done, so that they no longer count as running.
    fn settle(&mut self) {
        for remembered in &mut self.0 {
            let Write::Running { outcome, .. } = &remembered.write else {
                continue;
            };
            if let Some(outcome) = outcome.clone().now_or_never() {
                remembered.write = Write::Finished(outcome.unwrap_or_else(|_| Err(given_up())));
            }
        }
    }
}

impl Remembered {
    fn is_running(&self) -> bool {
        matches!(self.write, Write::Running { .. })
    }

    fn stop(&mut self) {
        if let Write::Running { stop, .. } = &mut self.write
            && let Some(stop) = stop.take()
        {
            // It may have ended by itself.
            stop.send(()).ok();
        }
    }
}

fn given_up() -> BrowseError {
    BrowseError::new(
        workspace_error::UNCONFIRMED,
        "the change was given up partway",
    )
}

impl WriteLedger {
    /// Lets `change` start unless the device named it before, or has another
    /// one running in the same place. A change that has no place, its folder
    /// not being open here, is refused and nothing of it is kept; one that is
    /// sent again is answered even so.
    pub(crate) fn admit(
        &mut self,
        device: &str,
        operation: &str,
        place: Result<String, BrowseError>,
        root: &str,
        change: &WorkspaceChange,
    ) -> Result<Admission, BrowseError> {
        if operation.is_empty() || operation.len() > MAX_OPERATION_LEN {
            return Err(BrowseError::new(
                error_code::MALFORMED,
                "a change has a name of its own",
            ));
        }
        let writes = self.0.entry(device.to_string()).or_default();
        writes.settle();
        let asked = fingerprint(root, change);
        if let Some(known) = writes.find(operation) {
            return if known.asked == asked {
                Ok(Admission::AlreadyAsked)
            } else {
                Err(BrowseError::new(
                    error_code::MALFORMED,
                    "that name was given to another change",
                ))
            };
        }
        let place = place?;
        if writes
            .0
            .iter()
            .any(|write| write.is_running() && write.place == place)
        {
            return Err(BrowseError::new(
                workspace_error::BUSY,
                "the last change is still being made",
            ));
        }
        // One that is running is never forgotten: it could not be stopped any
        // more. There is at most one to a repository that is open here.
        while writes.0.len() >= MAX_REMEMBERED_WRITES
            && let Some(oldest) = writes.0.iter().position(|write| !write.is_running())
        {
            writes.0.remove(oldest);
        }
        let (finished, outcome) = oneshot::channel();
        let (stop, stopped) = oneshot::channel();
        writes.0.push_back(Remembered {
            operation: operation.to_string(),
            asked,
            place,
            write: Write::Running {
                outcome: outcome.shared(),
                stop: Some(stop),
            },
        });
        Ok(Admission::Start(Started { finished, stopped }))
    }

    /// Asks every change still running to stop. What was asked for is still
    /// remembered, so one that has yet to stop keeps the next out of its place.
    pub(crate) fn stop_all(&mut self) {
        self.0
            .values_mut()
            .flat_map(|writes| writes.0.iter_mut())
            .for_each(Remembered::stop);
    }

    /// Asks the change the device named to stop, if it is still running.
    pub(crate) fn stop(&mut self, device: &str, operation: &str) {
        if let Some(writes) = self.0.get_mut(device) {
            writes
                .0
                .iter_mut()
                .filter(|write| write.operation == operation)
                .for_each(Remembered::stop);
        }
    }

    /// Ends what the devices `forgotten` picks still have running, and forgets
    /// the rest of what they asked for.
    pub(crate) fn forget(&mut self, forgotten: impl Fn(&str) -> bool) {
        self.0.retain(|device, writes| {
            let is_kept = !forgotten(device);
            if !is_kept {
                writes.0.iter_mut().for_each(Remembered::stop);
            }
            is_kept
        });
    }

    /// What the change the device named came to, once it is done. `None` if the
    /// device named none like it that is remembered.
    pub(crate) fn outcome(
        &self,
        device: &str,
        operation: &str,
    ) -> Option<impl Future<Output = WriteOutcome> + 'static> {
        let remembered = self.0.get(device)?.find(operation)?;
        Some(match &remembered.write {
            Write::Finished(outcome) => Either::Left(ready(outcome.clone())),
            Write::Running { outcome, .. } => Either::Right(
                outcome
                    .clone()
                    .map(|outcome| outcome.unwrap_or_else(|_| Err(given_up()))),
            ),
        })
    }
}

#[cfg(test)]
#[path = "workspace_writes_tests.rs"]
mod tests;
