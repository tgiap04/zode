//! The host's side of the workspace channel: the stream a device asks over
//! about the changes, files and pull request of an open folder.
//!
//! Requests that only look are answered within the session that asked, and end
//! with it. A change is carried out in a task of its own, held by nobody, so a
//! device that drops off halfway does not leave half a commit; what it came to
//! is kept in the ledger for when it asks again. It ends when it is done, when
//! the device says to stop it, when the device is forgotten, when remote
//! control stops here, or at a deadline.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{Context, Task, WeakEntity};
use remote_relay_protocol::{
    Control, DecodedRequest, IdentifiedReply, InnerFrame, MAX_INNER_PAYLOAD_LEN,
    WORKSPACE_CHANNEL_ID, WorkspaceMessageReader, WorkspaceReply, WorkspaceRequest,
    decode_workspace_request, encode_workspace_message, error_code, workspace_error,
};

use super::{Bulk, Hosting, MAX_REPLY_BYTES, error_control};
use crate::{
    file_browse::{self, BrowseError},
    remote_host::RemoteHost,
    workspace_service,
    workspace_writes::{Admission, WriteOutcome},
};

/// How long a change may take: a hook that runs a whole test suite, or a large
/// push. Past it something waits for an answer nobody is there to give.
pub(crate) const WRITE_DEADLINE: Duration = Duration::from_secs(10 * 60);

/// One device's channel, at most one to a session.
pub(super) struct WorkspaceChannel {
    pub(super) stream_id: u32,
    reader: WorkspaceMessageReader,
}

fn error_reply(error: BrowseError) -> WorkspaceReply {
    WorkspaceReply::Error {
        code: error.code.to_string(),
        message: error.message,
    }
}

fn outcome_reply(outcome: WriteOutcome) -> WorkspaceReply {
    match outcome {
        Ok(version) => WorkspaceReply::Done { version },
        Err(error) => error_reply(error),
    }
}

/// `replies` to the request `id` as the bytes of the channel, or one error in
/// place of an answer that is more than a device is sent.
fn encode(id: u32, replies: Vec<WorkspaceReply>) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut problem = None;
    for reply in replies {
        match encode_workspace_message(&IdentifiedReply { id, reply }) {
            Ok(message) => bytes.extend(message),
            Err(error) => {
                log::warn!("an answer for a device could not be sent: {error}");
                problem = Some(BrowseError::internal("the answer could not be sent"));
            }
        }
    }
    if bytes.len() > MAX_REPLY_BYTES {
        problem = Some(BrowseError::new(
            error_code::TOO_LARGE,
            "that is too large to send",
        ));
    }
    match problem {
        None => bytes,
        Some(error) => {
            let reply = error_reply(error);
            // One short error always fits.
            encode_workspace_message(&IdentifiedReply { id, reply }).unwrap_or_default()
        }
    }
}

