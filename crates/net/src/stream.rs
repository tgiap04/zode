use std::{
    io::{Read, Result, Write},
    os::windows::io::{AsSocket, BorrowedSocket},
    path::Path,
    sync::Arc,
};

use async_io::IoSafe;
use windows::Win32::Networking::WinSock::connect;

use crate::{
    socket::UnixSocket,
    util::{init, map_ret, sockaddr_un},
};

pub struct UnixStream(Arc<UnixSocket>);

unsafe impl IoSafe for UnixStream {}

impl UnixStream {
    pub fn new(socket: UnixSocket) -> Self {
        Self(Arc::new(socket))
    }

    pub fn connect<P: AsRef<Path>>(path: P) -> Result<Self> {
        init();
        unsafe {
            let inner = UnixSocket::new()?;
            let (addr, len) = sockaddr_un(path)?;

            map_ret(connect(
                inner.as_raw(),
                &addr as *const _ as *const _,
                len as i32,
            ))?;
            Ok(Self(Arc::new(inner)))
        }
    }

    pub fn into_split(self) -> (OwnedReadHalf, OwnedWriteHalf) {
        let inner = self.0;
        (OwnedReadHalf(inner.clone()), OwnedWriteHalf(inner))
    }
}

impl Read for UnixStream {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.0.recv(buf)
    }
}

impl Write for UnixStream {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        self.0.send(buf)
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

impl AsSocket for UnixStream {
    fn as_socket(&self) -> BorrowedSocket<'_> {
        unsafe { BorrowedSocket::borrow_raw(self.0.as_raw().0 as _) }
    }
}

pub struct OwnedReadHalf(Arc<UnixSocket>);

impl Read for OwnedReadHalf {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        // Never wrapped in `Async`, unlike `UnixStream`, so the socket blocks.
        self.0.recv_blocking(buf)
    }
}

pub struct OwnedWriteHalf(Arc<UnixSocket>);

impl Write for OwnedWriteHalf {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        self.0.send(buf)
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        sync::mpsc,
        time::Duration,
    };

    use crate::{UnixListener, UnixStream};

    /// The lost wake-up needs the peer to close just as a read is posted, which
    /// one connection in a few hundred manages.
    #[test]
    fn a_blocked_read_half_sees_every_hang_up() {
        let dir = tempfile::tempdir().unwrap();
        for connection in 0..3000 {
            let path = dir.path().join(format!("{connection}.sock"));
            let listener = UnixListener::bind(&path).unwrap();
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 8];
                let len = stream.read(&mut request).unwrap();
                stream.write_all(&request[..len]).unwrap();
            });
            let (mut reader, mut writer) = UnixStream::connect(&path).unwrap().into_split();
            let sender = std::thread::spawn(move || writer.write_all(b"ping").map(|()| writer));
            let (ended_tx, ended) = mpsc::channel();
            std::thread::spawn(move || {
                let mut answer = Vec::new();
                let result = reader.read_to_end(&mut answer).map(|_| answer);
                ended_tx.send(result).ok();
            });

            let answer = ended
                .recv_timeout(Duration::from_secs(10))
                .unwrap_or_else(|_| panic!("connection {connection}: the read never ended"));
            assert_eq!(answer.unwrap(), b"ping", "connection {connection}");
            sender.join().unwrap().unwrap();
            server.join().unwrap();
        }
    }
}
