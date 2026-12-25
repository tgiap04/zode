//! The lines of Codex's app-server, none of which is held past a limit: a
//! program that never ends its line would otherwise fill the memory until the
//! deadline.

use std::io::{Error, ErrorKind};

use futures::{AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, io::BufReader};

/// Far more than a reply or a notice takes.
const LINE_LIMIT: usize = 1024 * 1024;

pub(crate) struct Lines<Output>(BufReader<Output>);

impl<Output: AsyncRead + Unpin> Lines<Output> {
    pub(crate) fn new(output: Output) -> Self {
        Self(BufReader::new(output))
    }

    /// The next line without its end, `None` once the output is closed.
    pub(crate) async fn next(&mut self) -> std::io::Result<Option<String>> {
        let mut line = Vec::new();
        (&mut self.0)
            .take(LINE_LIMIT as u64 + 1)
            .read_until(b'\n', &mut line)
            .await?;
        if line.is_empty() {
            return Ok(None);
        }
        if line.len() > LINE_LIMIT {
            return Err(Error::new(ErrorKind::InvalidData, "a line is too long"));
        }
        while matches!(line.last(), Some(b'\n' | b'\r')) {
            line.pop();
        }
        String::from_utf8(line)
            .map(Some)
            .map_err(|_| Error::new(ErrorKind::InvalidData, "a line is not text"))
    }
}
