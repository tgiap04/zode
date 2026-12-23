//! Runs an installed Chromium-family browser headless and drives its pages.
//!
//! Every position and size a [`Page`] takes or reports is in the page's own CSS
//! pixels, measured in its viewport. With a zoom of `z` that viewport is `z`
//! times narrower than the size given to [`Page::resize`], so a caller divides
//! what it measured in its tab by `z`.

mod browser;
mod clipboard;
mod connection;
mod input;
mod page;
mod page_events;
mod process;
mod site_data;

use std::fmt;
use std::path::PathBuf;

pub use browser::Browser;
pub use input::{KeyInput, Modifiers, MouseButton, MouseInput, MouseKind, WheelInput};
pub use page::Page;
pub use process::{Launch, data_directories_of_snaps, data_directory_for, find_browser};

pub struct PageOptions {
    pub url: String,
    /// In CSS pixels.
    pub size: (u32, u32),
    pub scale: f64,
    pub user_agent: Option<String>,
    /// Run in every new document, before the page's own.
    pub scripts: Vec<String>,
    /// Downloads are first saved here under their id. The browser has one such
    /// folder for all its pages: the last page made sets it.
    pub downloads: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Area {
    Visible,
    /// The page from its top, no further down than `max_height`.
    WholePage {
        max_height: u32,
    },
    Rectangle {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SameSite {
    Lax,
    Strict,
    None,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub http_only: bool,
    pub secure: bool,
    /// Seconds since 1970; `None` for a session cookie.
    pub expires: Option<i64>,
    pub same_site: Option<SameSite>,
}

impl fmt::Debug for Cookie {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Cookie")
            .field("name", &self.name)
            .field("domain", &self.domain)
            .field("path", &self.path)
            .field("http_only", &self.http_only)
            .field("secure", &self.secure)
            .field("expires", &self.expires)
            .field("same_site", &self.same_site)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq)]
pub struct Frame {
    pub jpeg: Vec<u8>,
    /// In the picture's own pixels.
    pub width: u32,
    pub height: u32,
}

impl fmt::Debug for Frame {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Frame({}x{}, {} bytes)",
            self.width,
            self.height,
            self.jpeg.len()
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogKind {
    Alert,
    Confirm,
    Prompt,
    BeforeUnload,
}

/// The page waits for [`Page::answer_dialog`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dialog {
    /// The origin of the frame that asks.
    pub url: String,
    pub kind: DialogKind,
    pub message: String,
    pub default_text: String,
}

/// A file field the page's user opened, answered by [`Page::choose_files`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChooser {
    pub multiple: bool,
    pub(crate) node: i64,
    /// A later document may count its fields from the same numbers.
    pub(crate) document: String,
    /// The session the field's number is of, and takes the files on.
    pub(crate) session: String,
    /// The frame the field is in and, when that is not the page's own, what it
    /// showed.
    pub(crate) frame: String,
    pub(crate) frame_document: Option<String>,
}

#[cfg(any(test, feature = "test-support"))]
impl FileChooser {
    /// A field of no page, for a test of what is done with one that asked.
    pub fn of_no_page(multiple: bool) -> Self {
        Self {
            multiple,
            node: 0,
            document: String::new(),
            session: String::new(),
            frame: String::new(),
            frame_document: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectOption {
    pub label: String,
    pub disabled: bool,
    pub group: Option<String>,
}

/// A `<select>` the user opened, answered by [`Page::choose_option`].
#[derive(Clone, Debug, PartialEq)]
pub struct SelectMenu {
    pub options: Vec<SelectOption>,
    pub selected: Option<usize>,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PageSignal {
    /// Only the newest frame waits while the receiver is behind.
    Frame(Frame),
    Title(String),
    Url(String),
    LoadStarted,
    LoadFinished,
    /// What the main frame posted with `window.ipc.postMessage`, at most 256 KB.
    Message {
        text: String,
        origin: String,
    },
    WindowRequested(String),
    Dialog(Dialog),
    FileChooserOpened(FileChooser),
    SelectOpened(SelectMenu),
    /// The CSS cursor of what is under the mouse.
    Cursor(String),
    DownloadStarted {
        id: String,
        suggested_name: String,
    },
    DownloadFinished {
        id: String,
        /// `None` when the download failed.
        file: Option<PathBuf>,
    },
    /// The page closed itself while it was still saving: it takes no more input,
    /// its downloads go on, and [`PageSignal::Closed`] follows them.
    Closing,
    /// The page closed itself. Nothing follows.
    Closed,
    /// The page crashed, or its browser ended. Nothing follows.
    Gone,
}