impl Hosting {
    /// Opens the channel on `stream_id`, in place of the one the session had.
    pub(super) fn open_workspace(
        &mut self,
        session_id: u32,
        stream_id: u32,
        cx: &mut Context<RemoteHost>,
    ) {
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return;
        };
        if session.streams.contains_key(&stream_id) || session.stream_is_taken(stream_id) {
            self.queue_control(
                session_id,
                error_control(error_code::MALFORMED, "that stream is already in use"),
                cx,
            );
            return;
        }
        session.workspace = Some(WorkspaceChannel {
            stream_id,
            reader: WorkspaceMessageReader::default(),
        });
        self.note_activity(session_id, cx);
        // The channel has no screen, so it has no size.
        let attached = Control::TerminalAttached {
            terminal_id: WORKSPACE_CHANNEL_ID.to_string(),
            stream_id,
            columns: 0,
            rows: 0,
        };
        self.queue_control(session_id, attached, cx);
    }

    /// Ends what the devices `forgotten` picks still have being changed here.
    pub(crate) fn forget_workspace_writes(&mut self, forgotten: impl Fn(&str) -> bool) {
        self.workspace_writes.forget(forgotten);
    }

    pub(super) fn close_workspace(&mut self, session_id: u32) {
        if let Some(session) = self.sessions.get_mut(&session_id) {
            session.workspace = None;
        }
    }

    /// Takes `frame` if it is on the session's channel.
    pub(super) fn on_workspace_data(
        &mut self,
        session_id: u32,
        frame: &InnerFrame,
        cx: &mut Context<RemoteHost>,
    ) -> bool {
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return false;
        };
        let Some(channel) = session
            .workspace
            .as_mut()
            .filter(|channel| channel.stream_id == frame.stream_id)
        else {
            return false;
        };
        if frame.payload.is_empty() {
            session.workspace = None;
            return true;
        }
        let requests = channel.reader.read(&frame.payload).and_then(|messages| {
            messages
                .iter()
                .map(|message| decode_workspace_request(message))
                .collect::<Result<Vec<_>, _>>()
        });
        let requests = match requests {
            Ok(requests) => requests,
            Err(error) => {
                log::debug!("a device's workspace channel is closed: {error}");
                session.workspace = None;
                let closed = Control::TerminalClosed {
                    terminal_id: WORKSPACE_CHANNEL_ID.to_string(),
                    exit_code: None,
                };
                self.queue_control(session_id, closed, cx);
                return true;
            }
        };
        if !requests.is_empty() {
            self.note_activity(session_id, cx);
        }
        let stream_id = frame.stream_id;
        for request in requests {
            match request {
                DecodedRequest::Known(known) => {
                    self.serve_workspace(session_id, stream_id, known.id, known.request, cx);
                }
                DecodedRequest::Unknown { id } => {
                    let error = BrowseError::new(
                        workspace_error::UNSUPPORTED,
                        "this Zode does not serve that request",
                    );
                    self.reply_workspace(session_id, stream_id, id, vec![error_reply(error)], cx);
                }
                DecodedRequest::Malformed { id } => {
                    let error = BrowseError::new(
                        error_code::MALFORMED,
                        "that request does not say what it must",
                    );
                    self.reply_workspace(session_id, stream_id, id, vec![error_reply(error)], cx);
                }
            }
        }
        true
    }

    fn serve_workspace(
        &mut self,
        session_id: u32,
        stream_id: u32,
        id: u32,
        request: WorkspaceRequest,
        cx: &mut Context<RemoteHost>,
    ) {
        let Some(files) = self.files.clone() else {
            return;
        };
        let Some(session) = self.sessions.get(&session_id) else {
            return;
        };
        let device_id = session.peer_device_id.clone();
        let device_name = session.peer_name.clone();
        if !session.has_room_for_a_request() {
            let error = BrowseError::new(
                error_code::RATE_LIMITED,
                "too many requests are waiting; ask again when they are answered",
            );
            self.reply_workspace(session_id, stream_id, id, vec![error_reply(error)], cx);
            return;
        }
        let answer: Task<Vec<WorkspaceReply>> = match request {
            WorkspaceRequest::Write {
                operation,
                root,
                change,
            } => {
                let place = workspace_service::place_of(&files, &root, cx);
                match self
                    .workspace_writes
                    .admit(&device_id, &operation, place, &root, &change)
                {
                    Ok(Admission::AlreadyAsked) => {}
                    Ok(Admission::Start(started)) => cx
                        .spawn(async move |_, cx| {
                            let deadline = cx.background_executor().timer(WRITE_DEADLINE);
                            let making = workspace_service::carry_out(
                                &files,
                                &root,
                                change,
                                &device_name,
                                cx,
                            );
                            started.carry_out(making, deadline).await;
                        })
                        .detach(),
                    Err(error) => {
                        log::info!("a change for a device was refused: {}", error.code);
                        let reply = vec![error_reply(error)];
                        self.reply_workspace(session_id, stream_id, id, reply, cx);
                        return;
                    }
                }
                self.await_outcome(&device_id, &operation, cx)
            }
            WorkspaceRequest::Outcome { operation } => {
                self.await_outcome(&device_id, &operation, cx)
            }
            WorkspaceRequest::Cancel { operation } => {
                self.workspace_writes.stop(&device_id, &operation);
                self.await_outcome(&device_id, &operation, cx)
            }
            request => {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |since| since.as_secs() as i64);
                cx.spawn(async move |_, cx| {
                    let deadline = cx
                        .background_executor()
                        .timer(file_browse::REQUEST_DEADLINE);
                    let looking = workspace_service::look(&files, request, now, cx);
                    file_browse::answer_within(deadline, looking)
                        .await
                        .unwrap_or_else(|error| vec![error_reply(error)])
                })
            }
        };
        let ticket = self.next_file_ticket;
        self.next_file_ticket += 1;
        let task = cx.spawn(async move |this: WeakEntity<RemoteHost>, cx| {
            let replies = answer.await;
            this.update(cx, |host, cx| {
                host.finish_workspace_request(session_id, ticket, stream_id, id, replies, cx);
            })
            .ok();
        });
        if let Some(session) = self.sessions.get_mut(&session_id) {
            session.file_tasks.insert(ticket, task);
        }
    }

    /// Waits for as long as the change takes: a hook may run for minutes, and
    /// what a device is told of a change is what it came to.
    fn await_outcome(
        &self,
        device_id: &str,
        operation: &str,
        cx: &mut Context<RemoteHost>,
    ) -> Task<Vec<WorkspaceReply>> {
        match self.workspace_writes.outcome(device_id, operation) {
            Some(outcome) => cx.spawn(async move |_, _| vec![outcome_reply(outcome.await)]),
            None => Task::ready(vec![error_reply(BrowseError::new(
                error_code::NOT_FOUND,
                "this Zode knows of no such change",
            ))]),
        }
    }

    pub(crate) fn finish_workspace_request(
        &mut self,
        session_id: u32,
        ticket: u64,
        stream_id: u32,
        id: u32,
        replies: Vec<WorkspaceReply>,
        cx: &mut Context<RemoteHost>,
    ) {
        let was_waiting = self
            .sessions
            .get_mut(&session_id)
            .is_some_and(|session| session.file_tasks.remove(&ticket).is_some());
        if was_waiting {
            self.reply_workspace(session_id, stream_id, id, replies, cx);
        }
    }

    /// Queues `replies` on the channel, unless it is not the one that asked any
    /// more.
    fn reply_workspace(
        &mut self,
        session_id: u32,
        stream_id: u32,
        id: u32,
        replies: Vec<WorkspaceReply>,
        cx: &mut Context<RemoteHost>,
    ) {
        let Some(session) = self.sessions.get_mut(&session_id).filter(|session| {
            session
                .workspace
                .as_ref()
                .is_some_and(|channel| channel.stream_id == stream_id)
        }) else {
            return;
        };
        for chunk in encode(id, replies).chunks(MAX_INNER_PAYLOAD_LEN) {
            session.outbound.enqueue_bulk(Bulk::Data {
                stream_id,
                bytes: chunk.to_vec(),
            });
        }
        if session.outbound.bytes >= super::MAX_QUEUED_REPLY_BYTES + super::REFUSAL_ALLOWANCE_BYTES
        {
            log::warn!("ending session {session_id}: it asks for more than it reads");
            self.end_session(session_id, cx);
            return;
        }
        self.flush(session_id, cx);
    }
}
