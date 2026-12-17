//! Files a device sends to the host: the bookkeeping that takes each one's
//! frames and refuses an upload that is too large, too many, too slow or not
//! what it said it was. Names are in [`crate::file_upload_name`], the folders
//! on disk in [`crate::file_upload_storage`].
//!
//! Each upload is written as its frames arrive, on the thread that opened them.
//! A frame is at most a few tens of kilobytes going to the system temp folder,
//! and writing in arrival order needs no queue to keep the bytes in order. What
//! is half written belongs to the session: dropping the session's [`Uploads`]
//! deletes it.

use std::{
    collections::HashMap,
    fs::File,
    io::Write as _,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use remote_relay_protocol::{Control, error_code};

use crate::{
    file_upload_name::sanitize_name,
    file_upload_storage::{CreatedUpload, StoreRefusal},
};

/// The most a device may upload in one file.
pub(crate) const MAX_UPLOAD_BYTES: u64 = 20 * 1024 * 1024;

/// Uploads one session may have being received at once.
pub(crate) const MAX_UPLOADS_IN_FLIGHT: usize = 2;

/// How long an upload may go without data before it is given up, so one that
/// never ends does not hold its place and its partial file for the session.
pub(crate) const UPLOAD_IDLE_LIMIT: Duration = Duration::from_secs(60);

/// Streams one session may have open as uploads, counting the refused ones kept
/// only to drop the bytes already on their way. A device that never ends the
/// streams it was refused cannot grow this further; past it, their bytes reach
/// no stream and are dropped all the same.
const MAX_TRACKED_STREAMS: usize = 16;

/// A `file_upload` as the router lets it through: the stream id is one a
/// device may pick, and nothing else has been looked at yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UploadRequest {
    pub request_id: u32,
    pub name: String,
    pub size: u64,
    pub stream_id: u32,
}

/// What became of a data frame.
pub(crate) enum UploadData {
    /// The stream is not an upload; someone else may want the frame.
    NotAnUpload,
    /// The frame was written or dropped, and this is what to tell the device.
    Taken(Option<Control>),
    /// The stream ended with every byte it declared. The file still has to be
    /// made durable before the device is told where it is.
    Ended(FinishedUpload),
}

/// The uploads of one session, by the device's stream id.
#[derive(Default)]
pub(crate) struct Uploads {
    streams: HashMap<u32, Stream>,
}

enum Stream {
    Receiving(Receiving),
    /// Refused, or failed part way. Its bytes are already on the wire and are
    /// dropped until its end.
    Discarding,
}

/// An upload being written. Dropping it before it finished deletes its folder.
struct Receiving {
    request_id: u32,
    declared: u64,
    received: u64,
    last_data: Instant,
    file: Option<File>,
    /// `None` once the upload finished and its folder is the device's to keep.
    dir: Option<PathBuf>,
    path: PathBuf,
}

impl Drop for Receiving {
    fn drop(&mut self) {
        // Closed first: an open file keeps its folder on some systems.
        self.file.take();
        if let Some(dir) = self.dir.take() {
            std::fs::remove_dir_all(dir).ok();
        }
    }
}

/// An upload whose bytes have all arrived. Dropping it deletes the file.
pub(crate) struct FinishedUpload(Receiving);

impl FinishedUpload {
    /// The upload's own folder.
    pub(crate) fn dir(&self) -> &Path {
        self.0.dir.as_deref().unwrap_or(&self.0.path)
    }

    pub(crate) fn declared(&self) -> u64 {
        self.0.declared
    }

    /// Writes the file through to the disk and answers with its path, or with
    /// `internal` and no file when that fails. Blocks for as long as the disk
    /// takes, so it is called off the main thread.
    pub(crate) fn complete(self) -> Control {
        let mut receiving = self.0;
        let request_id = receiving.request_id;
        let synced = receiving
            .file
            .take()
            .map_or(Ok(()), |file| file.sync_all())
            .and_then(|()| receiving.dir.as_deref().map_or(Ok(()), sync_folder));
        if let Err(error) = synced {
            log::warn!("could not finish writing an upload: {error}");
            return refusal(
                request_id,
                error_code::INTERNAL,
                "the host could not store the upload",
            );
        }
        log::info!("a device uploaded a file of {} bytes", receiving.received);
        receiving.dir = None;
        Control::FileUploaded {
            request_id,
            path: receiving.path.to_string_lossy().into_owned(),
        }
    }
}

