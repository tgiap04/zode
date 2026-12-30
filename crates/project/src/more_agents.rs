//! The long tail of terminal agents: CLIs this editor opens like any other,
//! listed in its menus only once they are installed.
//!
//! Every row was taken from the vendor's own docs or package registry. None
//! has been run against its `--help` here, so none records a flag that skips
//! permission prompts, a one-off print mode or an update command: a wrong
//! guess at the first would start an agent that acts without asking.
//!
//! `prime-agent`, `zcode` and `jcode` are names somebody else holds on npm;
//! never offer those packages as an install line.

use std::sync::LazyLock;

use collections::HashSet;
use parking_lot::RwLock;

use crate::agent_server_store::{BUILTIN_AGENTS, BuiltinAgent, locate_binary};

struct Row {
    id: &'static str,
    display_name: &'static str,
    binary: &'static str,
    docs_url: &'static str,
    install_unix: &'static str,
    install_windows: &'static str,
    launch_args: &'static [&'static str],
}

const fn row(row: Row) -> BuiltinAgent {
    BuiltinAgent {
        id: row.id,
        display_name: row.display_name,
        binary: row.binary,
        docs_url: row.docs_url,
        install_unix: row.install_unix,
        install_windows: row.install_windows,
        bypass_flag: None,
        // Nobody checked what makes any of these ask.
        ask_first: None,
        print_mode: None,
        update_command: None,
        launch_args: row.launch_args,
    }
}

/// An agent npm installs under one name on every platform.
const fn npm(
    id: &'static str,
    display_name: &'static str,
    binary: &'static str,
    install: &'static str,
    docs_url: &'static str,
) -> BuiltinAgent {
    row(Row {
        id,
        display_name,
        binary,
        docs_url,
        install_unix: install,
        install_windows: install,
        launch_args: &[],
    })
}

/// An agent with a shell installer and a PowerShell one.
const fn script(
    id: &'static str,
    display_name: &'static str,
    binary: &'static str,
    install_unix: &'static str,
    install_windows: &'static str,
    docs_url: &'static str,
) -> BuiltinAgent {
    row(Row {
        id,
        display_name,
        binary,
        docs_url,
        install_unix,
        install_windows,
        launch_args: &[],
    })
}

