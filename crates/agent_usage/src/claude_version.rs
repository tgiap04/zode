//! Which Claude Code is installed. The endpoint gives reset grants to that CLI
//! alone, so where there is none they are not asked for. As Orca's
//! `probeRecentClaudeCliVersion` (MIT).

use std::{
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use gpui::BackgroundExecutor;
use regex::Regex;
use smol::lock::Mutex;

use crate::usage_cli::{Call, Programs, strip_ansi};

const KEPT_FOR: Duration = Duration::from_secs(5 * 60);
const DEADLINE: Duration = Duration::from_secs(5);

/// The version as last asked for, shared by every read.
#[derive(Clone, Default)]
pub(crate) struct ClaudeVersion {
    pub(crate) programs: Programs,
    kept: Arc<Mutex<Option<(Instant, Option<String>)>>>,
}

fn version_in(printed: &[u8]) -> Option<String> {
    static VERSION: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"^\s*(\d{1,6}\.\d{1,6}\.\d{1,6})\b").ok());
    let printed = strip_ansi(&String::from_utf8_lossy(printed));
    let found = VERSION.as_ref()?.captures(&printed)?.get(1)?;
    Some(found.as_str().to_string())
}

impl ClaudeVersion {
    /// The header that names it, `None` where no version is known.
    pub(crate) async fn user_agent(&self, executor: &BackgroundExecutor) -> Option<String> {
        let mut kept = self.kept.lock().await;
        let now = executor.now();
        if let Some((at, version)) = kept.as_ref()
            && now.saturating_duration_since(*at) < KEPT_FOR
        {
            return version.as_deref().map(user_agent);
        }
        let version = self.ask(executor).await;
        *kept = Some((now, version.clone()));
        version.as_deref().map(user_agent)
    }

    async fn ask(&self, executor: &BackgroundExecutor) -> Option<String> {
        let programs = self.programs.clone();
        let program = executor
            .spawn(async move { programs.find("claude") })
            .await?;
        let call = Call {
            program,
            args: vec!["--version".into()],
            env: Vec::new(),
            deadline: DEADLINE,
            limit: crate::usage_cli::OUTPUT_LIMIT,
        };
        match self.programs.run(executor, call).await {
            Ok(ran) if ran.code == Some(0) => version_in(&ran.stdout),
            _ => None,
        }
    }
}

fn user_agent(version: &str) -> String {
    format!("claude-cli/{version} (external, cli)")
}

#[cfg(test)]
pub(crate) mod tests {
    use gpui::TestAppContext;

    use super::*;
    use crate::usage_test_cli::{FakePrograms, exited, printed};

    /// A machine with a made-up Claude Code on it.
    pub(crate) fn installed() -> ClaudeVersion {
        printing("2.1.300 (Claude Code)\n").0
    }

    fn printing(text: &'static str) -> (ClaudeVersion, Arc<FakePrograms>) {
        let programs = Arc::new(FakePrograms::new(
            vec![("claude", "/made-up/claude".into())],
            move |_| printed(text),
        ));
        let version = ClaudeVersion {
            programs: programs.programs(),
            ..ClaudeVersion::default()
        };
        (version, programs)
    }

    #[gpui::test]
    async fn claude_s_version_is_asked_for_once_in_five_minutes(cx: &mut TestAppContext) {
        let (version, programs) = printing("2.1.300 (Claude Code)\n");
        let executor = cx.executor();
        for _ in 0..2 {
            assert_eq!(
                version.user_agent(&executor).await.as_deref(),
                Some("claude-cli/2.1.300 (external, cli)")
            );
        }
        assert_eq!(programs.runs(), ["--version"]);
        cx.executor().advance_clock(KEPT_FOR);
        version.user_agent(&executor).await;
        assert_eq!(programs.runs().len(), 2);
    }

    #[gpui::test]
    async fn no_version_is_made_up_for_a_reset(cx: &mut TestAppContext) {
        let executor = cx.executor();
        assert_eq!(printing("no version").0.user_agent(&executor).await, None);
        assert_eq!(ClaudeVersion::default().user_agent(&executor).await, None);
        let failing = Arc::new(FakePrograms::new(
            vec![("claude", "/made-up/claude".into())],
            |_| exited(1, "2.1.300", ""),
        ));
        let failing = ClaudeVersion {
            programs: failing.programs(),
            ..ClaudeVersion::default()
        };
        assert_eq!(failing.user_agent(&executor).await, None);
    }
}
