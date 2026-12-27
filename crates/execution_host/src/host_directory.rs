use anyhow::{Context as _, Result, anyhow};
use gpui::{App, Entity, Task};
use i18n::tr_message;
use remote::{RelayConnectionOptions, RemoteClient, RemoteConnectionOptions};
use remote_relay_client::{RelayHost, RelayInitiator};

/// Where the machines a project can run on come from, and how to reach one.
pub trait HostDirectory: 'static {
    fn hosts(&self, cx: &mut App) -> Task<Result<Vec<RelayHost>>>;
    fn connect(
        &self,
        options: RelayConnectionOptions,
        cx: &mut App,
    ) -> Task<Result<Entity<RemoteClient>>>;
}

/// The other Zodes on this account, reached through the relay.
pub struct RelayHostDirectory;

impl HostDirectory for RelayHostDirectory {
    fn hosts(&self, cx: &mut App) -> Task<Result<Vec<RelayHost>>> {
        match RelayInitiator::get_or_create(cx) {
            Ok(initiator) => initiator.update(cx, |initiator, cx| initiator.hosts(cx)),
            Err(error) => Task::ready(Err(error)),
        }
    }

    fn connect(
        &self,
        options: RelayConnectionOptions,
        cx: &mut App,
    ) -> Task<Result<Entity<RemoteClient>>> {
        let host_name = options.host_name.clone();
        let connecting =
            remote_connection::connect_in_background(RemoteConnectionOptions::Relay(options), cx);
        cx.spawn(async move |_| {
            connecting
                .await
                .with_context(|| format!("connecting to {host_name}"))?
                .ok_or_else(|| {
                    anyhow!(tr_message!(
                        "connecting to {host_name} was cancelled",
                        host_name
                    ))
                })
        })
    }
}
