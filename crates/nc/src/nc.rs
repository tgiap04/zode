use anyhow::Result;
use std::io::{ErrorKind, Read, Write};

/// The main function for when Zode is running in netcat mode on Windows.
///
/// smol has no async stdio here, so two threads copy blocking reads instead.
#[cfg(windows)]
pub fn main(socket: &str) -> Result<()> {
    let (socket_read, socket_write) = net::UnixStream::connect(socket)?.into_split();
    bridge(
        std::io::stdin(),
        std::io::stdout(),
        socket_read,
        socket_write,
    )
}

/// Copies `input` to the socket and the socket's answers to `output` until
/// either side closes. The first side to close ends the bridge: a client that
/// hung up has nobody left to answer, and a server that went away has nothing
/// left to say.
pub fn bridge(
    input: impl Read + Send + 'static,
    output: impl Write + Send + 'static,
    socket_read: impl Read + Send + 'static,
    socket_write: impl Write + Send + 'static,
) -> Result<()> {
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let to_socket = done_tx.clone();
    std::thread::Builder::new()
        .name("nc-input".into())
        .spawn(move || to_socket.send(pump(input, socket_write)).ok())?;
    std::thread::Builder::new()
        .name("nc-output".into())
        .spawn(move || done_tx.send(pump(socket_read, output)).ok())?;
    Ok(done_rx.recv()??)
}

/// Copies everything `from` gives to `to`, flushing after every read so a
/// line reaches the other side as soon as it arrives.
fn pump(mut from: impl Read, mut to: impl Write) -> std::io::Result<()> {
    let mut buf = [0u8; 8192];
    loop {
        let read = match from.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(read) => read,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        to.write_all(&buf[..read])?;
        to.flush()?;
    }
}

/// The main function for when Zode is running in netcat mode
#[cfg(not(windows))]
pub fn main(socket: &str) -> Result<()> {
    use futures::{AsyncReadExt as _, AsyncWriteExt as _, FutureExt as _, io::BufReader, select};
    use net::async_net::UnixStream;
    use smol::{Unblock, io::AsyncBufReadExt};

    smol::block_on(async {
        let socket_stream = UnixStream::connect(socket).await?;
        let (socket_read, mut socket_write) = socket_stream.split();
        let mut socket_reader = BufReader::new(socket_read);

        let mut stdout = Unblock::new(std::io::stdout());
        let stdin = Unblock::new(std::io::stdin());
        let mut stdin_reader = BufReader::new(stdin);

        let mut socket_line = Vec::new();
        let mut stdin_line = Vec::new();

        loop {
            select! {
                bytes_read = socket_reader.read_until(b'\n', &mut socket_line).fuse() => {
                    if bytes_read? == 0 {
                        break
                    }
                    stdout.write_all(&socket_line).await?;
                    stdout.flush().await?;
                    socket_line.clear();
                }
                bytes_read = stdin_reader.read_until(b'\n', &mut stdin_line).fuse() => {
                    if bytes_read? == 0 {
                        break
                    }
                    socket_write.write_all(&stdin_line).await?;
                    socket_write.flush().await?;
                    stdin_line.clear();
                }
            }
        }

        anyhow::Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Arc, Mutex};

    /// What the bridge wrote to its client.
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Gives its bytes, then blocks until the test drops the sender, like a
    /// client that sent a request and is waiting for the answer.
    struct OpenInput {
        bytes: Option<Vec<u8>>,
        hold: Receiver<()>,
    }

    impl Read for OpenInput {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if let Some(bytes) = self.bytes.take() {
                buf[..bytes.len()].copy_from_slice(&bytes);
                return Ok(bytes.len());
            }
            self.hold.recv().ok();
            Ok(0)
        }
    }

    /// A server that answers the first request it gets, then hangs up.
    struct EchoServerWrite(Sender<Vec<u8>>);
    struct EchoServerRead {
        requests: Receiver<Vec<u8>>,
        answered: bool,
    }

    impl Write for EchoServerWrite {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.send(buf.to_vec()).ok();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Read for EchoServerRead {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.answered {
                return Ok(0);
            }
            self.answered = true;
            let answer = [b"pong:".as_slice(), &self.requests.recv().unwrap()].concat();
            buf[..answer.len()].copy_from_slice(&answer);
            Ok(answer.len())
        }
    }

    #[test]
    fn carries_a_request_to_the_server_and_its_answer_back() {
        let (requests_tx, requests) = channel();
        let (_hold_open, hold) = channel();
        let output = Captured::default();

        bridge(
            OpenInput {
                bytes: Some(b"ping\n".to_vec()),
                hold,
            },
            output.clone(),
            EchoServerRead {
                requests,
                answered: false,
            },
            EchoServerWrite(requests_tx),
        )
        .unwrap();

        assert_eq!(output.0.lock().unwrap().as_slice(), b"pong:ping\n");
    }

    #[test]
    fn ends_when_the_client_hangs_up_though_the_server_stays_open() {
        let (_server_stays_open, never_answered) = channel::<Vec<u8>>();
        let (requests_tx, _requests) = channel();

        bridge(
            Cursor::new(Vec::new()),
            Captured::default(),
            EchoServerRead {
                requests: never_answered,
                answered: false,
            },
            EchoServerWrite(requests_tx),
        )
        .unwrap();
    }

    /// The real socket, on the platform whose bridge is new.
    #[cfg(windows)]
    #[test]
    fn carries_lines_over_a_real_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.sock");
        let listener = net::UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let (mut read, mut write) = stream.into_split();
            let mut buf = [0u8; 64];
            let len = read.read(&mut buf).unwrap();
            write.write_all(&buf[..len].to_ascii_uppercase()).unwrap();
        });
        let (socket_read, socket_write) = net::UnixStream::connect(&path).unwrap().into_split();
        let (_hold_open, hold) = channel();
        let output = Captured::default();

        bridge(
            OpenInput {
                bytes: Some(b"{\"id\":1}\n".to_vec()),
                hold,
            },
            output.clone(),
            socket_read,
            socket_write,
        )
        .unwrap();
        server.join().unwrap();

        assert_eq!(output.0.lock().unwrap().as_slice(), b"{\"ID\":1}\n");
    }
}
