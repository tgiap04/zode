use chrono::Utc;
use project::AgentId;

use super::*;
use crate::{
    Outcome, SourceState, UsageWindow, WindowKind,
    usage_chips::{ChipWidth, chip, tests::detailed},
};

fn folded(agent: &str, percent: u8) -> Chip {
    let mut source = SourceState::new(AgentId::new(agent.to_string()));
    source.apply(
        Outcome::Windows(
            vec![UsageWindow {
                percent,
                resets_at: None,
                label: None,
                kind: WindowKind::Session,
                short_of_full: false,
            }]
            .into(),
        ),
        Utc::now(),
    );
    chip(&source, &detailed(), Utc::now(), ChipWidth::Headline).expect("a chip")
}

#[test]
fn the_pill_s_tooltip_names_every_agent_it_stands_for() {
    let chips = [
        folded(project::CLAUDE_CODE_AGENT_ID, 64),
        folded(project::CODEX_AGENT_ID, 3),
    ];
    assert_eq!(also(chips.iter()), "Also: Claude 64% used, Codex 3% used");
}