/// Writes a folder's entries through to the disk, so the file just made in it
/// is still there after a crash. Windows has no such call for a folder.
fn sync_folder(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

fn refusal(request_id: u32, code: &str, message: &str) -> Control {
    log::warn!("refused an upload: {code}");
    Control::Error {
        code: code.to_string(),
        message: message.to_string(),
        request_id: Some(request_id),
    }
}

fn store_failed(request_id: u32) -> Control {
    refusal(
        request_id,
        error_code::INTERNAL,
        "the host could not store the upload",
    )
}

/// Why `received` bytes cannot be an upload that declared `declared`, judged
/// while more may follow.
fn received_problem(declared: u64, received: u64) -> Option<(&'static str, &'static str)> {
    if received > MAX_UPLOAD_BYTES {
        Some((error_code::TOO_LARGE, "the upload is over 20 MiB"))
    } else if received > declared {
        Some((error_code::MALFORMED, "the upload is longer than it said"))
    } else {
        None
    }
}

impl Uploads {
    /// Whether `stream_id` is taken by an upload, received or being dropped.
    pub(crate) fn uses_stream(&self, stream_id: u32) -> bool {
        self.streams.contains_key(&stream_id)
    }

    #[cfg(test)]
    pub(crate) fn tracked_streams(&self) -> usize {
        self.streams.len()
    }

    /// The folder and declared size of each upload being received, which a
    /// sweep must leave and the cap must count.
    pub(crate) fn reservations(&self) -> impl Iterator<Item = (&Path, u64)> {
        self.streams.values().filter_map(|stream| match stream {
            Stream::Receiving(receiving) => receiving
                .dir
                .as_deref()
                .map(|dir| (dir, receiving.declared)),
            Stream::Discarding => None,
        })
    }

    fn in_flight(&self) -> usize {
        self.reservations().count()
    }

    /// As [`Self::begin`], with a store of its own on `root` that knows only
    /// about this session's uploads.
    #[cfg(test)]
    pub(crate) fn begin_in(
        &mut self,
        now: Instant,
        root: &Path,
        request: UploadRequest,
        stream_in_use: bool,
    ) -> Option<Control> {
        let live: std::collections::HashSet<PathBuf> = self
            .reservations()
            .map(|(dir, _)| dir.to_path_buf())
            .collect();
        let reserved = self.reservations().map(|(_, size)| size).sum();
        let mut store = crate::file_upload_storage::UploadStore::new(root.to_path_buf());
        self.begin(now, request, stream_in_use, |name, size| {
            store.open(now, name, size, &live, reserved)
        })
    }

    /// Starts an upload, or refuses it. `stream_in_use` says a terminal or the
    /// project server already has the stream; `open` makes the file once the
    /// request itself is acceptable. `None` when the upload started: the device
    /// hears back once the stream has ended.
    pub(crate) fn begin(
        &mut self,
        now: Instant,
        request: UploadRequest,
        stream_in_use: bool,
        open: impl FnOnce(&str, u64) -> Result<CreatedUpload, StoreRefusal>,
    ) -> Option<Control> {
        let UploadRequest {
            request_id,
            name,
            size,
            stream_id,
        } = request;
        // Whatever arrives on a stream already in use is its owner's, so the
        // refusal leaves the stream alone.
        if stream_in_use || self.uses_stream(stream_id) {
            return Some(refusal(
                request_id,
                error_code::MALFORMED,
                "that stream is already in use",
            ));
        }
        let refused = |code, message| Some(refusal(request_id, code, message));
        let problem = if name.trim().is_empty() {
            refused(error_code::MALFORMED, "an upload has a name")
        } else if size > MAX_UPLOAD_BYTES {
            refused(error_code::TOO_LARGE, "the upload is over 20 MiB")
        } else if self.in_flight() >= MAX_UPLOADS_IN_FLIGHT {
            refused(
                error_code::RATE_LIMITED,
                "two uploads are already being received; send this one when they finish",
            )
        } else {
            None
        };
        if problem.is_some() {
            self.discard(stream_id);
            return problem;
        }
        match open(&sanitize_name(&name), size) {
            Ok(CreatedUpload { dir, path, file }) => {
                let receiving = Receiving {
                    request_id,
                    declared: size,
                    received: 0,
                    last_data: now,
                    file: Some(file),
                    dir: Some(dir),
                    path,
                };
                self.streams.insert(stream_id, Stream::Receiving(receiving));
                None
            }
            Err(refusal) => {
                self.discard(stream_id);
                Some(match refusal {
                    StoreRefusal::Full => self::refusal(
                        request_id,
                        error_code::TOO_LARGE,
                        "the host is holding too many uploads; try again later",
                    ),
                    StoreRefusal::Unavailable => store_failed(request_id),
                })
            }
        }
    }

    fn discard(&mut self, stream_id: u32) {
        if self.streams.len() < MAX_TRACKED_STREAMS {
            self.streams.insert(stream_id, Stream::Discarding);
        }
    }

    /// Gives up the uploads that have had no data for [`UPLOAD_IDLE_LIMIT`]:
    /// their files go, their places are freed, and what still arrives on their
    /// streams is dropped. One refusal each to tell their devices.
    pub(crate) fn expire(&mut self, now: Instant) -> Vec<Control> {
        let mut refusals = Vec::new();
        for stream in self.streams.values_mut() {
            let Stream::Receiving(receiving) = stream else {
                continue;
            };
            if now.saturating_duration_since(receiving.last_data) >= UPLOAD_IDLE_LIMIT {
                refusals.push(refusal(
                    receiving.request_id,
                    error_code::INTERNAL,
                    "the upload stopped sending for a minute and was given up",
                ));
                *stream = Stream::Discarding;
            }
        }
        refusals
    }

    /// Takes a data frame if `stream_id` is an upload. An empty frame ends it.
    pub(crate) fn on_data(&mut self, now: Instant, stream_id: u32, bytes: &[u8]) -> UploadData {
        let Some(stream) = self.streams.get_mut(&stream_id) else {
            return UploadData::NotAnUpload;
        };
        let Stream::Receiving(receiving) = stream else {
            if bytes.is_empty() {
                self.streams.remove(&stream_id);
            }
            return UploadData::Taken(None);
        };
        if bytes.is_empty() {
            let Some(Stream::Receiving(ended)) = self.streams.remove(&stream_id) else {
                return UploadData::Taken(None);
            };
            if ended.received != ended.declared {
                // Dropping `ended` deletes what it wrote.
                return UploadData::Taken(Some(refusal(
                    ended.request_id,
                    error_code::MALFORMED,
                    "the upload is shorter than it said",
                )));
            }
            return UploadData::Ended(FinishedUpload(ended));
        }
        let received = receiving.received.saturating_add(bytes.len() as u64);
        let failure = match received_problem(receiving.declared, received) {
            Some((code, message)) => Some(refusal(receiving.request_id, code, message)),
            None => match receiving.file.as_mut().map(|file| file.write_all(bytes)) {
                Some(Err(error)) => {
                    log::warn!("could not write an upload: {error}");
                    Some(store_failed(receiving.request_id))
                }
                Some(Ok(())) | None => None,
            },
        };
        match failure {
            Some(failure) => {
                // Replacing it drops what was written.
                *stream = Stream::Discarding;
                UploadData::Taken(Some(failure))
            }
            None => {
                receiving.received = received;
                receiving.last_data = now;
                UploadData::Taken(None)
            }
        }
    }
}
