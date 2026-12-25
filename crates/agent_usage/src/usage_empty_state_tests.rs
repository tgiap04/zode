use agent_toolkit::accounts::{Accounts, Provider};
use chrono::Utc;
use project::AgentId;

use super::*;
use crate::{Outcome, UsageWindow, WindowKind, claude, usage_chips::tests::compact};

fn sources() -> [SourceState; 2] {
    let mut claude = SourceState::new(AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()));
    claude.apply(
        Outcome::from_claude(Err(claude::Unavailable::NoCredentials), None),
        Utc::now(),
    );
    let cursor = SourceState::new_absent(AgentId::new(project::CURSOR_AGENT_ID.to_string()));
    [claude, cursor]
}

fn offered(sources: &[SourceState], settings: &StatusBarSettings) -> bool {
    nothing_set_up(sources, settings, &compact(), &[], Utc::now(), true, false)
}

#[test]
fn nothing_is_set_up_only_once_every_agent_has_been_asked() {
    let settings = crate::tests::all_agents_shown();
    assert!(offered(&sources(), &settings));
    let now = Utc::now();
    assert!(!nothing_set_up(
        &sources(),
        &settings,
        &compact(),
        &[],
        now,
        false,
        false
    ));
    assert!(!nothing_set_up(
        &sources(),
        &settings,
        &compact(),
        &[],
        now,
        true,
        true
    ));

    let unread = [SourceState::new(AgentId::new(
        project::CODEX_AGENT_ID.to_string(),
    ))];
    assert!(!offered(&unread, &settings));
}

/// Signed in and switched off is set up all the same.
#[test]
fn an_agent_switched_off_still_counts_as_set_up() {
    let mut codex = SourceState::new(AgentId::new(project::CODEX_AGENT_ID.to_string()));
    codex.apply(
        Outcome::Windows(
            vec![UsageWindow {
                percent: 10,
                resets_at: None,
                label: None,
                kind: WindowKind::Session,
                short_of_full: false,
            }]
            .into(),
        ),
        Utc::now(),
    );
    let mut settings = crate::tests::all_agents_shown();
    settings.codex_usage_button = false;
    let [claude, cursor] = sources();
    assert!(!offered(&[claude.clone(), codex, cursor], &settings));
    assert!(offered(&[claude], &settings));
}

/// A key-billed sign-in with nothing to show is not set up, as far as usage
/// goes, until an account is saved for it.
#[test]
fn a_saved_account_counts_a_key_billed_sign_in_as_set_up() {
    let mut claude = SourceState::new(AgentId::new(project::CLAUDE_CODE_AGENT_ID.to_string()));
    claude.apply(
        Outcome::from_claude(Err(claude::Unavailable::RuntimeOverride), None),
        Utc::now(),
    );
    let claude = [claude];
    let settings = crate::tests::all_agents_shown();
    assert!(offered(&claude, &settings));

    let saved = [claude[0].agent.clone()];
    let options = ChipOptions {
        saved: &saved,
        ..compact()
    };
    assert!(!nothing_set_up(
        &claude,
        &settings,
        &options,
        &[],
        Utc::now(),
        true,
        false
    ));
}

#[test]
fn the_accounts_file_says_which_agents_have_one_saved() {
    let directory = tempfile::tempdir().expect("a temp folder");
    let file = directory.path().join("accounts.json");
    assert_eq!(
        saved_agents(&file).expect("no file is no accounts"),
        Vec::<AgentId>::new()
    );

    let mut accounts = Accounts::default();
    accounts.add(Provider::Codex, "work");
    agent_toolkit::store::save(&file, &accounts).expect("the file is written");
    assert_eq!(
        saved_agents(&file).expect("the file reads"),
        [AgentId::new(project::CODEX_AGENT_ID.to_string())]
    );
}

