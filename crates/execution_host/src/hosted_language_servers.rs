//! Language servers that run on another machine against the copy of the
//! project there, while the editor here talks to them as to any other.
//!
//! The server's messages cross with their file URIs rewritten each way, and a
//! file an answer points at that exists only there is copied here first.

use i18n::{mark, tr_message};
use std::{
    io,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    task::{Context as TaskContext, Poll},
};

use anyhow::{Context as _, Result};
use fs::Fs;
use futures::{
    AsyncRead, AsyncReadExt as _, AsyncWrite, SinkExt as _, TryStreamExt as _,
    channel::{mpsc, oneshot},
};
use gpui::{App, AppContext as _, Task};
use lsp::{LanguageServerBinary, LanguageServerName};
use project::lsp_store::HostedLanguageServerStreams;
use rpc::AnyProtoClient;

use crate::{
    ExecutionHosts, HostProcess, HostStdin, PathMapping, SessionLease,
    lsp_uri_rewrite::{Direction, Frames, HostFileCache, UriRewriter, frame},
};

const READ_CHUNK: usize = 64 * 1024;
/// Messages that may wait for the editor to read them. Past that the output is
/// not read from the other machine, whose queue of it is capped: a language
/// server the editor cannot keep up with is cut off, as one that is read
/// directly would be, instead of piling up here.
const MESSAGES_WAITING: usize = 4;

/// Starts `binary` on `host` for the local worktree at `worktree`, and returns
/// streams that speak in this machine's paths.
pub fn launch_language_server(
    server_name: LanguageServerName,
    worktree: Arc<Path>,
    binary: LanguageServerBinary,
    host: String,
    cx: &mut App,
) -> Task<Result<HostedLanguageServerStreams>> {
    let Some(hosts) = ExecutionHosts::try_global(cx) else {
        return Task::ready(Err(anyhow::anyhow!(mark(
            "running on another machine is not available"
        ))));
    };
    let Some(project) = hosts
        .read(cx)
        .project_for_worktree(&worktree, cx)
        .filter(|project| project.read(cx).is_local())
    else {
        return Task::ready(Err(anyhow::anyhow!(tr_message!(
            "no open project has {worktree} to run {server_name} for",
            worktree = worktree.display(),
            server_name
        ))));
    };
    let session = hosts.update(cx, |hosts, cx| hosts.session(&project, &host, cx));
    cx.spawn(async move |cx| {
        let session = session.await?;
        cx.update(|cx| session.update(cx, |session, cx| session.ensure_synced(cx)))
            .await
            .context(mark("copying the project's files"))?;
        let (mappings, processes, client, cache_root, fs, lease) = cx.update(|cx| {
            session.update(cx, |session, cx| {
                let style = session.path_style(cx);
                let mappings = session
                    .mirrors()
                    .iter()
                    .map(|mirror| {
                        PathMapping::new(
                            mirror.local_root.to_path_buf(),
                            &mirror.remote_root,
                            style,
                        )
                    })
                    .collect::<Vec<_>>();
                let cache_root = paths::temp_dir().join("execution-host-files").join(
                    session
                        .mirrors()
                        .first()
                        .map_or("host", |mirror| mirror.mirror_id.as_str()),
                );
                (
                    mappings,
                    session.processes().clone(),
                    session.client().read(cx).proto_client(),
                    cache_root,
                    project.read(cx).fs().clone(),
                    session.lease(),
                )
            })
        });
        let cwd = mappings
            .iter()
            .find_map(|mapping| mapping.to_remote(&worktree))
            .context(mark("the worktree has no copy there"))?;
        let process = processes
            .update(cx, |processes, cx| {
                processes.spawn(
                    binary.path.to_string_lossy().into_owned(),
                    binary
                        .arguments
                        .iter()
                        .map(|argument| argument.to_string_lossy().into_owned())
                        .collect(),
                    binary.env.clone().unwrap_or_default().into_iter().collect(),
                    Some(cwd),
                    cx,
                )
            })
            .await
            .with_context(|| format!("starting {server_name} on {host}"))?;

        let HostProcess {
            stdin,
            stdout,
            stderr,
            exited,
        } = process;
        log_exit(server_name.clone(), host, exited, cx);
        let rewriter = Arc::new(UriRewriter::new(
            mappings,
            Some(HostFileCache::new(cache_root)),
        ));
        let stdout = rewrite_output(server_name, stdout, rewriter.clone(), client, fs, cx);
        Ok(HostedLanguageServerStreams {
            stdin: Box::new(RewritingStdin {
                inner: stdin,
                frames: Frames::default(),
                rewriter,
                _lease: lease,
            }),
            stdout: Box::new(stdout),
            stderr: Box::new(stderr),
        })
    })
}