pub const MORE_AGENTS: &[BuiltinAgent] = &[
    script(
        "grok",
        "Grok",
        "grok",
        "curl -fsSL https://x.ai/cli/install.sh | bash",
        "irm https://x.ai/cli/install.ps1 | iex",
        "https://x.ai/cli",
    ),
    script(
        "muse",
        "Muse Code",
        "muse",
        "curl -fsSL https://dev.meta.ai/install.sh | bash",
        "irm https://dev.meta.ai/install.ps1 | iex",
        "https://dev.meta.ai/docs/muse-code",
    ),
    script(
        "omp",
        "OMP",
        "omp",
        "curl -fsSL https://omp.sh/install | sh",
        "irm https://omp.sh/install.ps1 | iex",
        "https://omp.sh",
    ),
    script(
        "prime-agent",
        "Prime Agent",
        "prime-agent",
        "curl -fsSL https://app.primeintellect.ai/prime-agent/install.sh | sh",
        "irm https://app.primeintellect.ai/prime-agent/install.ps1 | iex",
        "https://github.com/PrimeIntellect-ai/prime-agent",
    ),
    script(
        "ante",
        "Ante",
        "ante",
        "curl -fsSL https://ante.run/install.sh | bash",
        "echo 'Ante runs on Windows only inside WSL'",
        "https://github.com/AntigmaLabs/ante-preview",
    ),
    script(
        "aider",
        "Aider",
        "aider",
        "curl -LsSf https://aider.chat/install.sh | sh",
        "irm https://aider.chat/install.ps1 | iex",
        "https://aider.chat/docs/",
    ),
    npm(
        "kilo",
        "Kilo Code",
        "kilo",
        "npm install -g @kilocode/cli",
        "https://kilo.ai/docs/cli",
    ),
    row(Row {
        id: "kiro",
        display_name: "Kiro",
        binary: "kiro-cli",
        docs_url: "https://kiro.dev/docs/cli/",
        install_unix: "curl -fsSL https://cli.kiro.dev/install | bash",
        install_windows: "irm https://cli.kiro.dev/install.ps1 | iex",
        launch_args: &["chat", "--tui"],
    }),
    npm(
        "crush",
        "Crush",
        "crush",
        "npm install -g @charmland/crush",
        "https://github.com/charmbracelet/crush",
    ),
    npm(
        "auggie",
        "Auggie",
        "auggie",
        "npm install -g @augmentcode/auggie",
        "https://docs.augmentcode.com/cli/overview",
    ),
    npm(
        "autohand",
        "Autohand Code",
        "autohand",
        "npm install -g autohand-cli",
        "https://github.com/autohandai/code-cli",
    ),
    npm(
        "cline",
        "Cline",
        "cline",
        "npm install -g cline",
        "https://docs.cline.bot/cline-cli/overview",
    ),
    npm(
        "codebuddy",
        "CodeBuddy",
        "codebuddy",
        "npm install -g @tencent-ai/codebuddy-code",
        "https://www.codebuddy.ai/cli",
    ),
    npm(
        "freebuff",
        "Freebuff",
        "freebuff",
        "npm install -g freebuff",
        "https://freebuff.com/cli",
    ),
    npm(
        "command-code",
        "Command Code",
        "command-code",
        "npm install -g command-code",
        "https://commandcode.ai/docs/quickstart",
    ),
    npm(
        "reasonix",
        "Reasonix",
        "reasonix",
        "npm install -g reasonix",
        "https://github.com/esengine/DeepSeek-Reasonix",
    ),
    npm(
        "continue",
        "Continue",
        "cn",
        "npm install -g @continuedev/cli",
        "https://docs.continue.dev/cli/quickstart",
    ),
    script(
        "devin",
        "Devin",
        "devin",
        "curl -fsSL https://cli.devin.ai/install.sh | bash",
        "irm https://cli.devin.ai/install.ps1 | iex",
        "https://devin.ai/cli",
    ),
    script(
        "kimi",
        "Kimi Code",
        "kimi",
        "curl -fsSL https://code.kimi.com/kimi-code/install.sh | bash",
        "irm https://code.kimi.com/kimi-code/install.ps1 | iex",
        "https://www.kimi.com/code/docs/en/kimi-code-cli/getting-started.html",
    ),
    script(
        "mistral-vibe",
        "Mistral Vibe",
        "vibe",
        "curl -LsSf https://mistral.ai/vibe/install.sh | bash",
        "uv tool install --python 3.14 mistral-vibe",
        "https://github.com/mistralai/mistral-vibe",
    ),
    npm(
        "mimo-code",
        "MiMo Code",
        "mimo",
        "npm install -g @mimo-ai/cli",
        "https://mimo.xiaomi.com/coder",
    ),
    npm(
        "minimax-code",
        "MiniMax Code",
        "mcode",
        "npm install -g @minimax-ai/code",
        "https://agent.minimax.io/download",
    ),
    npm(
        "qoder",
        "Qoder CLI",
        "qodercli",
        "npm install -g @qoder-ai/qodercli",
        "https://docs.qoder.com/cli/overview",
    ),
    npm(
        "openclaude",
        "OpenClaude",
        "openclaude",
        "npm install -g @gitlawb/openclaude",
        "https://github.com/Twigpine/openclaude",
    ),
    row(Row {
        id: "rovo",
        display_name: "Rovo Dev",
        binary: "acli",
        docs_url: "https://support.atlassian.com/rovo/docs/install-and-run-rovo-dev-cli-on-your-device/",
        install_unix: "brew tap atlassian/homebrew-acli && brew install acli",
        // Atlassian's own line saves it where the terminal is, which is the
        // user's project. This folder is theirs and on Windows' default `PATH`.
        install_windows: "irm https://acli.atlassian.com/windows/latest/acli_windows_amd64/acli.exe -OutFile \"$env:LOCALAPPDATA\\Microsoft\\WindowsApps\\acli.exe\"",
        launch_args: &["rovodev", "run"],
    }),
    row(Row {
        id: "hermes",
        display_name: "Hermes",
        binary: "hermes",
        docs_url: "https://hermes-agent.nousresearch.com/docs/",
        install_unix: "curl -fsSL https://hermes-agent.nousresearch.com/install.sh | bash",
        install_windows: "irm https://hermes-agent.nousresearch.com/install.ps1 | iex",
        launch_args: &["--tui"],
    }),
    npm(
        "openclaw",
        "OpenClaw",
        "openclaw",
        "npm install -g openclaw",
        "https://github.com/openclaw/openclaw",
    ),
];

