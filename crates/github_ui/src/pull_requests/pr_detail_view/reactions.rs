//! The reactions a pull request's tab shows and changes: on its own text, on
//! the conversation's comments and on review comments alike.

use std::collections::HashMap;

use github::{GithubResult, ReactionContent, Reactions};
use gpui::{Context, Task};

use super::PullRequestDetailView;
use crate::github_view_session::session_ended_message;
use i18n::{mark, tr};

/// The most subjects GitHub looks up in one call.
const SUBJECTS_PER_READ: usize = 100;

/// A change on its way to GitHub.
struct SentReaction {
    reacted: bool,
    _task: Task<()>,
}

#[derive(Default)]
struct Subject {
    /// As GitHub has them, as far as this tab knows.
    known: Reactions,
    /// Drawn over `known` until GitHub answers, so taking a refused one back
    /// is only a matter of dropping it.
    sent: HashMap<ReactionContent, SentReaction>,
    /// Accepted changes by when they were, for a read that began before them.
    accepted: HashMap<ReactionContent, (u64, bool)>,
    error: Option<String>,
}

/// Every subject's reactions, by its node id.
#[derive(Default)]
pub(crate) struct ReactionBoard {
    subjects: HashMap<String, Subject>,
    /// Counts the accepted changes.
    clock: u64,
    read_error: Option<String>,
    read_task: Option<Task<()>>,
}

impl ReactionBoard {
    /// What to hand to [`Self::merge`] with the answer of a read that starts
    /// now.
    pub(crate) fn now(&self) -> u64 {
        self.clock
    }

    /// Takes in what a read begun at `since` answered. A change GitHub
    /// accepted after that may be missing from the answer, so it is put back.
    pub(crate) fn merge(&mut self, subject_id: &str, reactions: Reactions, since: u64) {
        let subject = self.subjects.entry(subject_id.to_string()).or_default();
        subject.known = reactions;
        subject.accepted.retain(|_, (at, _)| *at > since);
        for (content, (_, reacted)) in &subject.accepted {
            subject.known.set_viewer_reacted(*content, *reacted);
        }
    }

    /// `None` until the subject's reactions were read.
    pub(crate) fn shown(&self, subject_id: &str) -> Option<Reactions> {
        let subject = self.subjects.get(subject_id)?;
        let mut shown = subject.known.clone();
        for (content, sent) in &subject.sent {
            shown.set_viewer_reacted(*content, sent.reacted);
        }
        Some(shown)
    }

    /// A change has not been answered.
    pub(crate) fn is_writing(&self) -> bool {
        self.subjects
            .values()
            .any(|subject| !subject.sent.is_empty())
    }

    /// Why changes were taken back, on whatever subject.
    pub(crate) fn errors(&self) -> impl Iterator<Item = &String> {
        self.subjects
            .values()
            .filter_map(|subject| subject.error.as_ref())
    }

    /// Why the last change to the subject's reactions was taken back.
    pub(crate) fn error(&self, subject_id: &str) -> Option<&str> {
        self.subjects.get(subject_id)?.error.as_deref()
    }

    /// Why the comments are shown without their reactions.
    pub(crate) fn read_error(&self) -> Option<&str> {
        self.read_error.as_deref()
    }
}

impl PullRequestDetailView {
    /// Reads the reactions of every comment shown: the call that lists
    /// comments does not say whether the viewer reacted. Covering all of them
    /// lets it take the place of a read that is still out.
    pub(super) fn read_comment_reactions(&mut self, cx: &mut Context<Self>) {
        let subject_ids = self
            .comments
            .iter()
            .map(|comment| comment.comment.node_id.clone())
            .collect::<Vec<_>>();
        let since = self.reactions.now();
        let backend = self.backend.clone();
        self.reactions.read_task = Some(cx.spawn(async move |this, cx| {
            for subject_ids in subject_ids.chunks(SUBJECTS_PER_READ) {
                let read = backend.reactions(subject_ids.to_vec()).await;
                let goes_on = read.is_ok();
                let landed = this.update(cx, |this, cx| {
                    match read {
                        Ok(read) => {
                            for (subject_id, reactions) in read {
                                this.reactions.merge(&subject_id, reactions, since);
                            }
                            this.reactions.read_error = None;
                        }
                        Err(error) => {
                            this.note_error(&error, cx);
                            this.reactions.read_error = Some(format!("{error:#}"));
                        }
                    }
                    cx.notify();
                });
                if !goes_on || landed.is_err() {
                    return;
                }
            }
        }));
    }

    /// Leaves the viewer's reaction, or takes it back. It shows at once; a
    /// second click before GitHub answered does nothing.
    pub fn toggle_reaction(
        &mut self,
        subject_id: &str,
        content: ReactionContent,
        cx: &mut Context<Self>,
    ) {
        let session_ended = self.session_ended(cx);
        let Some(subject) = self.reactions.subjects.get_mut(subject_id) else {
            return;
        };
        if !subject.known.viewer_can_react || subject.sent.contains_key(&content) {
            return;
        }
        if session_ended {
            subject.error = Some(session_ended_message(mark("pull request")));
            cx.notify();
            return;
        }
        let reacted = !subject.known.viewer_reacted(content);
        subject.error = None;
        let subject_id = subject_id.to_string();
        // Asked for here rather than in the task, so the writes queue up in
        // the order of the clicks.
        let answer = if reacted {
            self.backend.add_reaction(subject_id.clone(), content)
        } else {
            self.backend.remove_reaction(subject_id.clone(), content)
        };
        let task = cx.spawn(async move |this, cx| {
            let answer = answer.await;
            this.update(cx, |this, cx| {
                this.reaction_answered(&subject_id, content, reacted, answer, cx)
            })
            .ok();
        });
        subject.sent.insert(
            content,
            SentReaction {
                reacted,
                _task: task,
            },
        );
        cx.notify();
    }

    fn reaction_answered(
        &mut self,
        subject_id: &str,
        content: ReactionContent,
        reacted: bool,
        answer: GithubResult<()>,
        cx: &mut Context<Self>,
    ) {
        if let Err(error) = &answer {
            self.note_error(error, cx);
        }
        self.reactions.clock += 1;
        let accepted_at = self.reactions.clock;
        if let Some(subject) = self.reactions.subjects.get_mut(subject_id) {
            subject.sent.remove(&content);
            match answer {
                Ok(()) => {
                    subject.known.set_viewer_reacted(content, reacted);
                    subject.accepted.insert(content, (accepted_at, reacted));
                }
                Err(error) => {
                    subject.error = Some(if reacted {
                        tr!("Could not add the reaction: {error}", error)
                    } else {
                        tr!("Could not remove the reaction: {error}", error)
                    });
                }
            }
        }
        cx.notify();
    }
}