/// Says in the log how the server ended: the exit code is otherwise lost, and
/// with it the first thing anyone asks about a server that stopped.
fn log_exit(
    server_name: LanguageServerName,
    host: String,
    exited: oneshot::Receiver<Option<i32>>,
    cx: &gpui::AsyncApp,
) {
    cx.spawn(async move |_| match exited.await {
        Ok(Some(0)) => log::info!("{server_name} on {host} exited"),
        Ok(Some(code)) => log::warn!("{server_name} on {host} exited with code {code}"),
        Ok(None) => log::warn!("{server_name} on {host} ended without an exit code"),
        Err(_) => log::warn!("{server_name} on {host} was cut off from the connection"),
    })
    .detach();
}

/// The server's input: each message rewritten into the other machine's paths.
/// Holding it keeps the session connected.
struct RewritingStdin {
    inner: HostStdin,
    frames: Frames,
    rewriter: Arc<UriRewriter>,
    _lease: SessionLease,
}

impl AsyncWrite for RewritingStdin {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        let bodies = this.frames.push(buffer);
        if let Some(reason) = this.frames.failure() {
            return Poll::Ready(Err(io::Error::new(io::ErrorKind::InvalidData, reason)));
        }
        for body in bodies {
            let framed = frame(&this.rewriter.rewrite_body(&body, Direction::ToHost));
            // The input is sent as a message, which never waits.
            match Pin::new(&mut this.inner).poll_write(cx, &framed) {
                Poll::Ready(Ok(_)) => {}
                Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
                Poll::Pending => return Poll::Pending,
            }
        }
        Poll::Ready(Ok(buffer.len()))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_close(cx)
    }
}

/// The server's output, rewritten into this machine's paths, with every file
/// an answer points at that exists only there copied here before the answer.
fn rewrite_output(
    server_name: LanguageServerName,
    mut output: impl AsyncRead + Unpin + Send + 'static,
    rewriter: Arc<UriRewriter>,
    client: AnyProtoClient,
    fs: Arc<dyn Fs>,
    cx: &gpui::AsyncApp,
) -> impl AsyncRead + Unpin + Send + 'static {
    let (mut messages, rewritten) = mpsc::channel::<io::Result<Vec<u8>>>(MESSAGES_WAITING);
    cx.background_spawn(async move {
        let mut frames = Frames::default();
        let mut buffer = vec![0; READ_CHUNK];
        loop {
            let read = match output.read(&mut buffer).await {
                Ok(0) => {
                    match frames.buffered() {
                        0 => log::info!("{server_name}: its output ended"),
                        partial => log::warn!(
                            "{server_name}: its output ended inside a message, {partial} bytes lost"
                        ),
                    }
                    return;
                }
                Err(error) => {
                    log::warn!("{server_name}: reading its output failed: {error}");
                    return;
                }
                Ok(read) => read,
            };
            let bodies = frames.push(&buffer[..read]);
            for body in bodies {
                let body = rewriter.rewrite_body(&body, Direction::FromHost);
                for (remote, local) in rewriter.take_files_to_fetch() {
                    let fetched = fetch_host_file(&client, fs.as_ref(), &remote, &local).await;
                    if let Err(error) = &fetched {
                        log::warn!("could not copy {remote} from the other machine: {error:#}");
                    }
                    rewriter.finish_fetch(&remote, &local, fetched.is_ok());
                }
                if messages.send(Ok(frame(&body))).await.is_err() {
                    return;
                }
            }
            if let Some(reason) = frames.failure() {
                log::error!("{server_name}: ending its output: {reason}");
                return;
            }
        }
    })
    .detach();
    rewritten.into_async_read()
}

