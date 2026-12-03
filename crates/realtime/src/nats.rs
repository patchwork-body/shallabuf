use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use async_nats::{Client, ConnectOptions, Event};
use tokio::{
    sync::mpsc::{self, UnboundedReceiver},
    time::Instant,
};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::config::NatsConfig;

/// What the client reports about its connection, in the order it happened.
pub type ConnectionEvents = UnboundedReceiver<Event>;

/// Connects to NATS, retrying until it answers, for at most the configured connect timeout.
/// Failing is meant to be fatal:
/// the client will keep retrying in the background until the process exits.
///
/// # Errors
///
/// Returns an error if:
/// - the NATS address can't be used;
/// - NATS doesn't answer within the connect timeout;
pub async fn connect(config: &NatsConfig) -> anyhow::Result<(Client, ConnectionEvents)> {
    let (events_tx, mut events) = mpsc::unbounded_channel();

    let client = ConnectOptions::new()
        .connection_timeout(config.connect_timeout())
        .retry_on_initial_connect()
        .event_callback(move |event| {
            let _ = events_tx.send(event);
            std::future::ready(())
        })
        .connect(config.url())
        .await
        .context("connecting to NATS")?;

    let mut last_error = None;
    let deadline = Instant::now() + config.connect_timeout();

    loop {
        tokio::select! {
            () = tokio::time::sleep_until(deadline) => {
                bail!("no connection to NATS within the connect timeout, last error: {last_error:?}")
            }
            event = events.recv() => match event {
                Some(Event::Connected) => break,
                Some(Event::ClientError(e)) => {
                    last_error = Some(e);
                },
                Some(_) => {},
                None => bail!("the NATS client stopped before connecting"),
            }
        }
    }

    info!(url = config.url(), "connected to NATS");

    Ok((client, events))
}

/// Watches a connected client's events while the node runs.
#[derive(Debug)]
pub struct ConnectionWatcher {
    events: ConnectionEvents,
}

impl ConnectionWatcher {
    pub const fn new(events: ConnectionEvents) -> Self {
        Self { events }
    }

    /// Runs until shutdown, or until NATS has been unreachable for longer than `grace_period`.
    ///
    /// A shorter outage is absorbed: the client reconnects and subscribes again on its own.
    /// On failure, it cancels `shutdown_token`, so that the rest of the node stops too.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - NATS stays unreachable for longer than `grace_period`;
    /// - the client stops for good, which also ends every subscription;
    pub async fn run(
        mut self,
        grace_period: Duration,
        shutdown_token: CancellationToken,
    ) -> anyhow::Result<()> {
        // when the node gives up on NATS, while it's disconnected
        let mut deadline = None;
        let mut last_error = None;

        let watched = loop {
            tokio::select! {
                biased;

                () = shutdown_token.cancelled() => break Ok(()),
                // evaluated even while connected, but only polled while disconnected
                () = tokio::time::sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
                    break Err(anyhow!("NATS unreachable for longer than the grace period, last error: {last_error:?}"))
                }
                event = self.events.recv() => match event {
                    Some(Event::Disconnected) => {
                        if deadline.is_none() {
                            warn!(?grace_period, "disconnected from NATS, reconnecting");
                            deadline = Some(Instant::now() + grace_period);
                        }
                    }
                    Some(Event::Connected) => {
                        if deadline.take().is_some() {
                            info!("reconnected to NATS");
                        }

                        last_error = None;
                    }
                    Some(Event::ClientError(e)) => last_error = Some(e),
                    // updates were dropped: listeners repair the gap from the heartbeats
                    Some(Event::SlowConsumer(sid)) => {
                        warn!(sid, "NATS dropped updates for a subscription that fell behind");
                    }
                    Some(Event::ServerError(e)) => warn!(error = %e, "NATS reported an error"),
                    // the server is shutting down gracefully: a disconnect, then a reconnect elsewhere, follow
                    Some(Event::LameDuckMode) => info!("NATS server is shutting down, expecting to reconnect"),
                    Some(Event::Closed) | None => break Err(anyhow!("the NATS client stopped")),
                    Some(_) => {}
                },
            }
        };

