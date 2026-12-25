//! A test build reads nothing of the machine it runs on: a store that was not
//! given stand-ins starts no reader, whatever is switched on.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use gpui::{AppContext as _, TestAppContext, UpdateGlobal as _};
use http_client::{AsyncBody, FakeHttpClient, Response};
use workspace::{StatusBarSettings, item::Settings as _};

use super::{AgentUsageStore, tests::init_settings};
use crate::{
    status_bar_items::TOGGLEABLE_ITEMS, usage_parts::started, usage_schedule::Plan,
    usage_test_keychain::MemoryKeychain,
};

#[gpui::test]
async fn a_store_given_no_stand_ins_starts_no_reader(cx: &mut TestAppContext) {
    init_settings(cx);
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = requests.clone();
    let server = FakeHttpClient::create(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        async { Ok(Response::builder().status(404).body(AsyncBody::empty())?) }
    });
    cx.update(|cx| {
        cx.set_http_client(server);
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                let status_bar = content.status_bar.get_or_insert_default();
                for item in TOGGLEABLE_ITEMS {
                    (item.write)(status_bar, true);
                }
            });
        });
    });
    let keychain = MemoryKeychain::install(cx);
    let store = cx.new(|_| AgentUsageStore::test_new());
    started::take();

    let asked = store.update(cx, |store, cx| {
        let agents = store.shown_agents(StatusBarSettings::get_global(cx));
        let asked = agents.len();
        store.read(Plan { agents, full: true }, true, false, cx);
        asked
    });
    cx.run_until_parked();

    assert!(
        asked > 2,
        "every toggle is on, so more than two agents are asked"
    );
    assert_eq!(started::take(), Vec::<&str>::new());
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    assert_eq!(keychain.reads.load(Ordering::SeqCst), 0);
    store.read_with(cx, |store, _| {
        assert!(!store.is_fetching(), "the read ends");
        for source in store.source_states() {
            assert!(
                source.windows.is_empty() && source.balance.is_none(),
                "{} shows numbers",
                source.agent
            );
        }
    });
}
