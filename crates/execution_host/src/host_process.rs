//! A process on the other machine, reached as a pair of byte streams: what a
//! language server or debug adapter needs, without a terminal in between.

use i18n::mark;
use std::{
    collections::HashMap,
    io,
    pin::Pin,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    task::{Context as TaskContext, Poll},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result};
use futures::{
    AsyncWrite, Stream, StreamExt as _, TryStreamExt as _,
    channel::{mpsc, oneshot},
    stream::IntoAsyncRead,
};
use gpui::{AsyncApp, Context, Entity, Task};
use parking_lot::Mutex;
use rpc::{AnyProtoClient, TypedEnvelope};

/// How much output of one stream may wait to be read. The other machine
/// cannot be told to slow down, so a reader that falls this far behind is cut
/// off, and the process stopped, rather than letting memory grow with it.
const MAX_QUEUED_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

/// How many ids a session has to itself, far more than it will ever use.
const IDS_PER_SESSION: u64 = 1 << 32;

/// Where a new session starts numbering its processes. The other machine
/// queues what it says while nothing is connected, so a late message about a
/// process of a session that ended reaches the next one; a process there with
/// the same id would be taken for the old one. No two sessions of this app, or
/// of its runs, therefore share an id: each takes its own block, the first
/// seeded from the clock.
fn first_id_of_a_new_session() -> u64 {
    static NEXT: LazyLock<AtomicU64> = LazyLock::new(|| {
        let nanoseconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|elapsed| u64::try_from(elapsed.as_nanos()).ok())
            .unwrap_or_default();
        AtomicU64::new(nanoseconds)
    });
    NEXT.fetch_add(IDS_PER_SESSION, Ordering::Relaxed)
}

type Chunks = Pin<Box<dyn Stream<Item = io::Result<Vec<u8>>> + Send>>;
type Output = IntoAsyncRead<Chunks>;

/// The sending end of one output stream, counting what is queued in it.
struct Queue {
    sender: mpsc::UnboundedSender<io::Result<Vec<u8>>>,
    queued: Arc<AtomicUsize>,
}

impl Queue {
    fn new() -> (Self, Output) {
        let (sender, receiver) = mpsc::unbounded();
        let queued = Arc::new(AtomicUsize::new(0));
        let counted = queued.clone();
        let chunks: Chunks = Box::pin(receiver.map(move |chunk: io::Result<Vec<u8>>| {
            if let Ok(chunk) = &chunk {
                counted.fetch_sub(chunk.len(), Ordering::Relaxed);
            }
            chunk
        }));
        (Self { sender, queued }, chunks.into_async_read())
    }

    /// Whether `data` fits; when it does not, nothing is queued.
    fn push(&self, data: Vec<u8>) -> bool {
        if self.queued.load(Ordering::Relaxed) + data.len() > MAX_QUEUED_OUTPUT_BYTES {
            return false;
        }
        self.queued.fetch_add(data.len(), Ordering::Relaxed);
        self.sender.unbounded_send(Ok(data)).ok();
        true
    }
}

struct Running {
    stdout: Queue,
    stderr: Queue,
    exited: Option<oneshot::Sender<Option<i32>>>,
}

type RunningTable = Arc<Mutex<HashMap<u64, Running>>>;

/// The processes one session started on the other machine.
pub struct HostProcesses {
    client: AnyProtoClient,
    next_id: u64,
    /// Shared with the guards of processes still being started, which may be
    /// dropped at any moment, even while this entity is being updated.
    running: RunningTable,
}

pub struct HostProcess {
    pub stdin: HostStdin,
    pub stdout: Output,
    pub stderr: Output,
    /// The exit code, once the process is gone; `None` when it had none.
    pub exited: oneshot::Receiver<Option<i32>>,
}

impl HostProcesses {
    pub fn new(client: AnyProtoClient, cx: &mut Context<Self>) -> Self {
        Self::starting_at(client, first_id_of_a_new_session(), cx)
    }

    fn starting_at(client: AnyProtoClient, first_id: u64, cx: &mut Context<Self>) -> Self {
        client.add_entity_message_handler(Self::handle_output);
        client.add_entity_message_handler(Self::handle_exited);
        client.subscribe_to_entity(proto::REMOTE_SERVER_PROJECT_ID, &cx.entity());
        Self {
            client,
            next_id: first_id,
            running: RunningTable::default(),
        }
    }

    pub fn spawn(
        &mut self,
        command: String,
        args: Vec<String>,
        env: HashMap<String, String>,
        cwd: Option<String>,
        cx: &mut Context<Self>,
    ) -> Task<Result<HostProcess>> {
        let client = self.client.clone();
        self.open(
            move |process_id| {
                client.request(proto::SpawnHostProcess {
                    project_id: proto::REMOTE_SERVER_PROJECT_ID,
                    process_id,
                    command,
                    args,
                    env: env.into_iter().collect(),
                    cwd: cwd.unwrap_or_default(),
                })
            },
            cx,
        )
    }

