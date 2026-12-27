//! Review threads and reactions for the fake backend.

use std::collections::{HashMap, VecDeque};

use futures::channel::oneshot;

use crate::error::{GithubError, GithubResult};
use crate::model::RepositoryId;
use crate::pull_requests::PullRequestFile;
use crate::reviews::{ReactionContent, Reactions, ReviewThread, ReviewThreadComment};

/// An open thread on line 10 of `path` that the viewer may answer and
/// resolve, holding `comments`.
pub fn fake_review_thread(
    id: &str,
    path: &str,
    comments: Vec<ReviewThreadComment>,
) -> ReviewThread {
    ReviewThread {
        id: id.to_string(),
        path: path.to_string(),
        line: Some(10),
        is_outdated: false,
        is_resolved: false,
        viewer_can_reply: true,
        viewer_can_resolve: true,
        viewer_can_unresolve: true,
        comments_total: comments.len() as u64,
        latest_comment_at: comments.last().map(|comment| comment.created_at.clone()),
        comments,
    }
}

pub fn fake_review_thread_comment(id: &str, body: &str) -> ReviewThreadComment {
    ReviewThreadComment {
        id: id.to_string(),
        author: Some("hubot".to_string()),
        author_avatar_url: None,
        author_is_bot: false,
        body: body.to_string(),
        created_at: "2026-11-01T00:00:00Z".to_string(),
        is_pending: false,
        reactions: Reactions {
            viewer_can_react: true,
            counts: Vec::new(),
        },
    }
}

#[derive(Default)]
pub(crate) struct FakeReviews {
    threads: Vec<(RepositoryId, u64, ReviewThread)>,
    /// By the node id of what carries them; what has no entry has none and
    /// can be reacted to.
    reactions: HashMap<String, Reactions>,
    pub(crate) reactions_failure: Option<GithubError>,
    pub(crate) held_thread_lists: VecDeque<oneshot::Receiver<()>>,
    pub(crate) files: Vec<(RepositoryId, u64, PullRequestFile)>,
    pub(crate) held_file_lists: VecDeque<oneshot::Receiver<()>>,
    /// Failures the next submitted reviews answer with, one each.
    pub(crate) review_failures: VecDeque<GithubError>,
    /// Holds for the next writes: a new pull request, a reply, a thread
    /// resolved or not, a reaction, a review, a file marked as viewed.
    pub(crate) held_writes: VecDeque<oneshot::Receiver<()>>,
}

impl FakeReviews {
    pub(crate) fn add_thread(
        &mut self,
        repository: &RepositoryId,
        number: u64,
        thread: ReviewThread,
    ) {
        for comment in &thread.comments {
            self.set_reactions(&comment.id, comment.reactions.clone());
        }
        self.threads.push((repository.clone(), number, thread));
    }

    pub(crate) fn threads_of(&self, repository: &RepositoryId, number: u64) -> Vec<ReviewThread> {
        self.threads
            .iter()
            .filter(|(owner, pull_request, _)| owner == repository && *pull_request == number)
            .map(|(_, _, thread)| {
                let mut thread = thread.clone();
                for comment in &mut thread.comments {
                    comment.reactions = self.reactions_of(&comment.id);
                }
                thread
            })
            .collect()
    }

    pub(crate) fn has_comment(&self, id: &str) -> bool {
        self.threads
            .iter()
            .any(|(_, _, thread)| thread.comments.iter().any(|comment| comment.id == id))
    }

    fn thread_mut(&mut self, id: &str) -> GithubResult<&mut ReviewThread> {
        self.threads
            .iter_mut()
            .find(|(_, _, thread)| thread.id == id)
            .map(|(_, _, thread)| thread)
            .ok_or(GithubError::NotFound)
    }

    pub(crate) fn reply(
        &mut self,
        thread_id: &str,
        body: String,
        author: Option<String>,
    ) -> GithubResult<ReviewThreadComment> {
        let written = self
            .threads
            .iter()
            .map(|(_, _, thread)| thread.comments.len())
            .sum::<usize>();
        let thread = self.thread_mut(thread_id)?;
        if !thread.viewer_can_reply {
            return Err(not_allowed());
        }
        let comment = ReviewThreadComment {
            author,
            created_at: "2026-11-02T00:00:00Z".to_string(),
            ..fake_review_thread_comment(&format!("PRRC_new_{written}"), &body)
        };
        thread.comments.push(comment.clone());
        thread.comments_total += 1;
        thread.latest_comment_at = Some(comment.created_at.clone());
        Ok(comment)
    }

    pub(crate) fn set_resolved(&mut self, thread_id: &str, resolved: bool) -> GithubResult<()> {
        let thread = self.thread_mut(thread_id)?;
        let allowed = if resolved {
            thread.viewer_can_resolve
        } else {
            thread.viewer_can_unresolve
        };
        if !allowed {
            return Err(not_allowed());
        }
        thread.is_resolved = resolved;
        Ok(())
    }

    pub(crate) fn reactions_of(&self, subject_id: &str) -> Reactions {
        self.reactions
            .get(subject_id)
            .cloned()
            .unwrap_or(Reactions {
                viewer_can_react: true,
                counts: Vec::new(),
            })
    }

    pub(crate) fn set_reactions(&mut self, subject_id: &str, reactions: Reactions) {
        self.reactions.insert(subject_id.to_string(), reactions);
    }

    pub(crate) fn react(
        &mut self,
        subject_id: &str,
        content: ReactionContent,
        reacted: bool,
    ) -> GithubResult<()> {
        let mut reactions = self.reactions_of(subject_id);
        if !reactions.viewer_can_react {
            return Err(not_allowed());
        }
        reactions.set_viewer_reacted(content, reacted);
        self.set_reactions(subject_id, reactions);
        Ok(())
    }
}

fn not_allowed() -> GithubError {
    GithubError::Forbidden {
        message: "Resource not accessible by this account".to_string(),
    }
}
