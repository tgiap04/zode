//! The model and effort a started agent is asked to run on, as flags of its
//! own CLI.

use anyhow::{Result, bail, ensure};
use project::agent_server_store::{
    CLAUDE_CODE_AGENT_ID, CODEX_AGENT_ID, COPILOT_AGENT_ID, OPENCODE_AGENT_ID,
};

const MAX_MODEL_BYTES: usize = 200;
/// What model names are made of. A CLI installed by npm on Windows is run by
/// `cmd.exe`, which reads `&`, `%` and their like in an argument as its own.
const MODEL_PUNCTUATION: &str = "-_.:/@#+[]";

// A CLI given a word it does not know may go on at its default without saying
// so. Codex's help names no efforts; its list is every level its models offer.
const CLAUDE_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
const CODEX_EFFORTS: &[&str] = &[
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
    "ultra",
    "persistent",
];
const COPILOT_EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];

/// What an agent asked for when it started another. Empty for what the user
/// has set for that CLI.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ModelChoice {
    model: Option<String>,
    effort: Option<String>,
}

impl ModelChoice {
    /// Turned down when `agent`'s CLI cannot be given it, whatever its version.
    pub(crate) fn new(agent: &str, model: Option<String>, effort: Option<String>) -> Result<Self> {
        if let Some(model) = &model {
            check_model(model)?;
        }
        let choice = Self { model, effort };
        choice.launch_args(agent, false)?;
        Ok(choice)
    }

    /// The arguments that have `agent`'s CLI run as chosen. `opencode_has_service`
    /// is whether an OpenCode is one of version 2 or later.
    pub(crate) fn launch_args(
        &self,
        agent: &str,
        opencode_has_service: bool,
    ) -> Result<Vec<String>> {
        if self.model.is_none() && self.effort.is_none() {
            return Ok(Vec::new());
        }
        let efforts = match agent {
            CLAUDE_CODE_AGENT_ID => CLAUDE_EFFORTS,
            CODEX_AGENT_ID => CODEX_EFFORTS,
            COPILOT_AGENT_ID => COPILOT_EFFORTS,
            OPENCODE_AGENT_ID => {
                ensure!(
                    self.effort.is_none(),
                    "OpenCode has no launch flag for effort: leave effort out, or use another agent"
                );
                ensure!(
                    !opencode_has_service,
                    "OpenCode 2 has no launch flag for a model: leave model out, or use another \
                     agent"
                );
                &[]
            }
            _ => bail!(
                "The CLI of {agent} has no launch flag for a model or an effort: leave both out, \
                 or use another agent"
            ),
        };
        let mut args = Vec::new();
        if let Some(model) = &self.model {
            args.extend(["--model".to_string(), model.clone()]);
        }
        if let Some(effort) = &self.effort {
            ensure!(
                efforts.contains(&effort.as_str()),
                "{effort:?} is not an effort {agent} takes; it takes {}",
                efforts.join(", ")
            );
            if agent == CODEX_AGENT_ID {
                args.extend(["-c".to_string(), format!("model_reasoning_effort={effort}")]);
            } else {
                args.extend(["--effort".to_string(), effort.clone()]);
            }
        }
        Ok(args)
    }

    pub(crate) fn names_a_model(&self) -> bool {
        self.model.is_some()
    }

    pub(crate) fn describe(&self) -> Option<String> {
        let model = self.model.as_ref().map(|model| format!("model {model}"));
        let effort = self
            .effort
            .as_ref()
            .map(|effort| format!("effort {effort}"));
        let words: Vec<String> = model.into_iter().chain(effort).collect();
        (!words.is_empty()).then(|| words.join(", "))
    }
}

