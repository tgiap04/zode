//! An agent read from another tool's files has a row only once it is set up.

use gpui::{AppContext as _, TestAppContext, UpdateGlobal as _};
use workspace::{StatusBarSettings, item::Settings as _};

use super::{AgentUsageStore, tests::init_settings};
use crate::{
    status_bar_items::TOGGLEABLE_ITEMS,
    usage_machine::Machine,
    usage_schedule::Plan,
    usage_test_cli::{FakeKeyring, FakePrograms},
    usage_test_keychain::MemoryKeychain,
};

#[gpui::test]
async fn an_agent_that_is_not_installed_has_no_row(cx: &mut TestAppContext) {
    init_settings(cx);
    cx.update(|cx| {
        cx.set_http_client(http_client::FakeHttpClient::with_404_response());
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                let status_bar = content.status_bar.get_or_insert_default();
                for item in TOGGLEABLE_ITEMS {
                    (item.write)(status_bar, true);
                }
            });
        });
    });
    MemoryKeychain::install(cx);
    let home = tempfile::tempdir().unwrap();
    let programs = std::sync::Arc::new(FakePrograms::default());
    let keyring = std::sync::Arc::new(FakeKeyring::default());
    let machine = Machine::test(home.path(), &[])
        .with_programs(programs.programs())
        .with_keyring(keyring.keyring());
    let store = cx.new(|_| {
        let mut store = AgentUsageStore::test_new();
        store.stand_in_machine(machine);
        store
    });

    store.update(cx, |store, cx| {
        let agents = store.shown_agents(StatusBarSettings::get_global(cx));
        store.read(Plan { agents, full: true }, true, false, cx);
    });
    cx.run_until_parked();

    // Each was asked, and found nothing.
    for name in ["grok", "kimi", "muse"] {
        assert!(
            programs.looked_for().iter().any(|asked| asked == name),
            "{name}"
        );
    }
    assert_eq!(programs.runs(), Vec::<String>::new());
    assert_eq!(keyring.asked(), Vec::<&str>::new());
    store.read_with(cx, |store, _| {
        let sources = store.source_states();
        for agent in ["grok", "kimi", "muse", "mistral-vibe"] {
            let source = sources
                .iter()
                .find(|source| source.agent.as_ref() == agent)
                .unwrap_or_else(|| panic!("{agent} has no source"));
            assert!(source.absent, "{agent}");
        }
    });
}