/// Which of [`MORE_AGENTS`] were on the `PATH` when it was last searched.
/// Menus are built on the main thread and cannot search it themselves.
static INSTALLED: LazyLock<RwLock<HashSet<&'static str>>> = LazyLock::new(RwLock::default);

/// Searches the `PATH` for the CLIs in [`MORE_AGENTS`]. Blocking: one search
/// per agent, so it belongs on a background thread.
pub fn refresh_installed_agents() {
    let found = MORE_AGENTS
        .iter()
        .filter(|agent| locate_binary(agent.binary, None, false).is_some())
        .map(|agent| agent.id)
        .collect();
    *INSTALLED.write() = found;
}

/// The agents a menu offers: every one in [`BUILTIN_AGENTS`], then those in
/// [`MORE_AGENTS`] that are installed on this machine.
pub fn offered_agents() -> impl Iterator<Item = &'static BuiltinAgent> {
    let installed = INSTALLED.read().clone();
    BUILTIN_AGENTS.iter().chain(
        MORE_AGENTS
            .iter()
            .filter(move |agent| installed.contains(agent.id)),
    )
}

/// Every agent this editor can open, installed or not.
pub fn known_agents() -> impl Iterator<Item = &'static BuiltinAgent> {
    BUILTIN_AGENTS.iter().chain(MORE_AGENTS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_server_store::builtin_agent;

    #[test]
    fn every_known_agent_is_found_by_its_own_id() {
        let mut seen = std::collections::HashSet::new();
        for agent in known_agents() {
            assert!(seen.insert(agent.id), "duplicate id {}", agent.id);
            assert_eq!(
                builtin_agent(agent.id).map(|found| found.binary),
                Some(agent.binary)
            );
        }
    }

    #[test]
    fn an_unchecked_agent_never_offers_to_skip_its_prompts() {
        for agent in MORE_AGENTS {
            assert!(agent.bypass_flag.is_none(), "{}", agent.id);
            assert!(agent.print_mode.is_none(), "{}", agent.id);
        }
    }

    #[test]
    fn install_lines_are_one_line_and_docs_are_https() {
        for agent in MORE_AGENTS {
            assert!(agent.docs_url.starts_with("https://"), "{}", agent.id);
            for command in [agent.install_unix, agent.install_windows] {
                assert!(!command.trim().is_empty(), "{}", agent.id);
                assert!(!command.contains(['\n', '\r']), "{}", agent.id);
            }
        }
    }

    #[test]
    fn nothing_is_downloaded_into_the_folder_the_terminal_is_in() {
        for agent in MORE_AGENTS {
            if let Some((_, target)) = agent.install_windows.split_once("-OutFile ") {
                assert!(target.starts_with("\"$env:"), "{}: {target}", agent.id);
            }
        }
    }

    #[test]
    fn names_held_by_strangers_on_npm_are_not_installed_from_it() {
        for agent in MORE_AGENTS {
            for taken in ["prime-agent", "zcode", "jcode"] {
                assert_ne!(agent.install_unix, format!("npm install -g {taken}"));
                assert_ne!(agent.install_windows, format!("npm install -g {taken}"));
            }
        }
    }

    #[test]
    fn a_menu_leaves_out_an_agent_that_is_not_installed() {
        *INSTALLED.write() = HashSet::from_iter(["aider"]);
        let offered: Vec<_> = offered_agents().map(|agent| agent.id).collect();
        assert_eq!(offered.len(), BUILTIN_AGENTS.len() + 1);
        assert_eq!(offered.last(), Some(&"aider"));
        INSTALLED.write().clear();
    }
}