fn check_model(model: &str) -> Result<()> {
    ensure!(
        !model.is_empty(),
        "The model is empty: leave it out for the one the user has set"
    );
    ensure!(
        model.len() <= MAX_MODEL_BYTES,
        "No model has a name that long"
    );
    ensure!(
        !model.starts_with('-'),
        "A model cannot start with \"-\": the CLI would read it as an option"
    );
    ensure!(
        model.chars().all(|character| {
            character.is_ascii_alphanumeric() || MODEL_PUNCTUATION.contains(character)
        }),
        "A model name holds only letters, digits and {MODEL_PUNCTUATION}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use project::agent_server_store::{
        CLAUDE_CODE_AGENT_ID, CODEX_AGENT_ID, COPILOT_AGENT_ID, CURSOR_AGENT_ID, OPENCODE_AGENT_ID,
    };

    use super::*;

    fn some(value: &str) -> Option<String> {
        Some(value.to_string())
    }

    fn args(agent: &str, model: Option<&str>, effort: Option<&str>) -> Result<Vec<String>> {
        let model = model.map(str::to_string);
        let effort = effort.map(str::to_string);
        ModelChoice::new(agent, model, effort)?.launch_args(agent, false)
    }

    fn refusal(agent: &str, model: Option<&str>, effort: Option<&str>) -> String {
        match args(agent, model, effort) {
            Ok(args) => panic!("{agent} {model:?} {effort:?} was taken, as {args:?}"),
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn each_cli_is_given_its_own_flags() {
        let both = |agent| args(agent, Some("opus"), Some("high")).unwrap();
        assert_eq!(
            both(CLAUDE_CODE_AGENT_ID),
            ["--model", "opus", "--effort", "high"]
        );
        assert_eq!(
            both(COPILOT_AGENT_ID),
            ["--model", "opus", "--effort", "high"]
        );
        assert_eq!(
            both(CODEX_AGENT_ID),
            ["--model", "opus", "-c", "model_reasoning_effort=high"]
        );
        assert_eq!(
            args(OPENCODE_AGENT_ID, Some("anthropic/claude-opus-4-1"), None).unwrap(),
            ["--model", "anthropic/claude-opus-4-1"]
        );
        assert_eq!(
            args(CLAUDE_CODE_AGENT_ID, Some("claude-opus-4-1[1m]"), None).unwrap(),
            ["--model", "claude-opus-4-1[1m]"]
        );
        for agent in [CLAUDE_CODE_AGENT_ID, CURSOR_AGENT_ID] {
            assert!(args(agent, None, None).unwrap().is_empty());
        }
    }

    #[test]
    fn what_a_cli_cannot_be_given_is_refused_and_not_dropped() {
        let effort = refusal(OPENCODE_AGENT_ID, None, Some("high"));
        assert!(effort.contains("no launch flag for effort"), "{effort}");
        let version_two = ModelChoice::new(OPENCODE_AGENT_ID, some("a/b"), None)
            .unwrap()
            .launch_args(OPENCODE_AGENT_ID, true)
            .unwrap_err()
            .to_string();
        assert!(version_two.contains("OpenCode 2"), "{version_two}");
        let other = refusal(CURSOR_AGENT_ID, Some("opus"), None);
        assert!(other.contains("no launch flag"), "{other}");
        // Claude Code takes no "minimal", and would go on without saying so.
        let level = refusal(CLAUDE_CODE_AGENT_ID, None, Some("minimal"));
        assert!(level.contains("low, medium, high"), "{level}");
        for effort in ["", "-x", "high\n", "very high"] {
            for agent in [CLAUDE_CODE_AGENT_ID, CODEX_AGENT_ID, COPILOT_AGENT_ID] {
                refusal(agent, None, Some(effort));
            }
        }
    }

    #[test]
    fn a_model_that_could_pass_for_something_else_is_refused() {
        let long = "m".repeat(500);
        for model in [
            "",
            "-p",
            "--dangerously-skip-permissions",
            "a\nb",
            "a\0b",
            "a\u{1b}[0m",
            "opus & calc",
            "%PATH%",
            "a b",
            "x\"y",
            &long,
        ] {
            refusal(CLAUDE_CODE_AGENT_ID, Some(model), None);
        }
    }

    #[test]
    fn a_choice_says_what_it_is() {
        let choice = ModelChoice::new(CLAUDE_CODE_AGENT_ID, some("opus"), some("high")).unwrap();
        assert_eq!(choice.describe().unwrap(), "model opus, effort high");
        assert_eq!(ModelChoice::default().describe(), None);
    }
}
