//! Asks for today's spend when a read says an agent bills an API key.

use agent_toolkit::accounts::Provider;
use chrono::Local;
use gpui::{AppContext as _, Context};

use super::{AgentUsageStore, UsageHost, provider_index};
use crate::api_spend::{ApiSpend, day_of, start_of_day};

impl AgentUsageStore {
    /// Reads today's spend for `provider` where its source now says it bills
    /// an API key. Only this machine's logs are here to be read.
    pub(super) fn follow_api_spend(&mut self, provider: Provider, cx: &mut Context<Self>) {
        let index = provider_index(provider);
        if !Self::may_read_usage()
            || !matches!(self.host, UsageHost::ThisMachine)
            || !self.bills_a_key(index)
            || self.spend_reads.in_flight[index]
        {
            return;
        }
        self.spend_reads.in_flight[index] = true;
        let now = self.now(cx);
        let day = day_of(now, &Local);
        let reader = self.spend_reads.reader.clone();
        let read = cx.background_spawn(reader(provider, start_of_day(now, &Local)));
        // However long it takes: a first scan of a long history is slow, and
        // what it found still stands if the day and the sign-in do.
        cx.spawn(async move |this, cx| {
            let spent = read.await;
            this.update(cx, |this, cx| {
                this.spend_reads.in_flight[index] = false;
                this.take_spend(index, ApiSpend::of(&spent, day), cx);
            })
            .ok();
        })
        .detach();
    }

    fn bills_a_key(&self, index: usize) -> bool {
        self.sources[index]
            .failure
            .as_ref()
            .is_some_and(|failure| failure.api_key_billing)
    }

    /// Keeps `spend` unless the sign-in or the day moved on while it was read.
    fn take_spend(&mut self, index: usize, spend: ApiSpend, cx: &mut Context<Self>) {
        if self.bills_a_key(index) && spend.day == day_of(self.now(cx), &Local) {
            self.sources[index].api_spend = Some(spend);
            cx.notify();
        }
    }
}
