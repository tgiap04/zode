//! Review threads and reactions as GitHub's GraphQL API answers them.

use std::collections::HashMap;

use serde_json::Value;

use crate::error::GithubResult;
use crate::graphql::{bool_at, nodes, optional_string_at, string_at};
use crate::reviews::{
    ReactionContent, ReactionCount, Reactions, ReviewThread, ReviewThreadComment,
};

/// The reactions of a `Reactable`. GitHub lists all eight groups, most of
/// them empty; those are left out, and so is one Zode does not know.
pub(crate) fn parse_reactions(subject: &Value) -> Reactions {
    let groups = subject
        .get("reactionGroups")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let counts = ReactionContent::ALL
        .into_iter()
        .filter_map(|content| {
            let group = groups.iter().find(|group| {
                group.get("content").and_then(Value::as_str) == Some(content.graphql_name())
            })?;
            let count = group
                .get("reactors")
                .and_then(|reactors| reactors.get("totalCount"))
                .and_then(Value::as_u64)
                .filter(|count| *count > 0)?;
            Some(ReactionCount {
                content,
                count,
                viewer_reacted: bool_at(group, "viewerHasReacted"),
            })
        })
        .collect();
    Reactions {
        viewer_can_react: bool_at(subject, "viewerCanReact"),
        counts,
    }
}

/// The reactions in a `nodes(ids: …)` answer, by node id. A subject deleted
/// meanwhile arrives `null` and is left out.
pub(crate) fn parse_subject_reactions(data: &Value) -> HashMap<String, Reactions> {
    nodes(data)
        .filter_map(|subject| {
            let id = optional_string_at(subject, "id")?;
            Some((id, parse_reactions(subject)))
        })
        .collect()
}

pub(crate) fn parse_review_thread_comment(node: &Value) -> GithubResult<ReviewThreadComment> {
    let author = node.get("author").filter(|author| !author.is_null());
    Ok(ReviewThreadComment {
        id: string_at(node, "id")?,
        author: author.and_then(|author| optional_string_at(author, "login")),
        author_avatar_url: author.and_then(|author| optional_string_at(author, "avatarUrl")),
        author_is_bot: author
            .is_some_and(|author| author.get("__typename").and_then(Value::as_str) == Some("Bot")),
        body: optional_string_at(node, "body").unwrap_or_default(),
        created_at: string_at(node, "createdAt")?,
        is_pending: node.get("state").and_then(Value::as_str) == Some("PENDING"),
        reactions: parse_reactions(node),
    })
}

pub(crate) fn parse_review_thread(node: &Value) -> GithubResult<ReviewThread> {
    let connection = node.get("comments");
    let comments = connection
        .map(|connection| {
            nodes(connection)
                .map(parse_review_thread_comment)
                .collect::<GithubResult<Vec<_>>>()
        })
        .transpose()?
        .unwrap_or_default();
    let comments_total = connection
        .and_then(|connection| connection.get("totalCount"))
        .and_then(Value::as_u64)
        .unwrap_or(comments.len() as u64);
    let latest_comment_at = node
        .get("latestComment")
        .and_then(|latest| nodes(latest).last())
        .and_then(|comment| optional_string_at(comment, "createdAt"))
        .or_else(|| comments.last().map(|comment| comment.created_at.clone()));
    Ok(ReviewThread {
        id: string_at(node, "id")?,
        path: string_at(node, "path")?,
        line: node.get("line").and_then(Value::as_u64),
        is_outdated: bool_at(node, "isOutdated"),
        is_resolved: bool_at(node, "isResolved"),
        viewer_can_reply: bool_at(node, "viewerCanReply"),
        viewer_can_resolve: bool_at(node, "viewerCanResolve"),
        viewer_can_unresolve: bool_at(node, "viewerCanUnresolve"),
        comments,
        comments_total,
        latest_comment_at,
    })
}
