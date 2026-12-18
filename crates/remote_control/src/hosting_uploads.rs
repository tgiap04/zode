//! The host's side of `file_upload`: starting an upload for a session, handing
//! it its frames, making the finished file durable off the main thread, and
//! giving up uploads that went quiet.

use std::{collections::HashSet, path::PathBuf, time::Instant};

use gpui::{AppContext as _, Context, Task, WeakEntity};
use remote_relay_protocol::{Control, InnerFrame};

use super::Hosting;
use crate::{
    file_upload::{FinishedUpload, UploadData, UploadRequest},
    remote_host::RemoteHost,
};

/// A finished upload being written through to the disk. Until its device is
/// answered it still counts as in flight: a sweep leaves its folder and the cap
/// counts what it declared.
pub(super) struct SyncingUpload {
    dir: PathBuf,
    declared: u64,
    _task: Task<()>,
}

impl Hosting {
    /// Starts receiving a file the device is about to send, or refuses it. A
    /// refused upload's stream is still read to its end, and dropped.
    pub(super) fn begin_upload(
        &mut self,
        session_id: u32,
        request: UploadRequest,
        cx: &mut Context<RemoteHost>,
    ) {
        let now = Self::now(cx);
        let (live, reserved) = self.upload_reservations();
        let store = &mut self.upload_store;
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return;
        };
        let stream_in_use = session.streams.contains_key(&request.stream_id)
            || session
                .ide
                .as_ref()
                .is_some_and(|ide| ide.stream_id == request.stream_id);
        let refusal = session
            .uploads
            .begin(now, request, stream_in_use, |name, size| {
                store.open(now, name, size, &live, reserved)
            });
        if let Some(refusal) = refusal {
            self.queue_control(session_id, refusal, cx);
        }
    }

    /// Hands a data frame to the session's uploads. `false` if its stream is
    /// not an upload.
    pub(super) fn on_upload_data(
        &mut self,
        session_id: u32,
        frame: &InnerFrame,
        now: Instant,
        cx: &mut Context<RemoteHost>,
    ) -> bool {
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return false;
        };
        match session
            .uploads
            .on_data(now, frame.stream_id, &frame.payload)
        {
            UploadData::NotAnUpload => return false,
            UploadData::Taken(reply) => {
                session.last_activity = now;
                if let Some(reply) = reply {
                    self.queue_control(session_id, reply, cx);
                }
            }
            UploadData::Ended(finished) => {
                session.last_activity = now;
                self.complete_upload(session_id, finished, cx);
            }
        }
        true
    }

    /// Writes the file through to the disk off the main thread, then tells the
    /// device. Ending the session drops the work and, unless it already got
    /// that far, the file.
    fn complete_upload(
        &mut self,
        session_id: u32,
        finished: FinishedUpload,
        cx: &mut Context<RemoteHost>,
    ) {
        let ticket = self.next_file_ticket;
        self.next_file_ticket += 1;
        let dir = finished.dir().to_path_buf();
        let declared = finished.declared();
        let task = cx.spawn(async move |this: WeakEntity<RemoteHost>, cx| {
            let reply = cx
                .background_spawn(async move { finished.complete() })
                .await;
            this.update(cx, |host, cx| {
                host.finish_upload(session_id, ticket, reply, cx);
            })
            .ok();
        });
        if let Some(session) = self.sessions.get_mut(&session_id) {
            session.upload_syncs.insert(
                ticket,
                SyncingUpload {
                    dir,
                    declared,
                    _task: task,
                },
            );
        }
    }

    /// Tells the device where its upload is, if the session that sent it is
    /// still the one that did.
    pub(crate) fn finish_upload(
        &mut self,
        session_id: u32,
        ticket: u64,
        reply: Control,
        cx: &mut Context<RemoteHost>,
    ) {
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return;
        };
        if session.upload_syncs.remove(&ticket).is_some() {
            self.queue_control(session_id, reply, cx);
        }
    }

    /// Gives up the uploads that have gone without data too long.
    pub(super) fn expire_uploads(&mut self, now: Instant, cx: &mut Context<RemoteHost>) {
        let expired: Vec<(u32, Vec<Control>)> = self
            .sessions
            .iter_mut()
            .map(|(session_id, session)| (*session_id, session.uploads.expire(now)))
            .filter(|(_, refusals)| !refusals.is_empty())
            .collect();
        for (session_id, refusals) in expired {
            for refusal in refusals {
                self.queue_control(session_id, refusal, cx);
            }
        }
    }

    /// The folders of the uploads any session of this host has not been
    /// answered for yet, and the bytes they declared.
    fn upload_reservations(&self) -> (HashSet<PathBuf>, u64) {
        let mut live = HashSet::new();
        let mut reserved = 0u64;
        for session in self.sessions.values() {
            let syncing = session
                .upload_syncs
                .values()
                .map(|syncing| (syncing.dir.as_path(), syncing.declared));
            for (dir, size) in session.uploads.reservations().chain(syncing) {
                live.insert(dir.to_path_buf());
                reserved = reserved.saturating_add(size);
            }
        }
        (live, reserved)
    }
}