    /// A connection to `port` on the other machine's loopback, as streams.
    pub fn connect_port(&mut self, port: u16, cx: &mut Context<Self>) -> Task<Result<HostProcess>> {
        let client = self.client.clone();
        self.open(
            move |process_id| {
                client.request(proto::ConnectHostPort {
                    project_id: proto::REMOTE_SERVER_PROJECT_ID,
                    process_id,
                    port: u32::from(port),
                })
            },
            cx,
        )
    }

    fn open<F>(
        &mut self,
        request: impl FnOnce(u64) -> F,
        cx: &mut Context<Self>,
    ) -> Task<Result<HostProcess>>
    where
        F: std::future::Future<Output = Result<proto::Ack>> + 'static,
    {
        let process_id = self.next_id;
        self.next_id += 1;
        let (stdout, stdout_rx) = Queue::new();
        let (stderr, stderr_rx) = Queue::new();
        let (exited, exited_rx) = oneshot::channel();
        self.running.lock().insert(
            process_id,
            Running {
                stdout,
                stderr,
                exited: Some(exited),
            },
        );
        // Made before the request is sent, so that dropping the task at any
        // point afterwards stops whatever the other machine started.
        let opening = Opening {
            stdin: Some(HostStdin {
                client: self.client.clone(),
                process_id,
                closed: false,
            }),
            running: self.running.clone(),
        };
        let request = request(process_id);
        cx.spawn(async move |_, _| {
            request.await?;
            Ok(HostProcess {
                stdin: opening.finish()?,
                stdout: stdout_rx,
                stderr: stderr_rx,
                exited: exited_rx,
            })
        })
    }

    async fn handle_output(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::HostProcessOutput>,
        cx: AsyncApp,
    ) -> Result<()> {
        let message = envelope.payload;
        let process_id = message.process_id;
        let (running, client) =
            this.read_with(&cx, |this, _| (this.running.clone(), this.client.clone()));
        let overflowed = {
            let mut running = running.lock();
            let Some(process) = running.get(&process_id) else {
                return Ok(());
            };
            let queue = if message.stderr {
                &process.stderr
            } else {
                &process.stdout
            };
            if queue.push(message.data) {
                return Ok(());
            }
            // Dropping the entry ends both streams; the one that overflowed
            // says why.
            let mut process = running.remove(&process_id);
            if let Some(process) = process.as_mut() {
                let queue = if message.stderr {
                    &process.stderr
                } else {
                    &process.stdout
                };
                queue
                    .sender
                    .unbounded_send(Err(io::Error::other("the output was not read fast enough")))
                    .ok();
                if let Some(exited) = process.exited.take() {
                    exited.send(None).ok();
                }
            }
            process.is_some()
        };
        if overflowed {
            log::warn!(
                "process {process_id} on the other machine wrote faster than it was read; stopping it"
            );
            client
                .send(proto::KillHostProcess {
                    project_id: proto::REMOTE_SERVER_PROJECT_ID,
                    process_id,
                })
                .ok();
        }
        Ok(())
    }

    async fn handle_exited(
        this: Entity<Self>,
        envelope: TypedEnvelope<proto::HostProcessExited>,
        cx: AsyncApp,
    ) -> Result<()> {
        let message = envelope.payload;
        let running = this.read_with(&cx, |this, _| this.running.clone());
        // Dropping the senders ends both output streams.
        let process = running.lock().remove(&message.process_id);
        if let Some(mut process) = process
            && let Some(exited) = process.exited.take()
        {
            exited.send(message.code).ok();
        }
        Ok(())
    }
}

/// A process being started. Dropped before it is known to have started, which
/// is when its task is cancelled or its request fails, it stops the process
/// there, which may already have begun, and forgets it here.
struct Opening {
    stdin: Option<HostStdin>,
    running: RunningTable,
}

impl Opening {
    fn finish(mut self) -> Result<HostStdin> {
        self.stdin
            .take()
            .context(mark("the process was already handed over"))
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        if let Some(stdin) = &self.stdin {
            self.running.lock().remove(&stdin.process_id);
        }
    }
}

/// The process's standard input. Dropping it stops the process, unless the
/// input was closed first: closing says the process may finish on its own, and
/// a connection told so may still have an answer to send.
pub struct HostStdin {
    client: AnyProtoClient,
    process_id: u64,
    closed: bool,
}

impl HostStdin {
    fn send(&self, data: Vec<u8>, close: bool) -> io::Result<()> {
        self.client
            .send(proto::HostProcessInput {
                project_id: proto::REMOTE_SERVER_PROJECT_ID,
                process_id: self.process_id,
                data,
                close,
            })
            .map_err(|error| io::Error::new(io::ErrorKind::BrokenPipe, error.to_string()))
    }
}

impl AsyncWrite for HostStdin {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut TaskContext<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        Poll::Ready(self.send(buffer.to_vec(), false).map(|()| buffer.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(mut self: Pin<&mut Self>, _cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        if self.closed {
            return Poll::Ready(Ok(()));
        }
        self.closed = true;
        Poll::Ready(self.send(Vec::new(), true))
    }
}

impl Drop for HostStdin {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        self.client
            .send(proto::KillHostProcess {
                project_id: proto::REMOTE_SERVER_PROJECT_ID,
                process_id: self.process_id,
            })
            .ok();
    }
}

#[cfg(test)]
#[path = "host_process_tests.rs"]
pub(crate) mod tests;
