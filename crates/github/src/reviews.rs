//! Review threads of a pull request, and the emoji reactions its text and
//! comments carry.

use i18n::t;

/// Which version of a file a line belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffSide {
    /// The file before the change: removed and unchanged lines.
    Left,
    /// The file after the change: added and unchanged lines.
    Right,
}

impl DiffSide {
    pub fn rest_name(self) -> &'static str {
        match self {
            Self::Left => "LEFT",
            Self::Right => "RIGHT",
        }
    }
}

/// A comment on a line, or a range of lines, of one side of a file's diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewLineComment {
    pub path: String,
    pub side: DiffSide,
    /// The line commented on; the last one of a range.
    pub line: u64,
    /// The first line of a range, on the same side.
    pub start_line: Option<u64>,
    pub body: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewEvent {
    Comment,
    Approve,
    RequestChanges,
}

impl ReviewEvent {
    pub fn rest_name(self) -> &'static str {
        match self {
            Self::Comment => "COMMENT",
            Self::Approve => "APPROVE",
            Self::RequestChanges => "REQUEST_CHANGES",
        }
    }
}

/// A review to submit in one request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewReview {
    /// The commit whose diff was read. Never empty: GitHub would then take
    /// the latest one, which may be code nobody looked at.
    pub commit_id: String,
    pub event: ReviewEvent,
    pub body: String,
    pub comments: Vec<ReviewLineComment>,
}

/// The eight reactions GitHub knows, in the order it shows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReactionContent {
    ThumbsUp,
    ThumbsDown,
    Laugh,
    Hooray,
    Confused,
    Heart,
    Rocket,
    Eyes,
}

impl ReactionContent {
    pub const ALL: [Self; 8] = [
        Self::ThumbsUp,
        Self::ThumbsDown,
        Self::Laugh,
        Self::Hooray,
        Self::Confused,
        Self::Heart,
        Self::Rocket,
        Self::Eyes,
    ];

    pub fn graphql_name(self) -> &'static str {
        match self {
            Self::ThumbsUp => "THUMBS_UP",
            Self::ThumbsDown => "THUMBS_DOWN",
            Self::Laugh => "LAUGH",
            Self::Hooray => "HOORAY",
            Self::Confused => "CONFUSED",
            Self::Heart => "HEART",
            Self::Rocket => "ROCKET",
            Self::Eyes => "EYES",
        }
    }

    pub fn emoji(self) -> &'static str {
        match self {
            Self::ThumbsUp => "👍",
            Self::ThumbsDown => "👎",
            Self::Laugh => "😄",
            Self::Hooray => "🎉",
            Self::Confused => "😕",
            Self::Heart => "❤️",
            Self::Rocket => "🚀",
            Self::Eyes => "👀",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ThumbsUp => t("Thumbs up"),
            Self::ThumbsDown => t("Thumbs down"),
            Self::Laugh => t("Laugh"),
            Self::Hooray => t("Hooray"),
            Self::Confused => t("Confused"),
            Self::Heart => t("Heart"),
            Self::Rocket => t("Rocket"),
            Self::Eyes => t("Eyes"),
        }
    }
}

/// How many accounts left one reaction, never zero in a [`Reactions`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReactionCount {
    pub content: ReactionContent,
    pub count: u64,
    pub viewer_reacted: bool,
}

/// The reactions on one subject: a pull request, a comment of its
/// conversation, or a comment of a review thread.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reactions {
    /// `false` when the conversation is locked, or GitHub did not say.
    pub viewer_can_react: bool,
    /// Only the ones someone left, in the order of [`ReactionContent::ALL`].
    pub counts: Vec<ReactionCount>,
}

impl Reactions {
    pub fn viewer_reacted(&self, content: ReactionContent) -> bool {
        self.counts
            .iter()
            .any(|count| count.content == content && count.viewer_reacted)
    }

    /// Adds or takes back the viewer's own reaction. Asking for what is
    /// already so changes nothing, so an answer that arrives after a fresh
    /// read is not counted twice.
    pub fn set_viewer_reacted(&mut self, content: ReactionContent, reacted: bool) {
        if self.viewer_reacted(content) == reacted {
            return;
        }
        let position = self
            .counts
            .iter()
            .position(|count| count.content == content);
        match position.and_then(|position| self.counts.get_mut(position)) {
            Some(count) => {
                count.viewer_reacted = reacted;
                count.count = if reacted {
                    count.count.saturating_add(1)
                } else {
                    count.count.saturating_sub(1)
                };
            }
            None => self.counts.push(ReactionCount {
                content,
                count: 1,
                viewer_reacted: true,
            }),
        }
        self.counts.retain(|count| count.count > 0);
        self.counts.sort_by_key(|count| {
            ReactionContent::ALL
                .iter()
                .position(|known| *known == count.content)
        });
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewThreadComment {
    /// GraphQL node id, which reactions take.
    pub id: String,
    /// `None` when the account was deleted.
    pub author: Option<String>,
    /// As GitHub sent it. The UI decides whether it is safe to load.
    pub author_avatar_url: Option<String>,
    pub author_is_bot: bool,
    pub body: String,
    pub created_at: String,
    /// Part of a review the viewer has not submitted: nobody else sees it.
    /// GitHub puts a reply there while such a review is open.
    pub is_pending: bool,
    pub reactions: Reactions,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewThread {
    /// GraphQL node id, which replies and resolving take.
    pub id: String,
    pub path: String,
    /// The line in the file as the pull request has it now. `None` for a
    /// thread on the whole file, and when the code it was on has changed.
    pub line: Option<u64>,
    pub is_outdated: bool,
    pub is_resolved: bool,
    pub viewer_can_reply: bool,
    pub viewer_can_resolve: bool,
    pub viewer_can_unresolve: bool,
    /// The oldest ones, up to one page.
    pub comments: Vec<ReviewThreadComment>,
    /// All comments, including those past the first page.
    pub comments_total: u64,
    /// When the newest comment was written, even one left out of `comments`.
    pub latest_comment_at: Option<String>,
}