async fn fetch_host_file(
    client: &AnyProtoClient,
    fs: &dyn Fs,
    remote: &str,
    local: &PathBuf,
) -> Result<()> {
    let response = client
        .request(proto::ReadHostFile {
            project_id: proto::REMOTE_SERVER_PROJECT_ID,
            path: remote.to_string(),
        })
        .await?;
    // A copy is something to read, not to edit: the original is over there.
    // An earlier copy is read-only too, so it is made writable to be replaced.
    smol::unblock({
        let local = local.clone();
        move || set_read_only(&local, false)
    })
    .await?;
    fs.write(local, &response.content).await?;
    smol::unblock({
        let local = local.clone();
        move || set_read_only(&local, true)
    })
    .await
}

/// Changes the file's read-only flag; a file that is not on disk -- as in a
/// test's file system -- has none to change.
fn set_read_only(path: &Path, read_only: bool) -> Result<()> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let mut permissions = metadata.permissions();
    // Only ever our own copy under the temp directory, never a file of the user.
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(read_only);
    std::fs::set_permissions(path, permissions)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use fs::RealFs;
    use futures::FutureExt as _;
    use gpui::TestAppContext;
    use proto::EnvelopedMessage as _;

    use super::*;
    use crate::host_process::tests::FakeHost;

    fn file_answer(content: &[u8]) -> futures::future::BoxFuture<'static, Result<proto::Envelope>> {
        let envelope = proto::ReadHostFileResponse {
            content: content.to_vec(),
        }
        .into_envelope(0, None, None);
        futures::future::ready(Ok(envelope)).boxed()
    }

    #[gpui::test]
    async fn a_copied_file_is_read_only_and_replaced_by_a_later_copy(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let host = Arc::new(FakeHost::default());
        let client = host.client();
        let fs = RealFs::new(None, cx.executor());
        let directory = tempfile::tempdir().unwrap();
        let local = directory.path().join("registry").join("lib.rs");

        host.answer(file_answer(b"first"));
        fetch_host_file(&client, &fs, "C:/lib.rs", &local)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&local).unwrap(), b"first");
        assert!(
            std::fs::metadata(&local).unwrap().permissions().readonly(),
            "an edit to the copy would never reach the original"
        );

        host.answer(file_answer(b"second"));
        fetch_host_file(&client, &fs, "C:/lib.rs", &local)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&local).unwrap(), b"second");
    }

    /// A flood of framed messages, counting how many were taken from it.
    struct Flood {
        taken: Arc<std::sync::atomic::AtomicUsize>,
        left: usize,
    }

    impl AsyncRead for Flood {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut TaskContext<'_>,
            buffer: &mut [u8],
        ) -> Poll<io::Result<usize>> {
            if self.left == 0 {
                return Poll::Ready(Ok(0));
            }
            self.left -= 1;
            let message = frame(&vec![b' '; 1000]);
            buffer[..message.len()].copy_from_slice(&message);
            self.taken
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Poll::Ready(Ok(message.len()))
        }
    }

    #[gpui::test]
    async fn output_nobody_reads_does_not_pile_up_here(cx: &mut TestAppContext) {
        let host = Arc::new(FakeHost::default());
        let taken = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let fs = fs::FakeFs::new(cx.executor());
        let mut stream = rewrite_output(
            LanguageServerName("server".into()),
            Flood {
                taken: taken.clone(),
                left: 10_000,
            },
            Arc::new(UriRewriter::new(Vec::new(), None)),
            host.client(),
            fs,
            &cx.to_async(),
        );

        cx.run_until_parked();
        let waiting = taken.load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            waiting < 100,
            "{waiting} messages were taken from a server nobody is listening to"
        );

        let mut header = [0; 16];
        stream.read_exact(&mut header).await.unwrap();
        assert!(header.starts_with(b"Content-Length:"));
    }

    #[gpui::test]
    async fn a_file_that_cannot_be_read_there_leaves_no_copy(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let host = Arc::new(FakeHost::default());
        let client = host.client();
        let fs = RealFs::new(None, cx.executor());
        let directory = tempfile::tempdir().unwrap();
        let local = directory.path().join("lib.rs");

        host.answer_err("no such file");
        assert!(
            fetch_host_file(&client, &fs, "C:/lib.rs", &local)
                .await
                .is_err()
        );
        assert!(!local.exists());
    }
}
