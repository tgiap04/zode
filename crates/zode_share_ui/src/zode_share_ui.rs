//! The window that turns something on screen into a share link, for every kind
//! of content. The crate that owns the content builds it and opens the window;
//! expiry, password, upload, clipboard and refusals are handled here. So is
//! the window listing the links that were made.

mod audience_editor;
mod service;
mod share_link_modal;
mod shared_links_modal;
mod uploads_under_way;

use std::sync::Arc;

use gpui::{SharedString, WeakEntity};
use i18n::{t, tr};
use util::ResultExt as _;
use util::size::format_file_size;
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};
use zeroize::Zeroizing;
use zode_account::ShareLimits;
use zode_share::{ShareError, ShareKind};

pub use share_link_modal::ShareLinkModal;
pub use shared_links_modal::SharedLinksModal;
pub use uploads_under_way::init;

/// Builds the text to encrypt; the flag says whether
/// [`ShareContent::extra`] was ticked. Runs on a background thread.
pub type BuildPayload = Arc<dyn Fn(bool) -> Result<Zeroizing<Vec<u8>>, ShareError> + Send + Sync>;

/// What is about to be shared.
pub struct ShareContent {
    pub kind: ShareKind,
    /// How much it is, such as "120 rows".
    pub summary: SharedString,
    /// What of the screen is left out, a sentence each.
    pub notes: Vec<SharedString>,
    /// Something that goes along only when ticked, named for the box.
    pub extra: Option<SharedString>,
    pub build: BuildPayload,
}

/// How long the link is asked to last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expiry {
    Days(u32),
    /// Left to the server, which gives the longest the plan allows.
    Longest,
}

impl Expiry {
    pub const CHOICES: [Self; 5] = [
        Self::Days(1),
        Self::Days(7),
        Self::Days(30),
        Self::Days(90),
        Self::Longest,
    ];
    /// Allowed on every plan.
    pub const DEFAULT: Self = Self::Days(30);

    pub fn days(self) -> Option<u32> {
        match self {
            Self::Days(days) => Some(days),
            Self::Longest => None,
        }
    }

    pub fn label(self) -> SharedString {
        match self {
            Self::Days(1) => t("1 day").into(),
            Self::Days(days) => tr!("{days} days", days).into(),
            Self::Longest => t("Longest").into(),
        }
    }
}

// The notes below say what the plan would answer before it is asked. They are
// words only: the plan read here can be old, so no choice is taken away and
// nothing is kept from being sent.

/// A note when the plan's links cannot last as long as chosen.
pub fn expiry_note(limits: Option<&ShareLimits>, expiry: Expiry) -> Option<SharedString> {
    let allowed = limits?.max_expiry_days?;
    let days = expiry.days()?;
    (days > allowed).then(|| tr!("Links on your plan last {allowed} days at most.", allowed).into())
}

/// What "Longest" comes to on a plan that sets a longest.
pub fn longest_note(limits: Option<&ShareLimits>, expiry: Expiry) -> Option<SharedString> {
    if expiry != Expiry::Longest {
        return None;
    }
    let allowed = limits?.max_expiry_days?;
    Some(tr!("Lasts {allowed} days on your plan.", allowed).into())
}

pub fn password_note(limits: Option<&ShareLimits>) -> Option<SharedString> {
    let covered = limits?.password;
    (!covered).then(|| t("Password links need Pro Plus.").into())
}

/// A note when an upload of `bytes` is over what the plan's links hold.
pub fn size_note(limits: Option<&ShareLimits>, bytes: u64) -> Option<SharedString> {
    let allowed = limits?.max_bytes?;
    (bytes > allowed).then(|| {
        let allowed = format_file_size(allowed, false);
        tr!(
            "This is larger than the {allowed} a link on your plan holds.",
            allowed
        )
        .into()
    })
}

/// How many more links the plan has room for, when it counts them.
pub fn links_left(limits: Option<&ShareLimits>) -> Option<u32> {
    let links = limits?.active_links;
    Some(links.max?.saturating_sub(links.used))
}

/// A notice about a link that may need deleting, leading to where that is done.
pub(crate) fn links_notice(
    id: NotificationId,
    message: &'static str,
    workspace: WeakEntity<Workspace>,
) -> Toast {
    Toast::new(id, message).on_click(t("Manage Shared Links"), move |window, cx| {
        workspace
            .update(cx, |workspace, cx| {
                SharedLinksModal::open(workspace, window, cx)
            })
            .log_err();
    })
}

/// The web page listing the account's links.
pub fn shared_links_url() -> String {
    format!(
        "{}/account/shares",
        zode_account::web_url().trim_end_matches('/')
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use zode_account::ShareLinkUsage;

    fn limits(
        used: u32,
        max: Option<u32>,
        days: Option<u32>,
        bytes: Option<u64>,
        password: bool,
    ) -> ShareLimits {
        ShareLimits {
            active_links: ShareLinkUsage { used, max },
            max_expiry_days: days,
            max_bytes: bytes,
            password,
            people: None,
            teams: None,
        }
    }

    fn free() -> ShareLimits {
        limits(3, Some(5), Some(30), Some(1_048_576), false)
    }

    fn unlimited() -> ShareLimits {
        limits(3, None, None, None, true)
    }

    #[test]
    fn a_plan_that_was_not_read_says_nothing() {
        for expiry in Expiry::CHOICES {
            assert_eq!(expiry_note(None, expiry), None);
        }
        assert_eq!(password_note(None), None);
        assert_eq!(size_note(None, u64::MAX), None);
        assert_eq!(links_left(None), None);
    }

    #[test]
    fn only_what_the_plan_does_not_cover_is_noted() {
        let free = free();
        for expiry in [Expiry::Days(1), Expiry::Days(30)] {
            assert_eq!(expiry_note(Some(&free), expiry), None, "{expiry:?}");
        }
        let note = expiry_note(Some(&free), Expiry::Days(90)).expect("noted");
        assert!(note.contains("30"), "{note}");
        // Asking for the longest is not asking for too much.
        assert_eq!(expiry_note(Some(&free), Expiry::Longest), None);
        let longest = longest_note(Some(&free), Expiry::Longest).expect("said");
        assert!(longest.contains("30"), "{longest}");
        assert_eq!(longest_note(Some(&free), Expiry::Days(30)), None);
        assert_eq!(longest_note(Some(&unlimited()), Expiry::Longest), None);
        assert_eq!(longest_note(None, Expiry::Longest), None);
        assert!(
            password_note(Some(&free))
                .expect("noted")
                .contains("Pro Plus")
        );
        assert_eq!(size_note(Some(&free), 1_048_576), None);
        assert!(size_note(Some(&free), 1_048_577).is_some());
        assert_eq!(links_left(Some(&free)), Some(2));
    }

    #[test]
    fn no_limit_is_no_note_and_no_count() {
        let unlimited = unlimited();
        for expiry in Expiry::CHOICES {
            assert_eq!(expiry_note(Some(&unlimited), expiry), None);
        }
        assert_eq!(password_note(Some(&unlimited)), None);
        assert_eq!(size_note(Some(&unlimited), u64::MAX), None);
        assert_eq!(links_left(Some(&unlimited)), None);
    }

    #[test]
    fn more_links_than_the_plan_allows_leaves_none_rather_than_wrapping() {
        let over = limits(50, Some(5), Some(30), None, false);
        assert_eq!(links_left(Some(&over)), Some(0));
    }
}
