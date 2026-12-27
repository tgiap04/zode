//! The errors are those of the shared transport.

use crate::connection::HostKind;

pub use issue_trackers::TrackerError as HostError;

pub type HostResult<T> = Result<T, HostError>;

pub(crate) fn invalid(message: impl Into<String>) -> HostError {
    HostError::InvalidInput {
        message: message.into(),
    }
}

/// For a write about a change that the review has moved past.
pub(crate) fn head_moved(kind: HostKind) -> HostError {
    invalid(format!(
        "New commits reached this {} after it was shown, so nothing was sent. Reload it, read \
         them and try again.",
        kind.review_name()
    ))
}
