//! Saves of one notebook file happen one at a time, however many tabs show it: a
//! split copy, the same file opened in another pane, a tab brought back after a
//! restart. The lock does not promise an order between those that wait for it, so
//! it is not what keeps an older text from replacing a newer one: each save checks
//! the version of the file's buffer when it has its turn.

use std::sync::{Arc, Weak};

use collections::HashMap;
use futures::lock::Mutex;
use gpui::{App, EntityId, Global};

#[derive(Default)]
struct SaveTurns(HashMap<EntityId, Weak<Mutex<()>>>);

impl Global for SaveTurns {}

/// The turn that every tab of the file in this buffer takes.
pub(super) fn save_turn_of(buffer: EntityId, cx: &mut App) -> Arc<Mutex<()>> {
    let turns = cx.default_global::<SaveTurns>();
    if let Some(turn) = turns.0.get(&buffer).and_then(Weak::upgrade) {
        return turn;
    }
    turns.0.retain(|_, turn| turn.strong_count() > 0);
    let turn = Arc::default();
    turns.0.insert(buffer, Arc::downgrade(&turn));
    turn
}
