//! The lists of agents kept by hand beside the one table.

use std::collections::BTreeSet;

use project::{CLAUDE_CODE_AGENT_ID, CODEX_AGENT_ID};

use crate::{usage_order::TIE_ORDER, usage_row_refresh::REFRESHABLE, usage_store::LocalAgent};

fn known() -> BTreeSet<&'static str> {
    [CLAUDE_CODE_AGENT_ID, CODEX_AGENT_ID]
        .into_iter()
        .chain(LocalAgent::ALL.map(|agent| agent.row().id))
        .collect()
}

#[test]
fn every_agent_of_the_table_has_a_place_in_the_order() {
    assert_eq!(TIE_ORDER.into_iter().collect::<BTreeSet<_>>(), known());
    assert_eq!(TIE_ORDER.len(), known().len(), "none is named twice");
}

/// Those left out are Gemini, MiniMax, Muse and Mistral Vibe, as in Orca.
#[test]
fn what_offers_a_refresh_is_an_agent_of_the_table() {
    let refreshable: BTreeSet<_> = REFRESHABLE.into_iter().collect();
    assert!(refreshable.is_subset(&known()), "{refreshable:?}");
    assert_eq!(known().len() - refreshable.len(), 4);
}
