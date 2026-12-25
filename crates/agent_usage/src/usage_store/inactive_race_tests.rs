//! A list of accounts that was being made while the account was changed.

use agent_toolkit::accounts::Provider;
use gpui::{AppContext as _, TestAppContext};

use super::*;

#[gpui::test]
fn a_list_made_before_a_change_of_account_is_made_again(cx: &mut TestAppContext) {
    let store = cx.new(|_| AgentUsageStore::test_new());
    let chosen = Listing {
        accounts: Vec::new(),
        selected: Some("chosen".into()),
    };
    let before = Listing::default();

    store.update(cx, |store, cx| {
        let looked = Pass {
            changes: store.others[0].changes,
            denials: store.holds.denials(),
        };
        store.others[0].listing = Some(chosen.clone());
        store.follow_listed_accounts(cx);

        let next = store.next_account(Provider::Claude, before, looked, cx);

        assert!(matches!(next, Next::Relist));
        assert_eq!(store.others[0].listing.as_ref(), Some(&chosen));
    });
}
