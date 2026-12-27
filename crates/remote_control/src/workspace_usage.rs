//! The usage of the computer's agents, for a paired device to look at: the
//! last numbers read of each account's quotas, which are the ones the status
//! bar goes by. Nothing is asked of anybody for a device.

use agent_usage::{ReadingSeries, any_usage_shown, readings};
use gpui::{App, AppContext as _, Task};
use remote_relay_protocol::{AccountUsage, UsageWindow};
use workspace::{StatusBarSettings, item::Settings as _};

/// Whether the status bar shows any usage, and what is known of each account.
pub(crate) fn read(now: i64, cx: &mut App) -> Task<(bool, Vec<AccountUsage>)> {
    if !any_usage_shown(StatusBarSettings::get_global(cx)) {
        return Task::ready((false, Vec::new()));
    }
    let series = readings(cx);
    cx.background_spawn(async move { (true, accounts(series.await, now)) })
}

/// The last reading of each quota, by account, in the order they are named. A
/// quota that has reset since it was read is left out: what was used of it
/// says nothing about what is used now.
pub(crate) fn accounts(series: Vec<ReadingSeries>, now: i64) -> Vec<AccountUsage> {
    let mut accounts: Vec<(String, AccountUsage)> = Vec::new();
    for series in series {
        let Some(last) = series.points.last() else {
            continue;
        };
        if last.2.is_some_and(|resets_at| resets_at <= now) {
            continue;
        }
        let window = UsageWindow {
            name: series.window.to_string(),
            used_percent: last.1.min(100),
            read_at: last.0,
            resets_at: last.2,
        };
        let host = series.host.map(|host| host.to_string());
        let agent = series.agent.to_string();
        let key = series.account_key.to_string();
        let known = accounts.iter_mut().find(|(known_key, known)| {
            *known_key == key && known.agent == agent && known.host == host
        });
        match known {
            Some((_, known)) => known.windows.push(window),
            None => accounts.push((
                key,
                AccountUsage {
                    agent,
                    account: series.account.map(|account| account.to_string()),
                    host,
                    windows: vec![window],
                },
            )),
        }
    }
    accounts.into_iter().map(|(_, account)| account).collect()
}
