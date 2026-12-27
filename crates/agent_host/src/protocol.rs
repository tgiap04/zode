//! What travels over the socket: a kind byte, a length, and that many bytes.
//! Terminal output goes as it is; everything else is JSON.

use std::{
    collections::HashMap,
    io::{Read, Write},
    path::PathBuf,
};

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

pub(crate) const VERSION: u32 = 1;

/// Above the largest replay and any plausible paste. A length past it means
/// the two sides have lost step.
const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Size {
    pub columns: u16,
    pub rows: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Launch {
    /// Empty for a terminal that runs the user's own shell, which the pty then
    /// starts the way any terminal does.
    pub program: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub working_directory: Option<PathBuf>,
    pub size: Size,
    /// Whether the arguments still need quoting for a Windows command line.
    pub escape_args: bool,
    /// What a list of running agents calls it.
    pub label: String,
    /// The caller's own record of the agent, handed back as it is.
    pub note: String,
}

/// An agent or a terminal the host is running.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hosted {
    pub id: String,
    pub label: String,
    pub working_directory: Option<PathBuf>,
    pub pid: u32,
    /// Whether some tab is showing it.
    pub attached: bool,
    /// Whether it was told to end and has not yet.
    pub ending: bool,
    pub note: String,
    /// The process group in the foreground of a terminal, where it is known.
    #[serde(default)]
    pub foreground: Option<u32>,
}

/// The requests about terminals came later without a new [`VERSION`]: an older
/// host closes the connection on one, and goes on with its agents. A new version
/// would have hidden those from every newer Zode, and had their sessions started
/// a second time. For the same reason `List` is of agents only: an older Zode
/// takes all it is given for agents.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum Request {
    Start {
        id: String,
        launch: Launch,
    },
    Attach {
        id: String,
        size: Size,
    },
    List,
    Kill {
        id: String,
    },
    SetNote {
        id: String,
        note: String,
    },
    StartTerminal {
        id: String,
        launch: Launch,
    },
    AttachTerminal {
        id: String,
    },
    ListTerminals,
    /// Adds to what is replayed of a terminal, without writing to its program.
    Record {
        id: String,
        bytes: Vec<u8>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Reply {
    Attached(Hosted),
    List(Vec<Hosted>),
    Done,
    /// The host runs no such agent, which a caller answers by starting one.
    Unknown,
    Failed(String),
    /// A terminal some tab shows, which is not to be taken from it.
    InUse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Kind {
    Request = 1,
    Reply = 2,
    Input = 3,
    Resize = 4,
    Kill = 5,
    Detach = 6,
    Replay = 7,
    Output = 8,
    Exited = 9,
    Foreground = 10,
}

impl Kind {
    fn from_byte(byte: u8) -> Option<Self> {
        [
            Self::Request,
            Self::Reply,
            Self::Input,
            Self::Resize,
            Self::Kill,
            Self::Detach,
            Self::Replay,
            Self::Output,
            Self::Exited,
            Self::Foreground,
        ]
        .into_iter()
        .find(|kind| *kind as u8 == byte)
    }
}

pub(crate) fn write_frame(to: &mut impl Write, kind: Kind, payload: &[u8]) -> Result<()> {
    ensure!(payload.len() <= MAX_FRAME_BYTES, "a frame is too large");
    let mut head = [0u8; 5];
    head[0] = kind as u8;
    head[1..].copy_from_slice(&u32::try_from(payload.len())?.to_le_bytes());
    to.write_all(&head)?;
    to.write_all(payload)?;
    to.flush()?;
    Ok(())
}

pub(crate) fn write_json(to: &mut impl Write, kind: Kind, value: &impl Serialize) -> Result<()> {
    write_frame(to, kind, &serde_json::to_vec(value)?)
}

/// The next frame, or `None` when the other side has closed between two.
pub(crate) fn read_frame(from: &mut impl Read) -> Result<Option<(Kind, Vec<u8>)>> {
    let mut head = [0u8; 5];
    let mut filled = 0;
    while filled < head.len() {
        match from.read(&mut head[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => bail!("the connection closed inside a frame"),
            Ok(read) => filled += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error.into()),
        }
    }
    let kind = Kind::from_byte(head[0]).with_context(|| format!("unknown frame {}", head[0]))?;
    let length = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
    ensure!(length <= MAX_FRAME_BYTES, "a frame claims {length} bytes");
    let mut payload = vec![0u8; length];
    from.read_exact(&mut payload)?;
    Ok(Some((kind, payload)))
}

pub(crate) fn expect_json<T: DeserializeOwned>(from: &mut impl Read, kind: Kind) -> Result<T> {
    let (found, payload) = read_frame(from)?.context("the connection was closed")?;
    ensure!(found == kind, "expected {kind:?}, got {found:?}");
    Ok(serde_json::from_slice(&payload)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn frames_survive_the_trip_and_nonsense_does_not_pass() {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, Kind::Output, b"\x1b[31mred").unwrap();
        write_frame(&mut bytes, Kind::Detach, b"").unwrap();
        let mut reader = Cursor::new(bytes.clone());
        assert_eq!(
            read_frame(&mut reader).unwrap(),
            Some((Kind::Output, b"\x1b[31mred".to_vec()))
        );
        assert_eq!(
            read_frame(&mut reader).unwrap(),
            Some((Kind::Detach, vec![]))
        );
        assert_eq!(read_frame(&mut reader).unwrap(), None);

        assert!(
            read_frame(&mut Cursor::new(&bytes[..7])).is_err(),
            "cut short"
        );
        assert!(read_frame(&mut Cursor::new([99, 0, 0, 0, 0])).is_err());
        assert!(
            read_frame(&mut Cursor::new([8, 255, 255, 255, 255])).is_err(),
            "an absurd length is refused before anything is allocated"
        );
    }
}
