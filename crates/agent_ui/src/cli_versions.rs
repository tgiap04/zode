//! Which version of an agent's CLI is here, and whether its registry has a
//! newer one. Asked for by a button only: nothing here runs or is sent by
//! itself.

use anyhow::{Context as _, Result};
use futures::{AsyncReadExt as _, FutureExt as _, select_biased};
use gpui::BackgroundExecutor;
use http_client::{AsyncBody, HttpClient};
use i18n::{mark, t, tr, tr_message};
use std::{sync::Arc, time::Duration};

pub(crate) type Version = (u64, u64, u64);

const REGISTRY_TIMEOUT: Duration = Duration::from_secs(10);
/// A package's manifest is a few dozen kilobytes.
const ANSWER_BYTES: u64 = 1024 * 1024;

/// The npm package an agent's releases are published as, for those known to
/// be. The others say where newer versions are in no way Zode can ask.
pub(crate) fn npm_package(agent: &str) -> Option<&'static str> {
    Some(match agent {
        project::agent_server_store::CLAUDE_CODE_AGENT_ID => "@anthropic-ai/claude-code",
        project::CODEX_AGENT_ID => "@openai/codex",
        project::COPILOT_AGENT_ID => "@github/copilot",
        project::OPENCODE_AGENT_ID => "opencode-ai",
        project::GEMINI_AGENT_ID => "@google/gemini-cli",
        project::QWEN_CODE_AGENT_ID => "@qwen-code/qwen-code",
        project::PI_AGENT_ID => "@earendil-works/pi-coding-agent",
        _ => return None,
    })
}

pub(crate) async fn latest_version(
    http: Arc<dyn HttpClient>,
    package: &str,
    executor: &BackgroundExecutor,
) -> Result<Version> {
    let url = format!("https://registry.npmjs.org/{package}/latest");
    let ask = async {
        let mut response = http.get(&url, AsyncBody::empty(), true).await?;
        anyhow::ensure!(
            response.status().is_success(),
            tr_message!("the registry answered {status}", status = response.status())
        );
        let mut body = Vec::new();
        response
            .body_mut()
            .take(ANSWER_BYTES)
            .read_to_end(&mut body)
            .await?;
        let answer: serde_json::Value = serde_json::from_slice(&body)?;
        answer
            .get("version")
            .and_then(serde_json::Value::as_str)
            .and_then(crate::agent_hooks_launch::parse_version)
            .context(mark("the registry's answer names no version"))
    };
    select_biased! {
        version = ask.fuse() => version,
        _ = executor.timer(REGISTRY_TIMEOUT).fuse() => anyhow::bail!(mark("the registry took too long")),
    }
}

/// What is known of one CLI after asking.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Checked {
    pub(crate) installed: Option<Version>,
    pub(crate) latest: Option<Version>,
}

impl Checked {
    /// Whether an update is worth offering: there is a newer one, or nothing
    /// could be told either way.
    pub(crate) fn may_be_behind(self) -> bool {
        match (self.installed, self.latest) {
            (Some(installed), Some(latest)) => latest > installed,
            _ => true,
        }
    }

    pub(crate) fn describe(self) -> String {
        let written = |(major, minor, patch): Version| format!("{major}.{minor}.{patch}");
        let installed = self
            .installed
            .map_or_else(|| t("Version unknown").to_string(), written);
        match self.latest {
            Some(latest) if self.may_be_behind() => {
                tr!(
                    "{installed} · {latest} is available",
                    installed,
                    latest = written(latest)
                )
            }
            Some(_) => tr!("{installed} · up to date", installed),
            None => tr!(
                "{installed} · cannot tell whether a newer one exists",
                installed
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use http_client::{FakeHttpClient, Response};

    #[test]
    fn what_is_said_of_a_cli_and_when_an_update_is_offered() {
        let checked = |installed, latest| Checked { installed, latest };
        let behind = checked(Some((1, 2, 3)), Some((1, 10, 0)));
        assert_eq!(behind.describe(), "1.2.3 · 1.10.0 is available");
        assert!(behind.may_be_behind());
        let current = checked(Some((2, 0, 0)), Some((2, 0, 0)));
        assert_eq!(current.describe(), "2.0.0 · up to date");
        assert!(!current.may_be_behind());
        // A prerelease or a nightly ahead of the registry is not behind it.
        assert!(!checked(Some((2, 1, 0)), Some((2, 0, 0))).may_be_behind());
        let no_source = checked(Some((1, 0, 0)), None);
        assert_eq!(
            no_source.describe(),
            "1.0.0 · cannot tell whether a newer one exists"
        );
        assert!(no_source.may_be_behind());
    }

    #[gpui::test]
    async fn the_registry_is_asked_for_the_package_and_a_bad_answer_says_nothing(
        cx: &mut TestAppContext,
    ) {
        let executor = cx.executor();
        let ask = |status: u16, body: &'static str| {
            let http = FakeHttpClient::create(move |request| async move {
                assert_eq!(
                    request.uri().to_string(),
                    "https://registry.npmjs.org/@openai/codex/latest"
                );
                Ok(Response::builder().status(status).body(body.into())?)
            });
            latest_version(http, "@openai/codex", &executor)
        };
        assert_eq!(
            ask(200, r#"{"name":"@openai/codex","version":"0.50.1-beta"}"#)
                .await
                .unwrap(),
            (0, 50, 1)
        );
        for (status, body) in [(404, "{}"), (200, "{}"), (200, "not json"), (200, "")] {
            assert!(ask(status, body).await.is_err(), "{status} {body}");
        }
    }
}