        if watched.is_err() {
            // stop serving
            shutdown_token.cancel();
        }

        watched
    }
}

#[cfg(test)]
mod tests {
    use async_nats::{ClientError, Event};
    use tokio::{
        sync::mpsc::{self, UnboundedSender},
        task::JoinHandle,
        time::{Duration, Instant, sleep},
    };
    use tokio_util::sync::CancellationToken;

    use super::ConnectionWatcher;

    const GRACE_PERIOD: Duration = Duration::from_secs(10);

    /// A watcher fed by the returned sender, running until `shutdown_token` is cancelled.
    fn watcher(
        shutdown_token: &CancellationToken,
    ) -> (UnboundedSender<Event>, JoinHandle<anyhow::Result<()>>) {
        let (events_tx, events) = mpsc::unbounded_channel();
        let watcher = ConnectionWatcher::new(events);

        (
            events_tx,
            tokio::spawn(watcher.run(GRACE_PERIOD, shutdown_token.clone())),
        )
    }

    #[tokio::test(start_paused = true)]
    async fn gives_up_once_disconnected_for_the_grace_period() {
        let shutdown_token = CancellationToken::new();
        let (events, handle) = watcher(&shutdown_token);
        let started = Instant::now();

        events.send(Event::Disconnected).unwrap();
        events
            .send(Event::ClientError(ClientError::Other(
                "IO error".to_owned(),
            )))
            .unwrap();

        let err = handle.await.unwrap().unwrap_err();

        assert_eq!(started.elapsed(), GRACE_PERIOD);
        assert!(shutdown_token.is_cancelled(), "the node keeps serving");
        assert!(
            err.to_string()
                .contains("NATS unreachable for longer than the grace period"),
            "{err:#}"
        );
        assert!(err.to_string().contains("IO error"), "{err:#}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_reconnect_within_the_grace_period_keeps_the_node_running() {
        let shutdown_token = CancellationToken::new();
        let (events, handle) = watcher(&shutdown_token);

        events.send(Event::Disconnected).unwrap();
        sleep(GRACE_PERIOD / 2).await;
        events.send(Event::Connected).unwrap();
        sleep(GRACE_PERIOD * 3).await;

        assert!(!handle.is_finished());

        shutdown_token.cancel();
        handle.await.unwrap().unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn each_outage_gets_its_own_grace_period() {
        let shutdown_token = CancellationToken::new();
        let (events, handle) = watcher(&shutdown_token);
        let almost = GRACE_PERIOD * 9 / 10;

        events.send(Event::Disconnected).unwrap();
        sleep(almost).await;
        events.send(Event::Connected).unwrap();
        events.send(Event::Disconnected).unwrap();
        let second_outage_started = Instant::now();
        sleep(almost).await;

        // disconnected for longer than the grace period in total, but never in one go
        assert!(!handle.is_finished());

        let err = handle.await.unwrap().unwrap_err();

        assert_eq!(second_outage_started.elapsed(), GRACE_PERIOD, "{err:#}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_closed_client_is_fatal_at_once() {
        let shutdown_token = CancellationToken::new();
        let (events, handle) = watcher(&shutdown_token);
        let started = Instant::now();

        events.send(Event::Closed).unwrap();
        let err = handle.await.unwrap().unwrap_err();

        assert_eq!(started.elapsed(), Duration::ZERO);
        assert!(shutdown_token.is_cancelled(), "the node keeps serving");
        assert!(
            err.to_string().contains("the NATS client stopped"),
            "{err:#}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_stops_it_even_while_disconnected() {
        let shutdown_token = CancellationToken::new();
        let (events, handle) = watcher(&shutdown_token);

        events.send(Event::Disconnected).unwrap();
        sleep(GRACE_PERIOD / 2).await;
        shutdown_token.cancel();

        handle.await.unwrap().unwrap();
    }
}
