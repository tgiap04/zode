//! The reset grants beside a read of Claude's usage: asked for when they could
//! matter, and never at the cost of the usage itself.

use std::{sync::Arc, time::Instant};

use chrono::Utc;
use gpui::BackgroundExecutor;
use http_client::HttpClient;

use crate::{
    Reading,
    claude::TokenFingerprint,
    claude_holds::ClaudeHolds,
    claude_reset_client::{Caller, Grants, grants},
    claude_resets::worth_asking,
    claude_version::ClaudeVersion,
    usage_resets::Resets,
};

/// What the read of the account in use asks its grants with. No other read has
/// one.
#[derive(Clone)]
pub(crate) struct AskGrants {
    /// A person asked, or a reset was just used.
    pub(crate) explicit: bool,
    pub(crate) version: ClaudeVersion,
    pub(crate) executor: BackgroundExecutor,
    /// When the read they are asked beside is given up.
    pub(crate) until: Instant,
}

impl AskGrants {
    /// `reading` with the grants of the same account, where they are worth a
    /// request and one gives them.
    pub(crate) async fn beside(
        &self,
        reading: Reading,
        http_client: &Arc<dyn HttpClient>,
        token: &str,
        holds: &ClaudeHolds,
        held_as: &str,
    ) -> Reading {
        let fingerprint = TokenFingerprint::of(token);
        let before = holds.last_reading(held_as, fingerprint);
        if !worth_asking(&reading.windows, before.as_ref(), self.explicit, Utc::now())
            || holds.are_grants_refused(held_as, fingerprint)
        {
            return reading;
        }
        // Given up in time for the usage to be shown without them.
        let left = self
            .until
            .saturating_duration_since(self.executor.now())
            .saturating_sub(std::time::Duration::from_secs(1));
        let asked = async {
            let user_agent = self.version.user_agent(&self.executor).await?;
            Some(
                grants(Caller {
                    http_client,
                    executor: &self.executor,
                    token,
                    user_agent: &user_agent,
                })
                .await,
            )
        };
        let given_up = async {
            self.executor.timer(left).await;
            None
        };
        let resets = match smol::future::or(asked, given_up).await {
            Some(Grants::Read(resets)) => Some(resets),
            Some(Grants::RateLimited(wait)) => {
                holds.met_rate_limit(held_as, wait);
                None
            }
            Some(Grants::Refused) => {
                holds.refuse_grants(held_as, fingerprint);
                None
            }
            Some(Grants::Unknown) | None => None,
        };
        Reading {
            resets: resets.map(Resets::Claude),
            ..reading
        }
    }
}

#[cfg(test)]
#[path = "claude_reset_read_tests.rs"]
mod tests;