#[test]
fn with_every_agent_switched_off_nothing_is_offered() {
    let mut hidden = crate::tests::all_agents_shown();
    hidden.claude_usage_button = false;
    hidden.codex_usage_button = false;
    hidden.copilot_usage_button = false;
    hidden.antigravity_usage_button = false;
    hidden.opencode_go_usage_button = false;
    hidden.gemini_usage_button = false;
    hidden.cursor_usage_button = false;
    hidden.minimax_usage_button = false;
    hidden.zcode_usage_button = false;
    hidden.deepseek_usage_button = false;
    hidden.grok_usage_button = false;
    hidden.kimi_usage_button = false;
    hidden.mistral_vibe_usage_button = false;
    hidden.muse_usage_button = false;
    assert!(!offered(&sources(), &hidden));
}

/// An agent as a read leaves one that is switched off.
fn switched_off(agent: &str) -> SourceState {
    let mut source = SourceState::new(AgentId::new(agent.to_string()));
    source.apply(
        crate::usage_store::AgentUsageStore::disabled_outcome(),
        Utc::now(),
    );
    source
}

fn offered_with(sources: &[SourceState], signed_in: &[&str], saved: &[&str]) -> bool {
    let agents = |ids: &[&str]| {
        ids.iter()
            .map(|id| AgentId::new(id.to_string()))
            .collect::<Vec<_>>()
    };
    let saved = agents(saved);
    let mut settings = crate::tests::all_agents_shown();
    settings.codex_usage_button = false;
    let options = ChipOptions {
        saved: &saved,
        ..compact()
    };
    nothing_set_up(
        sources,
        &settings,
        &options,
        &agents(signed_in),
        Utc::now(),
        true,
        false,
    )
}

/// That a read said an agent is switched off says nothing of its sign-in.
#[test]
fn an_agent_switched_off_and_not_signed_in_does_not_hide_the_offer() {
    let [claude, cursor] = sources();
    let codex = switched_off(project::CODEX_AGENT_ID);
    assert!(offered_with(&[claude, codex, cursor], &[], &[]));
}

#[test]
fn an_agent_switched_off_but_signed_in_is_set_up() {
    let codex = switched_off(project::CODEX_AGENT_ID);
    let [claude, cursor] = sources();
    let all = [claude, codex, cursor];
    assert!(!offered_with(&all, &[project::CODEX_AGENT_ID], &[]));
    assert!(!offered_with(&all, &[], &[project::CODEX_AGENT_ID]));
    // Another agent's sign-in or account says nothing of this one's.
    assert!(offered_with(&all, &[project::CLAUDE_CODE_AGENT_ID], &[]));
}

/// An account saved in Zode is set up whatever the CLI in use says.
#[test]
fn a_saved_account_with_the_live_sign_in_gone_is_set_up() {
    let [claude, cursor] = sources();
    assert!(!offered_with(
        &[claude, cursor],
        &[],
        &[project::CLAUDE_CODE_AGENT_ID]
    ));
}

#[test]
fn a_sign_in_is_found_by_its_file_without_reading_it() {
    let directory = tempfile::tempdir().expect("a temp folder");
    let files = SetupFiles {
        accounts: directory.path().join("accounts.json"),
        claude_home: directory.path().join("claude"),
        codex_home: directory.path().join("codex"),
    };
    let signed_in = |files: &SetupFiles| {
        files
            .look()
            .signed_in
            .iter()
            .map(|agent| agent.as_ref().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(signed_in(&files), Vec::<String>::new());

    std::fs::create_dir_all(&files.claude_home).expect("a folder");
    std::fs::write(files.claude_home.join(".credentials.json"), "not json").expect("a file");
    assert_eq!(signed_in(&files), [project::CLAUDE_CODE_AGENT_ID]);

    std::fs::create_dir_all(&files.codex_home).expect("a folder");
    std::fs::write(files.codex_home.join("auth.json"), "").expect("a file");
    assert_eq!(
        signed_in(&files),
        [project::CLAUDE_CODE_AGENT_ID, project::CODEX_AGENT_ID]
    );
}
