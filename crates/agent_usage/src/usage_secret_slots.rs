//! One place for each secret: what is held of it in memory, and the queue that
//! keeps what is asked of it in order.

use i18n::mark;
use std::collections::HashMap;

use anyhow::{Context as _, Result};
use futures::{FutureExt as _, channel::oneshot, future::Shared};
use gpui::{App, AsyncApp, Global, Task};

use crate::usage_secrets::Secret;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Id {
    pub(crate) agent: &'static str,
    pub(crate) name: &'static str,
}

#[derive(Default)]
pub(crate) enum Held {
    #[default]
    Unread,
    /// What the entries of this generation gave.
    Value { generation: String, value: Secret },
    /// The store did not give it. Asked again at each poll, a prompt would
    /// come back for ever, so only a person's press asks again.
    Refused,
}

#[derive(Default)]
pub(crate) struct Slot {
    pub(crate) held: Held,
    /// The last thing asked of this secret, which the next one waits for.
    last: Option<Shared<Task<()>>>,
}

#[derive(Default)]
pub(crate) struct Slots(HashMap<Id, Slot>);

impl Global for Slots {}

pub(crate) fn slot(id: Id, cx: &mut App) -> &mut Slot {
    cx.default_global::<Slots>().0.entry(id).or_default()
}

pub(crate) fn hold(id: Id, held: Held, cx: &mut AsyncApp) {
    cx.update(|cx| slot(id, cx).held = held);
}

/// Does `work` once everything asked of the same secret before it is done, so
/// that no read sees half of a save and two saves do not mix. It runs to its
/// end even where the caller stops waiting.
pub(crate) async fn in_turn<Answer: 'static>(
    id: Id,
    cx: &AsyncApp,
    work: impl AsyncFnOnce(&mut AsyncApp) -> Result<Answer> + 'static,
) -> Result<Answer> {
    let (answer, answered) = oneshot::channel();
    cx.update(|cx| {
        let before = slot(id, cx).last.take();
        let turn = cx
            .spawn(async move |cx| {
                if let Some(before) = before {
                    before.await;
                }
                // Refused only where the caller no longer waits.
                answer.send(work(cx).await).ok();
            })
            .shared();
        slot(id, cx).last = Some(turn);
    });
    answered
        .await
        .context(mark("the credential store was not asked"))?
}

/// A person pressed refresh, for `agent` or for everything: a secret the store
/// did not give may be asked for again.
pub(crate) fn ask_again(agent: Option<&str>, cx: &mut App) {
    for (id, slot) in &mut cx.default_global::<Slots>().0 {
        if agent.is_none_or(|agent| agent == id.agent) && matches!(slot.held, Held::Refused) {
            slot.held = Held::Unread;
        }
    }
}

/// Drops what is held in memory, as closing Zode would.
#[cfg(test)]
pub(crate) fn forget_held(cx: &mut App) {
    cx.set_global(Slots::default());
}

/// What this process holds, set aside so that a test can act as another one.
#[cfg(test)]
pub(crate) fn take_held(cx: &mut App) -> Slots {
    std::mem::take(cx.default_global::<Slots>())
}
