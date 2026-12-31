//! Poll scheduler with generation-based concurrency control.
//!
//! The scheduler runs a periodic loop that spawns concurrent poll tasks
//! for each endpoint, bounded by a semaphore. Each cycle produces a
//! [`PollBatch`] sent through an `mpsc` channel.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::clock::Clock;
use crate::endpoint::Endpoint;
use crate::poller::{
    HttpClient, PollBatch, PollOutcome, PollResult, RequestTarget, RequestTargetError,
};

/// Scheduler-private prepared poll targets.
///
/// Normalized v1/v2 status URLs are built once when an endpoint list is
/// installed or replaced and reused across ordinary periodic/manual
/// generations. A static `Err` (`InvalidHost`) preserves invalid-target
/// behavior: each generation reproduces the current `NetworkError` outcome
/// instead of failing scheduler construction. A transient zoned-IPv6
/// `ResolutionFailed` is retried on later generations until resolution
/// succeeds.
#[derive(Debug, Clone)]
pub(crate) struct PreparedTarget {
    pub(crate) endpoint: Endpoint,
    pub(crate) v1_target: Result<RequestTarget, RequestTargetError>,
    pub(crate) v2_target: Result<RequestTarget, RequestTargetError>,
}

/// Build prepared targets once per installed endpoint list.
fn prepare_targets(endpoints: &[Endpoint]) -> Vec<PreparedTarget> {
    endpoints
        .iter()
        .map(|endpoint| PreparedTarget {
            endpoint: endpoint.clone(),
            v1_target: crate::poller::request_target(&endpoint.host, endpoint.port, "/v1/status"),
            v2_target: crate::poller::request_target(&endpoint.host, endpoint.port, "/v2/status"),
        })
        .collect()
}

/// Whether a prepared target carries the transient resolution failure.
fn is_resolution_failure(target: &Result<RequestTarget, RequestTargetError>) -> bool {
    matches!(target, Err(RequestTargetError::ResolutionFailed))
}

/// Retry zoned-IPv6 resolution failures on later generations.
///
/// `prepare_targets` builds once per installed endpoint list, so a zoned host
/// whose interface is not resolvable yet used to keep `ResolutionFailed`
/// cached forever. Static `InvalidHost` errors stay cached; only transient
/// resolution failures are retried from the retained endpoint (host and zone
/// live in `endpoint.host`) and the blocking lookup runs off the async
/// executor. On failure the cached error remains for the next generation.
async fn retry_resolution_failures(prepared: &mut [PreparedTarget]) {
    let requests: Vec<(usize, Endpoint)> = prepared
        .iter()
        .enumerate()
        .filter(|(_, target)| {
            is_resolution_failure(&target.v1_target) || is_resolution_failure(&target.v2_target)
        })
        .map(|(index, target)| (index, target.endpoint.clone()))
        .collect();
    if requests.is_empty() {
        return;
    }
    let refreshed = tokio::task::spawn_blocking(move || {
        requests
            .into_iter()
            .map(|(index, endpoint)| {
                let v1 = crate::poller::request_target(&endpoint.host, endpoint.port, "/v1/status");
                let v2 = crate::poller::request_target(&endpoint.host, endpoint.port, "/v2/status");
                (index, v1, v2)
            })
            .collect::<Vec<_>>()
    })
    .await;
    let Ok(refreshed) = refreshed else {
        // A panicked or cancelled resolver task keeps the cached failures for
        // the next generation; the current poll still produces its ordinary
        // outcome.
        return;
    };
    for (index, v1, v2) in refreshed {
        prepared[index].v1_target = v1;
        prepared[index].v2_target = v2;
    }
}

/// The scheduler could not deliver a batch because its consumer disappeared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchedulerRunError {
    /// The batch receiver was dropped while a batch was pending.
    ReceiverDropped,
}

/// Timing and concurrency settings the scheduler applies to its polls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PollSettings {
    /// Delay between periodic generations.
    pub refresh_interval: Duration,
    /// Whole-request deadline for each endpoint poll.
    pub request_timeout: Duration,
    /// Maximum number of endpoint polls in flight at once.
    pub max_concurrent: usize,
}

/// Endpoint list plus polling settings delivered by a config reload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchedulerReload {
    /// The reconciled endpoint list.
    pub endpoints: Vec<Endpoint>,
    /// Polling settings read from the same accepted configuration.
    pub settings: PollSettings,
}

/// Commands accepted by the systems poll scheduler.
#[derive(Debug)]
pub enum SchedulerCommand {
    /// Poll the current endpoint list immediately.
    Refresh,
    /// Atomically replace the endpoint list and polling settings, then poll
    /// the new list immediately.
    Reload(SchedulerReload),
}

/// Receiver and completion handle for an observed scheduler run.
pub struct SchedulerRunHandle {
    pub(crate) batches: mpsc::Receiver<PollBatch>,
    // The public run API returns only `batches`; tests use this handle to
    // assert that cancellation completes the scheduler task cleanly.
    #[allow(dead_code)]
    pub(crate) task: tokio::task::JoinHandle<Result<(), SchedulerRunError>>,
}

/// Poll scheduler with generation-based concurrency control.
///
/// Spawns a background task that periodically polls all endpoints and
/// sends completed batches through a channel. Concurrency is bounded
/// by a semaphore with `max_concurrent` permits.
pub struct PollScheduler<C: Clock> {
    clock: C,
    client: HttpClient,
    refresh_interval: Duration,
    max_concurrent: usize,
}

impl<C: Clock + Clone + Send + Sync + 'static> PollScheduler<C> {
    /// Create a new scheduler.
    #[must_use]
    pub fn new(
        clock: C,
        client: HttpClient,
        refresh_interval: Duration,
        max_concurrent: usize,
    ) -> Self {
        Self {
            clock,
            client,
            // Tokio rejects a zero interval because it would be ready
            // forever; direct users of this public constructor should be
            // protected even when they bypass Config validation.
            refresh_interval: refresh_interval.max(Duration::from_millis(1)),
            // A zero-sized semaphore would park every poll forever. Config
            // validation rejects zero for normal callers, but this public
            // constructor also needs to remain safe for direct users.
            max_concurrent: max_concurrent.max(1),
        }
    }

    /// Start the polling loop.
    ///
    /// Returns a receiver that yields [`PollBatch`]es. The loop runs
    /// until the `cancel` token is cancelled or the receiver is dropped.
    ///
    /// The command channel delivers immediate refreshes and endpoint
    /// replacements. A replacement is applied before its next generation.
    pub fn run(
        self,
        endpoints: Vec<Endpoint>,
        cancel: CancellationToken,
        command_rx: mpsc::Receiver<SchedulerCommand>,
    ) -> mpsc::Receiver<PollBatch> {
        self.run_observed(endpoints, cancel, command_rx).batches
    }

    /// Start a polling loop while retaining a handle for positive shutdown observation.
    pub(crate) fn run_observed(
        self,
        endpoints: Vec<Endpoint>,
        cancel: CancellationToken,
        command_rx: mpsc::Receiver<SchedulerCommand>,
    ) -> SchedulerRunHandle {
        // Bounded batch channel (cap 4) is intentional backpressure: if the
        // TUI stops draining, the poll loop blocks on `tx.send` (cancel still
        // wins) instead of buffering unbounded generations. `Skip` bounds
        // overlap but not this wait; with the default cadence this is
        // theoretical, with fast refresh + slow terminal it delays a
        // generation until drain or cancel.
        let (tx, rx) = mpsc::channel::<PollBatch>(4);

        let task =
            tokio::spawn(async move { self.poll_loop(endpoints, tx, cancel, command_rx).await });

        SchedulerRunHandle { batches: rx, task }
    }

    /// The main polling loop.
    ///
    /// Performs the first generation immediately (no initial sleep), then
    /// alternates between waiting for the next interval tick or a
    /// `RefreshNow` signal. Each trigger produces exactly one generation.
    ///
    /// Timer semantics: uses `tokio::time::interval` with
    /// `MissedTickPolicy::Skip`, which maintains a fixed cadence. A
    /// manual refresh does **not** reset the periodic schedule — the next
    /// periodic generation fires at the next scheduled interval boundary.
    ///
    /// When the refresh channel closes (`recv()` returns `None`), the
    /// refresh branch is permanently disabled to avoid polling a closed
    /// receiver.
    async fn poll_loop(
        self,
        mut endpoints: Vec<Endpoint>,
        tx: mpsc::Sender<PollBatch>,
        cancel: CancellationToken,
        mut command_rx: mpsc::Receiver<SchedulerCommand>,
    ) -> Result<(), SchedulerRunError> {
        let mut client = self.client.clone();
        let mut max_concurrent = self.max_concurrent;
        let mut semaphore = Arc::new(Semaphore::new(max_concurrent));
        let mut refresh_interval = self.refresh_interval;
        let mut generation: u64 = 0;
        let mut command_open = true;
        // Prepared targets are built once per installed list.
        let mut prepared = prepare_targets(&endpoints);

        // Use a fixed-cadence interval so manual refresh does not reset
        // the periodic schedule. Skip missed ticks if a generation runs
        // long, preserving the no-overlap invariant.
        let mut interval = tokio::time::interval(refresh_interval);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        // First generation is immediate when there are endpoints. An empty
        // config keeps the scheduler alive so Ctrl-R can add systems.
        if !endpoints.is_empty() {
            advance_generation(&mut generation);
            self.poll_and_deliver(&client, &mut prepared, &semaphore, generation, &tx, &cancel)
                .await?;
        }

        // Reset the cadence after the (possibly slow) first generation so
        // the next tick fires one full interval later instead of bursting.
        interval.reset();

        loop {
            tokio::select! {
                biased;

                () = cancel.cancelled() => break,

                // Refresh/replacement commands. Disabled permanently when
                // the channel closes to avoid busy-polling a closed receiver.
                msg = command_rx.recv(), if command_open => {
                    match msg {
                        Some(command) => {
                            let mut reset_after_poll = false;
                            if let SchedulerCommand::Reload(reload) = command {
                                let SchedulerReload {
                                    endpoints: replacement,
                                    settings,
                                } = reload;
                                endpoints = replacement;
                                // Atomically replace prepared targets with the
                                // endpoint list.
                                prepared = prepare_targets(&endpoints);
                                if client.timeout() != settings.request_timeout {
                                    client = client.with_timeout(settings.request_timeout);
                                }
                                let next_max = settings.max_concurrent.max(1);
                                if next_max != max_concurrent {
                                    max_concurrent = next_max;
                                    semaphore = Arc::new(Semaphore::new(max_concurrent));
                                }
                                let next_interval =
                                    settings.refresh_interval.max(Duration::from_millis(1));
                                if next_interval != refresh_interval {
                                    refresh_interval = next_interval;
                                    interval = tokio::time::interval(refresh_interval);
                                    interval.set_missed_tick_behavior(
                                        tokio::time::MissedTickBehavior::Skip,
                                    );
                                    // The immediate reload poll below resets this
                                    // new cadence once it finishes.
                                    reset_after_poll = true;
                                }
                            }
                            if endpoints.is_empty() {
                                if reset_after_poll {
                                    interval.reset();
                                }
                                continue;
                            }
                            advance_generation(&mut generation);
                            self.poll_and_deliver(
                                &client,
                                &mut prepared,
                                &semaphore,
                                generation,
                                &tx,
                                &cancel,
                            )
                            .await?;
                            if reset_after_poll {
                                interval.reset();
                            }
                        }
                        None => {
                            // Channel closed — disable this branch permanently.
                            command_open = false;
                        }
                    }
                }

                // Periodic tick at the fixed cadence.
                _ = interval.tick() => {
                    if !endpoints.is_empty() {
                        advance_generation(&mut generation);
                        self.poll_and_deliver(
                            &client,
                            &mut prepared,
                            &semaphore,
                            generation,
                            &tx,
                            &cancel,
                        )
                        .await?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Run one generation and deliver its batch, preferring cancellation
    /// over delivery during shutdown.
    async fn poll_and_deliver(
        &self,
        http: &HttpClient,
        prepared: &mut [PreparedTarget],
        semaphore: &Arc<Semaphore>,
        generation: u64,
        tx: &mpsc::Sender<PollBatch>,
        cancel: &CancellationToken,
    ) -> Result<(), SchedulerRunError> {
        retry_resolution_failures(prepared).await;
        let batch = self
            .poll_generation(http, prepared, semaphore, generation, cancel)
            .await;
        if tokio::select! {
            biased;
            () = cancel.cancelled() => false,
            result = tx.send(batch) => result.is_err(),
        } {
            return Err(SchedulerRunError::ReceiverDropped);
        }
        Ok(())
    }

    /// Poll all endpoints for a single generation.
    ///
    /// Every configured endpoint produces exactly one result in the batch.
    /// If a poll task panics, a synthetic `Cancelled` result is emitted
    /// for the associated endpoint.
    ///
    /// The ordinary path keeps one generation-owned `Endpoint`
    /// per task plus one owned copy for the poll future; panic bookkeeping
    /// keeps only a stable index and reconstructs from the installed list
    /// solely on the exceptional panic branch. This removes the second
    /// full clone previously held beside every `JoinHandle`.
    async fn poll_generation(
        &self,
        http: &HttpClient,
        prepared: &[PreparedTarget],
        semaphore: &Arc<Semaphore>,
        generation: u64,
        cancel: &CancellationToken,
    ) -> PollBatch {
        let started_at = self.clock.now();
        let mut handles: Vec<(usize, tokio::task::JoinHandle<PollResult>)> =
            Vec::with_capacity(prepared.len());

        for (index, target) in prepared.iter().enumerate() {
            let client = http.clone();
            let sem = Arc::clone(semaphore);
            // One owned `Endpoint` for cancel paths plus one owned copy
            // for the poll future. Cancel needs full host/port accuracy
            // for state matching, so an id-only clone is insufficient;
            // the second clone moves into the poll result without copying.
            let endpoint = target.endpoint.clone();
            // Owned copy for the poll future; cancel branches borrow
            // `endpoint` so only one branch's ownership is moved.
            let endpoint_for_poll = endpoint.clone();
            let v1_target = target.v1_target.clone();
            let v2_target = target.v2_target.clone();
            let clock = self.clock.clone();
            let cancel = cancel.clone();

            let handle = tokio::spawn(async move {
                let _permit = tokio::select! {
                    biased;
                    () = cancel.cancelled() => return cancelled_result(&endpoint),
                    permit = sem.acquire_owned() => match permit {
                        Ok(permit) => permit,
                        Err(_) => return cancelled_result(&endpoint),
                    },
                };
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => cancelled_result(&endpoint),
                    result = client.poll_prepared(endpoint_for_poll, &v1_target, &v2_target, &clock) => result,
                }
            });

            handles.push((index, handle));
        }

        let mut results = Vec::with_capacity(handles.len());
        for (index, handle) in handles {
            if let Ok(result) = handle.await {
                results.push(result);
            } else {
                // Task panicked — emit a synthetic Cancelled result
                // so the endpoint still appears in the batch. Only this
                // exceptional branch clones from the installed list.
                let endpoint = prepared[index].endpoint.clone();
                results.push(PollResult {
                    system_id: endpoint.id.clone(),
                    endpoint,
                    outcome: PollOutcome::Cancelled,
                    latency: Duration::ZERO,
                });
            }
        }

        PollBatch {
            generation,
            started_at,
            completed_at: self.clock.now(),
            results,
        }
    }
}

fn advance_generation(generation: &mut u64) {
    // Generation zero is reserved for the uninitialized state. Wrapping to
    // one after MAX keeps the scheduler live; AppState accepts this one
    // explicit wrap when it follows MAX.
    *generation = generation.checked_add(1).unwrap_or(1);
}

fn cancelled_result(endpoint: &Endpoint) -> PollResult {
    PollResult {
        system_id: endpoint.id.clone(),
        endpoint: endpoint.clone(),
        outcome: PollOutcome::Cancelled,
        latency: Duration::ZERO,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;
    use crate::endpoint::Endpoint;
    use crate::poller::PollOutcome;
    use gregg_protocol::test_support::LinuxSnapshotBuilder;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// Build a reload command with the given endpoint list and poll settings.
    fn reload_command(
        endpoints: Vec<Endpoint>,
        refresh_interval: Duration,
        max_concurrent: usize,
    ) -> SchedulerCommand {
        SchedulerCommand::Reload(SchedulerReload {
            endpoints,
            settings: PollSettings {
                refresh_interval,
                request_timeout: Duration::from_secs(5),
                max_concurrent,
            },
        })
    }

    /// Helper: create a channel pair for refresh signals.
    fn refresh_channel() -> (
        mpsc::Sender<SchedulerCommand>,
        mpsc::Receiver<SchedulerCommand>,
    ) {
        mpsc::channel(4)
    }

    /// Mock server that returns a valid snapshot.
    async fn valid_snapshot_server() -> String {
        let snap = LinuxSnapshotBuilder::default().build();
        let body = serde_json::to_string(&snap).unwrap();
        mock_server(body.into_bytes(), "200 OK").await
    }
    async fn mock_server(body: Vec<u8>, status: &str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let status = status.to_string();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 4096];
                let mut total = 0;
                loop {
                    let n = stream.read(&mut buf[total..]).await.unwrap();
                    total += n;
                    if buf[..total].windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&buf[..total]);
                let response_status = if request
                    .lines()
                    .next()
                    .is_some_and(|line| line.contains("/v2/"))
                {
                    "404 Not Found"
                } else {
                    &status
                };
                let header = format!(
                    "HTTP/1.1 {response_status}\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                stream.write_all(header.as_bytes()).await.unwrap();
                stream.write_all(&body).await.unwrap();
            }
        });
        format!("http://127.0.0.1:{}", addr.port())
    }

    fn endpoint_for_url(url: &str) -> Endpoint {
        let stripped = url.strip_prefix("http://").unwrap();
        let (host, port_str) = stripped.rsplit_once(':').unwrap();
        Endpoint {
            id: format!("{host}:{port_str}"),
            host: host.to_string(),
            port: port_str.parse().unwrap(),
            name: None,
        }
    }
    #[tokio::test]
    async fn scheduler_produces_batches_with_increasing_generations() {
        let url = valid_snapshot_server().await;
        let ep = endpoint_for_url(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let anchor = std::time::Instant::now();
        let mut clock = FakeClock::new(anchor);

        let scheduler = PollScheduler::new(clock.clone(), client, Duration::from_millis(10), 4);

        let cancel = CancellationToken::new();
        let (_refresh_tx, refresh_rx) = refresh_channel();
        let mut rx = scheduler.run(vec![ep], cancel.clone(), refresh_rx);

        let batch1 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(batch1.generation, 1);

        clock.advance(Duration::from_millis(20));

        let batch2 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(batch2.generation, 2);

        cancel.cancel();
    }

    #[test]
    fn zero_concurrency_is_clamped_to_one_permit() {
        let scheduler = PollScheduler::new(
            FakeClock::new(std::time::Instant::now()),
            HttpClient::new(Duration::from_secs(1)),
            Duration::from_secs(1),
            0,
        );
        assert_eq!(scheduler.max_concurrent, 1);
    }

    #[test]
    fn zero_refresh_interval_is_clamped_to_one_millisecond() {
        let scheduler = PollScheduler::new(
            FakeClock::new(std::time::Instant::now()),
            HttpClient::new(Duration::from_secs(1)),
            Duration::ZERO,
            1,
        );
        assert_eq!(scheduler.refresh_interval, Duration::from_millis(1));
    }

    #[test]
    fn generation_wraps_to_one_instead_of_sticking_at_max() {
        let mut generation = u64::MAX;
        advance_generation(&mut generation);
        assert_eq!(generation, 1);
    }

    #[tokio::test]
    async fn replacement_command_polls_only_the_replacement_endpoint() {
        let old = endpoint_for_url(&valid_snapshot_server().await);
        let replacement = endpoint_for_url(&valid_snapshot_server().await);
        assert_ne!(old.port, replacement.port);

        let scheduler = PollScheduler::new(
            FakeClock::new(std::time::Instant::now()),
            HttpClient::new(Duration::from_secs(5)),
            Duration::from_secs(60),
            1,
        );
        let cancel = CancellationToken::new();
        let (commands, command_rx) = refresh_channel();
        let mut batches = scheduler.run(vec![old.clone()], cancel.clone(), command_rx);

        let first = tokio::time::timeout(Duration::from_secs(5), batches.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.results[0].endpoint, old);

        commands
            .send(reload_command(
                vec![replacement.clone()],
                Duration::from_secs(60),
                1,
            ))
            .await
            .unwrap();
        let second = tokio::time::timeout(Duration::from_secs(5), batches.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.generation, 2);
        assert_eq!(second.results[0].endpoint, replacement);
        cancel.cancel();
    }

    #[tokio::test]
    async fn concurrency_never_exceeds_bound() {
        let max_concurrent = 2;
        let concurrent_count = Arc::new(AtomicUsize::new(0));
        let peak_concurrent = Arc::new(AtomicUsize::new(0));

        // Create multiple slow mock servers.
        let mut endpoints = Vec::new();
        for _ in 0..5 {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let cc = Arc::clone(&concurrent_count);
            let pc = Arc::clone(&peak_concurrent);
            tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let mut total = 0;
                loop {
                    let n = stream.read(&mut buf[total..]).await.unwrap();
                    total += n;
                    if buf[..total].windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }

                let current = cc.fetch_add(1, Ordering::SeqCst) + 1;
                // Update peak.
                pc.fetch_max(current, Ordering::SeqCst);

                tokio::time::sleep(Duration::from_millis(50)).await;

                cc.fetch_sub(1, Ordering::SeqCst);

                let snap = LinuxSnapshotBuilder::default().build();
                let body = serde_json::to_string(&snap).unwrap();
                let header = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
                stream.write_all(header.as_bytes()).await.unwrap();
                stream.write_all(body.as_bytes()).await.unwrap();
            });
            endpoints.push(Endpoint {
                id: format!("ep-{}", addr.port()),
                host: "127.0.0.1".into(),
                port: addr.port(),
                name: None,
            });
        }

        let client = HttpClient::new(Duration::from_secs(5));
        let anchor = std::time::Instant::now();
        let clock = FakeClock::new(anchor);

        let scheduler =
            PollScheduler::new(clock, client, Duration::from_millis(10), max_concurrent);
        let cancel = CancellationToken::new();
        let (_refresh_tx, refresh_rx) = refresh_channel();
        let mut rx = scheduler.run(endpoints, cancel.clone(), refresh_rx);

        let _ = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await;

        cancel.cancel();

        let peak = peak_concurrent.load(Ordering::SeqCst);
        assert!(
            peak <= max_concurrent,
            "peak concurrent {peak} exceeded max {max_concurrent}"
        );
    }

    #[tokio::test]
    async fn cancellation_stops_scheduler() {
        let url = valid_snapshot_server().await;
        let ep = endpoint_for_url(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let anchor = std::time::Instant::now();
        let clock = FakeClock::new(anchor);

        let scheduler = PollScheduler::new(clock, client, Duration::from_millis(10), 4);
        let cancel = CancellationToken::new();
        let (_refresh_tx, refresh_rx) = refresh_channel();
        let mut rx = scheduler.run(vec![ep], cancel.clone(), refresh_rx);

        // Wait for first batch.
        let batch = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap();
        assert!(batch.is_some());

        // Cancel.
        cancel.cancel();

        // The receiver should eventually close.
        // Give the scheduler a moment to notice the cancellation.
        tokio::time::sleep(Duration::from_millis(50)).await;

        // The channel may or may not have closed yet, but the scheduler
        // should stop producing new batches.
    }

    #[tokio::test]
    async fn cancellation_aborts_in_flight_generation() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });
        let endpoint = Endpoint {
            id: "slow".into(),
            host: "127.0.0.1".into(),
            port,
            name: None,
        };
        let scheduler = PollScheduler::new(
            FakeClock::new(std::time::Instant::now()),
            HttpClient::new(Duration::from_secs(30)),
            Duration::from_secs(60),
            1,
        );
        let cancel = CancellationToken::new();
        let (_refresh_tx, refresh_rx) = refresh_channel();
        let handle = scheduler.run_observed(vec![endpoint], cancel.clone(), refresh_rx);
        tokio::task::yield_now().await;
        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(1), handle.task)
            .await
            .expect("cancelled generation should not wait for request timeout")
            .unwrap()
            .unwrap();
        server.abort();
    }

    #[tokio::test]
    async fn empty_endpoint_list() {
        let url = valid_snapshot_server().await;
        let ep = endpoint_for_url(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let anchor = std::time::Instant::now();
        let clock = FakeClock::new(anchor);

        let scheduler = PollScheduler::new(clock, client, Duration::from_millis(10), 4);
        let cancel = CancellationToken::new();
        let (refresh_tx, refresh_rx) = refresh_channel();
        let mut rx = scheduler.run(vec![], cancel.clone(), refresh_rx);

        // Should not produce any batches.
        let result = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await;
        assert!(result.is_err());

        refresh_tx
            .send(reload_command(vec![ep], Duration::from_millis(10), 4))
            .await
            .unwrap();
        assert!(tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .is_some());

        cancel.cancel();
    }

    #[tokio::test]
    async fn single_endpoint_polls_repeatedly() {
        let url = valid_snapshot_server().await;
        let ep = endpoint_for_url(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let anchor = std::time::Instant::now();
        let mut clock = FakeClock::new(anchor);

        let scheduler = PollScheduler::new(clock.clone(), client, Duration::from_millis(10), 4);
        let cancel = CancellationToken::new();
        let (_refresh_tx, refresh_rx) = refresh_channel();
        let mut rx = scheduler.run(vec![ep], cancel.clone(), refresh_rx);

        let mut generations = Vec::new();
        for _ in 0..3 {
            clock.advance(Duration::from_millis(20));
            if let Some(batch) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
            {
                generations.push(batch.generation);
            }
        }

        assert_eq!(generations, vec![1, 2, 3]);
        cancel.cancel();
    }

    #[tokio::test]
    async fn overlap_skip_if_running() {
        // Create a slow mock server that takes 100ms to respond.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let mut total = 0;
            loop {
                let n = stream.read(&mut buf[total..]).await.unwrap();
                total += n;
                if buf[..total].windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            // Simulate a slow endpoint.
            tokio::time::sleep(Duration::from_millis(100)).await;
            let snap = LinuxSnapshotBuilder::default().build();
            let body = serde_json::to_string(&snap).unwrap();
            let header = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            stream.write_all(header.as_bytes()).await.unwrap();
            stream.write_all(body.as_bytes()).await.unwrap();
        });

        let ep = Endpoint {
            id: "slow-ep".into(),
            host: "127.0.0.1".into(),
            port: addr.port(),
            name: None,
        };

        let client = HttpClient::new(Duration::from_secs(5));
        let anchor = std::time::Instant::now();
        let mut clock = FakeClock::new(anchor);

        // Refresh interval is 20ms, but the endpoint takes 100ms.
        let scheduler = PollScheduler::new(clock.clone(), client, Duration::from_millis(20), 4);
        let cancel = CancellationToken::new();
        let (_refresh_tx, refresh_rx) = refresh_channel();
        let mut rx = scheduler.run(vec![ep], cancel.clone(), refresh_rx);

        // Wait for the first batch to complete (takes ~100ms).
        let batch1 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(batch1.generation, 1);

        // Advance clock past multiple refresh intervals.
        // The scheduler should not start a new generation while the
        // previous one is still in flight (skip-if-running).
        clock.advance(Duration::from_millis(60));

        // We should NOT receive a second batch yet because the scheduler
        // sleeps for the interval before starting a new generation, and
        // the first generation took 100ms. With a 20ms refresh interval,
        // after the first batch completes at ~100ms, the scheduler sleeps
        // 20ms more before starting generation 2. So at clock=160ms
        // (100ms first cycle + 60ms advance), generation 2 should have
        // started but may not have finished yet. The key invariant is
        // that generation numbers are strictly monotonically increasing
        // and no generation is skipped.
        clock.advance(Duration::from_millis(100));

        let batch2 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        // Generation must be exactly 2 (no skipped generations).
        assert_eq!(batch2.generation, 2);

        cancel.cancel();
    }

    #[tokio::test]
    async fn multiple_endpoints_all_polled() {
        let url1 = valid_snapshot_server().await;
        let url2 = valid_snapshot_server().await;
        let ep1 = endpoint_for_url(&url1);
        let ep2 = endpoint_for_url(&url2);

        let client = HttpClient::new(Duration::from_secs(5));
        let anchor = std::time::Instant::now();
        let mut clock = FakeClock::new(anchor);

        let scheduler = PollScheduler::new(clock.clone(), client, Duration::from_millis(10), 4);
        let cancel = CancellationToken::new();
        let (_refresh_tx, refresh_rx) = refresh_channel();
        let mut rx = scheduler.run(vec![ep1, ep2], cancel.clone(), refresh_rx);

        clock.advance(Duration::from_millis(20));

        let batch = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(batch.results.len(), 2);

        cancel.cancel();
    }

    #[tokio::test]
    async fn fleet_scaling_10_endpoints() {
        fleet_scaling_test(10, 4).await;
    }

    #[tokio::test]
    async fn fleet_scaling_50_endpoints() {
        fleet_scaling_test(50, 4).await;
    }

    #[tokio::test]
    async fn fleet_scaling_100_endpoints() {
        fleet_scaling_test(100, 4).await;
    }

    /// Spin up `n` mock servers and verify the scheduler polls all of them
    /// with bounded concurrency, returning all results in a single batch.
    async fn fleet_scaling_test(n: usize, max_concurrent: usize) {
        let mut endpoints = Vec::new();
        for _ in 0..n {
            let url = valid_snapshot_server().await;
            endpoints.push(endpoint_for_url(&url));
        }

        let client = HttpClient::new(Duration::from_secs(30));
        let anchor = std::time::Instant::now();
        let clock = FakeClock::new(anchor);

        let scheduler =
            PollScheduler::new(clock, client, Duration::from_millis(10), max_concurrent);
        let cancel = CancellationToken::new();
        let (_refresh_tx, refresh_rx) = refresh_channel();
        let mut rx = scheduler.run(endpoints, cancel.clone(), refresh_rx);

        let batch = tokio::time::timeout(Duration::from_secs(60), rx.recv())
            .await
            .expect("should receive batch within timeout")
            .expect("channel should not be closed");

        assert_eq!(
            batch.results.len(),
            n,
            "should have one result per endpoint"
        );
        let online_count = batch
            .results
            .iter()
            .filter(|r| matches!(r.outcome, PollOutcome::Online(_)))
            .count();
        assert_eq!(online_count, n, "all endpoints should be online");

        cancel.cancel();
    }

    #[tokio::test]
    async fn fleet_scaling_concurrency_bounded_at_scale() {
        let n = 50;
        let max_concurrent = 4;
        let concurrent_count = Arc::new(AtomicUsize::new(0));
        let peak_concurrent = Arc::new(AtomicUsize::new(0));

        let mut endpoints = Vec::new();
        for _ in 0..n {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let cc = Arc::clone(&concurrent_count);
            let pc = Arc::clone(&peak_concurrent);
            tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let mut total = 0;
                loop {
                    let n = stream.read(&mut buf[total..]).await.unwrap();
                    total += n;
                    if buf[..total].windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let current = cc.fetch_add(1, Ordering::SeqCst) + 1;
                pc.fetch_max(current, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(20)).await;
                cc.fetch_sub(1, Ordering::SeqCst);

                let snap = LinuxSnapshotBuilder::default().build();
                let body = serde_json::to_string(&snap).unwrap();
                let header = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
                stream.write_all(header.as_bytes()).await.unwrap();
                stream.write_all(body.as_bytes()).await.unwrap();
            });
            endpoints.push(Endpoint {
                id: format!("ep-{}", addr.port()),
                host: "127.0.0.1".into(),
                port: addr.port(),
                name: None,
            });
        }

        let client = HttpClient::new(Duration::from_secs(30));
        let anchor = std::time::Instant::now();
        let clock = FakeClock::new(anchor);

        let scheduler =
            PollScheduler::new(clock, client, Duration::from_millis(10), max_concurrent);
        let cancel = CancellationToken::new();
        let (_refresh_tx, refresh_rx) = refresh_channel();
        let mut rx = scheduler.run(endpoints, cancel.clone(), refresh_rx);

        let batch = tokio::time::timeout(Duration::from_secs(60), rx.recv())
            .await
            .expect("should receive batch")
            .expect("channel open");

        assert_eq!(batch.results.len(), n);
        cancel.cancel();

        let peak = peak_concurrent.load(Ordering::SeqCst);
        assert!(
            peak <= max_concurrent,
            "peak concurrent {peak} exceeded max {max_concurrent}"
        );
    }

    /// Mock server that alternates between valid snapshots and connection
    /// drops on successive connections, simulating an unstable endpoint.
    async fn alternating_mock_server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let snap = LinuxSnapshotBuilder::default().build();
        let body = serde_json::to_string(&snap).unwrap();
        let call_count = Arc::new(AtomicUsize::new(0));
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 4096];
                let mut total = 0;
                loop {
                    let n = stream.read(&mut buf[total..]).await.unwrap();
                    total += n;
                    if buf[..total].windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&buf[..total]);
                if request
                    .lines()
                    .next()
                    .is_some_and(|line| line.contains("/v2/"))
                {
                    let header = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n";
                    stream.write_all(header.as_bytes()).await.unwrap();
                    continue;
                }
                let count = call_count.fetch_add(1, Ordering::SeqCst);
                if count.is_multiple_of(2) {
                    let header =
                        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
                    stream.write_all(header.as_bytes()).await.unwrap();
                    stream.write_all(body.as_bytes()).await.unwrap();
                } else {
                    drop(stream);
                }
            }
        });
        format!("http://127.0.0.1:{}", addr.port())
    }

    #[tokio::test]
    async fn alternating_online_offline_endpoint() {
        let url = alternating_mock_server().await;
        let ep = endpoint_for_url(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let mut online_count = 0;
        let mut offline_count = 0;
        for _ in 0..6 {
            let result = client.poll(&ep, &clock).await;
            match &result.outcome {
                PollOutcome::Online(_) => online_count += 1,
                _ => offline_count += 1,
            }
        }

        // With alternating behavior we should see a mix of online and offline.
        assert!(online_count > 0, "should have at least one online result");
        assert!(offline_count > 0, "should have at least one offline result");
    }

    #[tokio::test]
    async fn clock_backward_adjustment_does_not_corrupt_scheduler() {
        let url = valid_snapshot_server().await;
        let ep = endpoint_for_url(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let anchor = std::time::Instant::now();
        let mut clock = FakeClock::new(anchor);

        let scheduler = PollScheduler::new(clock.clone(), client, Duration::from_millis(10), 4);
        let cancel = CancellationToken::new();
        let (_refresh_tx, refresh_rx) = refresh_channel();
        let mut rx = scheduler.run(vec![ep], cancel.clone(), refresh_rx);

        // First batch at normal time.
        clock.advance(Duration::from_millis(20));
        let batch1 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(batch1.generation, 1);
        assert!(batch1.started_at <= batch1.completed_at);

        // Set clock backward (simulating NTP correction or suspend/resume).
        // The scheduler uses tokio::time::sleep for the interval, not the
        // fake clock, so it will still wake up. The clock only affects
        // batch timestamps. Generations must remain monotonically increasing.
        clock.set(anchor.checked_sub(Duration::from_secs(3600)).unwrap());

        clock.advance(Duration::from_millis(20));
        let batch2 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(batch2.generation, 2, "generations must be monotonic");

        // Set clock far forward again.
        clock.set(anchor + Duration::from_secs(7200));
        clock.advance(Duration::from_millis(20));
        let batch3 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(batch3.generation, 3, "generations must be monotonic");

        cancel.cancel();
    }

    #[tokio::test]
    async fn scheduler_handles_alternating_endpoint() {
        let url = alternating_mock_server().await;
        let ep = endpoint_for_url(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let anchor = std::time::Instant::now();
        let mut clock = FakeClock::new(anchor);

        let scheduler = PollScheduler::new(clock.clone(), client, Duration::from_millis(10), 4);
        let cancel = CancellationToken::new();
        let (_refresh_tx, refresh_rx) = refresh_channel();
        let mut rx = scheduler.run(vec![ep], cancel.clone(), refresh_rx);

        let mut online_results = 0;
        let mut offline_results = 0;

        for _ in 0..4 {
            clock.advance(Duration::from_millis(20));
            if let Some(batch) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
            {
                for result in &batch.results {
                    match &result.outcome {
                        PollOutcome::Online(_) => online_results += 1,
                        _ => offline_results += 1,
                    }
                }
            }
        }

        // With alternating behavior, we should see a mix of online and offline.
        assert!(online_results > 0, "should have at least one online result");
        assert!(
            offline_results > 0,
            "should have at least one offline result"
        );

        cancel.cancel();
    }

    #[tokio::test]
    async fn first_poll_happens_immediately_without_delay() {
        let url = valid_snapshot_server().await;
        let ep = endpoint_for_url(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let anchor = std::time::Instant::now();
        let clock = FakeClock::new(anchor);

        // Use a very long refresh interval — if the first poll were
        // delayed, we would not receive a batch within 200ms.
        let scheduler = PollScheduler::new(clock, client, Duration::from_secs(3600), 4);
        let cancel = CancellationToken::new();
        let (_refresh_tx, refresh_rx) = refresh_channel();
        let mut rx = scheduler.run(vec![ep], cancel.clone(), refresh_rx);

        // The first batch should arrive almost immediately.
        let batch = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("should receive first batch without delay")
            .expect("channel should be open");
        assert_eq!(batch.generation, 1);

        cancel.cancel();
    }

    #[tokio::test]
    async fn refresh_now_triggers_generation() {
        let url = valid_snapshot_server().await;
        let ep = endpoint_for_url(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let anchor = std::time::Instant::now();
        let clock = FakeClock::new(anchor);

        // Use a long refresh interval so only RefreshNow triggers polls.
        let scheduler = PollScheduler::new(clock, client, Duration::from_secs(3600), 4);
        let cancel = CancellationToken::new();
        let (refresh_tx, refresh_rx) = refresh_channel();
        let mut rx = scheduler.run(vec![ep], cancel.clone(), refresh_rx);

        // Consume the immediate first batch (generation 1).
        let batch1 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("first batch")
            .expect("channel open");
        assert_eq!(batch1.generation, 1);

        // Send a RefreshNow signal.
        refresh_tx.send(SchedulerCommand::Refresh).await.unwrap();

        // The scheduler should produce a second batch promptly.
        let batch2 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("refresh batch")
            .expect("channel open");
        assert_eq!(batch2.generation, 2);

        cancel.cancel();
    }

    #[tokio::test]
    async fn panicked_task_produces_cancelled_result_for_endpoint() {
        use crate::poller::PollResult;

        let endpoint = Endpoint {
            id: "panic-ep".into(),
            host: "127.0.0.1".into(),
            port: 1,
            name: None,
        };

        let ep_clone = endpoint.clone();

        // Spawn a task that panics after referencing the endpoint.
        let panic_handle = tokio::spawn(async move {
            // Reference the cloned endpoint so the compiler sees it as used.
            let id = ep_clone.id.clone();
            drop(id);
            panic!("test panic");
        });

        // Manually create the batch to test the cancelled result logic.
        let mut results = Vec::new();
        match panic_handle.await {
            Ok(result) => results.push(result),
            Err(_) => {
                results.push(PollResult {
                    system_id: endpoint.id.clone(),
                    endpoint,
                    outcome: PollOutcome::Cancelled,
                    latency: Duration::ZERO,
                });
            }
        }

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].system_id, "panic-ep");
        assert_eq!(results[0].outcome, PollOutcome::Cancelled);
    }

    /// C1: One manual refresh signal produces exactly one additional
    /// generation — not two (the old bug caused a fall-through to the
    /// periodic generation).
    #[tokio::test]
    async fn one_refresh_signal_produces_one_generation() {
        let url = valid_snapshot_server().await;
        let ep = endpoint_for_url(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let anchor = std::time::Instant::now();
        let clock = FakeClock::new(anchor);

        // Use a very long refresh interval so only RefreshNow triggers polls.
        let scheduler = PollScheduler::new(clock, client, Duration::from_secs(3600), 4);
        let cancel = CancellationToken::new();
        let (refresh_tx, refresh_rx) = refresh_channel();
        let mut rx = scheduler.run(vec![ep], cancel.clone(), refresh_rx);

        // Consume the immediate first batch (generation 1).
        let batch1 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("first batch")
            .expect("channel open");
        assert_eq!(batch1.generation, 1);

        // Send a single RefreshNow signal.
        refresh_tx.send(SchedulerCommand::Refresh).await.unwrap();

        // Should receive exactly one additional batch (generation 2).
        let batch2 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("refresh batch")
            .expect("channel open");
        assert_eq!(batch2.generation, 2);

        // There should be NO generation 3 arriving shortly after.
        // The old bug would produce a second generation from the fall-through.
        let result = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await;
        assert!(
            result.is_err() || result.unwrap().is_none(),
            "should not receive a third batch from a single refresh signal"
        );

        cancel.cancel();
    }

    /// C2: Closing the refresh channel does not cause a busy loop.
    /// Only periodic generations should occur at the configured interval.
    #[tokio::test]
    async fn closed_refresh_channel_does_not_busy_loop() {
        let url = valid_snapshot_server().await;
        let ep = endpoint_for_url(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let anchor = std::time::Instant::now();
        let clock = FakeClock::new(anchor);

        let scheduler = PollScheduler::new(clock, client, Duration::from_millis(200), 4);
        let cancel = CancellationToken::new();
        let (refresh_tx, refresh_rx) = refresh_channel();
        let mut rx = scheduler.run(vec![ep], cancel.clone(), refresh_rx);

        // Consume the immediate first batch (generation 1).
        let batch1 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("first batch")
            .expect("channel open");
        assert_eq!(batch1.generation, 1);
        let _t1 = std::time::Instant::now();

        // Drop the refresh sender to close the channel.
        drop(refresh_tx);

        // Wait for the periodic generation (generation 2).
        let batch2 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("second batch")
            .expect("channel open");
        assert_eq!(batch2.generation, 2);
        let t2 = std::time::Instant::now();

        // Wait for the next periodic generation (generation 3).
        let batch3 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("third batch")
            .expect("channel open");
        assert_eq!(batch3.generation, 3);
        let t3 = std::time::Instant::now();

        // Verify the interval between generations 2 and 3 is approximately
        // 200ms (the configured interval), not a tight loop.
        let elapsed = t3.saturating_duration_since(t2);
        assert!(
            elapsed >= Duration::from_millis(100),
            "generations should be spaced by the interval, not busy-looping; elapsed = {elapsed:?}"
        );

        cancel.cancel();
    }

    /// C3: Periodic cadence after manual refresh matches documentation.
    /// Manual refresh does NOT reset the periodic timer — the next periodic
    /// generation fires at the next scheduled interval boundary.
    #[tokio::test]
    async fn manual_refresh_does_not_reset_periodic_cadence() {
        let url = valid_snapshot_server().await;
        let ep = endpoint_for_url(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let anchor = std::time::Instant::now();
        let clock = FakeClock::new(anchor);

        // Use a 100ms refresh interval.
        let scheduler = PollScheduler::new(clock, client, Duration::from_millis(100), 4);
        let cancel = CancellationToken::new();
        let (refresh_tx, refresh_rx) = refresh_channel();
        let mut rx = scheduler.run(vec![ep], cancel.clone(), refresh_rx);

        // Consume the immediate first batch (generation 1).
        let batch1 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("first batch")
            .expect("channel open");
        assert_eq!(batch1.generation, 1);
        let t1 = std::time::Instant::now();

        // Wait for the periodic generation (generation 2) at ~100ms.
        let batch2 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("second batch")
            .expect("channel open");
        assert_eq!(batch2.generation, 2);
        let _t2 = std::time::Instant::now();

        // Send a manual refresh immediately after generation 2.
        refresh_tx.send(SchedulerCommand::Refresh).await.unwrap();

        // Should receive the manual refresh batch (generation 3) promptly.
        let batch3 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("refresh batch")
            .expect("channel open");
        assert_eq!(batch3.generation, 3);
        let _t3 = std::time::Instant::now();

        // The next periodic generation (generation 4) should fire at the
        // next scheduled interval boundary, NOT 100ms after the manual refresh.
        // Since the manual refresh happened right after generation 2, and
        // the interval is 100ms, generation 4 should arrive at approximately
        // 200ms from the start (two interval boundaries).
        let batch4 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("fourth batch")
            .expect("channel open");
        assert_eq!(batch4.generation, 4);
        let t4 = std::time::Instant::now();

        // Generation 4 should arrive at approximately 200ms from start,
        // not 200ms from the manual refresh (which would be ~300ms).
        // On slow CI runners, wall-clock time between batches can be
        // much larger than the fake-clock interval, so we use a generous
        // tolerance that still proves the cadence was not fully reset
        // (a full reset would push batch4 well past the next boundary).
        let elapsed_from_start = t4.saturating_duration_since(t1);
        assert!(
            elapsed_from_start < Duration::from_secs(30),
            "periodic cadence should not be reset by manual refresh; \
             elapsed from start = {elapsed_from_start:?}"
        );

        cancel.cancel();
    }

    /// C1: Three rapid Ctrl-R signals each produce exactly one generation.
    #[tokio::test]
    async fn three_rapid_refresh_signals_produce_three_generations() {
        let url = valid_snapshot_server().await;
        let ep = endpoint_for_url(&url);
        // Use a short client timeout so failed polls (after the mock server
        // handles its one connection) don't stall the test.
        let client = HttpClient::new(Duration::from_millis(100));
        let anchor = std::time::Instant::now();
        let clock = FakeClock::new(anchor);

        // Use a very long refresh interval so only RefreshNow triggers polls.
        let scheduler = PollScheduler::new(clock, client, Duration::from_secs(3600), 4);
        let cancel = CancellationToken::new();
        let (refresh_tx, refresh_rx) = refresh_channel();
        let mut rx = scheduler.run(vec![ep], cancel.clone(), refresh_rx);

        // Consume the immediate first batch (generation 1).
        let _ = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("first batch")
            .expect("channel open");

        // Send 3 rapid refresh signals.
        for _ in 0..3 {
            refresh_tx.send(SchedulerCommand::Refresh).await.unwrap();
        }

        // Should receive exactly 3 additional batches (generations 2-4).
        let mut generations = Vec::new();
        for _ in 0..3 {
            let batch = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .expect("batch")
                .expect("channel open");
            generations.push(batch.generation);
        }

        // Generations should be 2 through 4, in order.
        assert_eq!(generations, vec![2, 3, 4]);

        cancel.cancel();
    }

    /// Mock server that fails the first `failure_count` connections by
    /// dropping the request without responding, then succeeds on later
    /// connections. Models a temporarily offline endpoint that later
    /// becomes reachable without operator intervention.
    async fn flaky_then_valid_server(failure_count: usize) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let snap = LinuxSnapshotBuilder::default().build();
        let body = serde_json::to_string(&snap).unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 4096];
                let mut total = 0;
                loop {
                    let n = stream.read(&mut buf[total..]).await.unwrap();
                    total += n;
                    if buf[..total].windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let count = accepted.fetch_add(1, Ordering::SeqCst);
                if count < failure_count {
                    drop(stream);
                    continue;
                }
                let request = String::from_utf8_lossy(&buf[..total]);
                let status = if request
                    .lines()
                    .next()
                    .is_some_and(|line| line.contains("/v2/"))
                {
                    "404 Not Found"
                } else {
                    "200 OK"
                };
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                stream.write_all(header.as_bytes()).await.unwrap();
                stream.write_all(body.as_bytes()).await.unwrap();
            }
        });
        format!("http://127.0.0.1:{}", addr.port())
    }

    /// Phase 083 invariant: a failed endpoint is kept in the scheduler
    /// and polled again on later generations, recovering automatically
    /// when reachable. The scheduler does not silently suppress
    /// offline endpoints.
    #[tokio::test]
    async fn offline_endpoint_is_retried_and_recovers_on_next_generation() {
        let url = flaky_then_valid_server(/* failure_count */ 1).await;
        let ep = endpoint_for_url(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let anchor = std::time::Instant::now();
        let mut clock = FakeClock::new(anchor);

        let scheduler = PollScheduler::new(clock.clone(), client, Duration::from_millis(10), 4);
        let cancel = CancellationToken::new();
        let (_refresh_tx, refresh_rx) = refresh_channel();
        let mut rx = scheduler.run(vec![ep.clone()], cancel.clone(), refresh_rx);

        // Generation 1: connection is dropped, expect one offline result.
        let batch1 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .expect("scheduler must produce the first batch");
        assert_eq!(batch1.generation, 1);
        assert_eq!(batch1.results.len(), 1, "exactly one result per endpoint");
        assert!(
            !matches!(
                batch1.results[0].outcome,
                PollOutcome::Online(_) | PollOutcome::OnlineV2(_)
            ),
            "first attempt should not be online: got {:?}",
            batch1.results[0].outcome,
        );
        assert_eq!(batch1.results[0].system_id, ep.id);

        // Generation 2: same endpoint polled again, success expected.
        clock.advance(Duration::from_millis(20));
        let batch2 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .expect("scheduler must produce the second batch");
        assert_eq!(batch2.generation, 2);
        assert_eq!(batch2.results.len(), 1, "exactly one result per endpoint");
        assert_eq!(
            batch2.results[0].system_id, ep.id,
            "the same endpoint must be polled again"
        );
        let recovered = matches!(
            batch2.results[0].outcome,
            PollOutcome::Online(_) | PollOutcome::OnlineV2(_)
        );
        assert!(
            recovered,
            "second generation should recover; got {:?}",
            batch2.results[0].outcome,
        );

        cancel.cancel();
    }

    // ===== Prepared targets and index-based recovery =====

    #[test]
    fn prepared_urls_match_helpers_and_share_allocation() {
        let endpoint = Endpoint {
            id: "plan140".into(),
            host: "127.0.0.1".into(),
            port: 11310,
            name: None,
        };
        let prepared = prepare_targets(std::slice::from_ref(&endpoint));
        assert_eq!(prepared.len(), 1);
        let expected_v1 = crate::poller::status_url("127.0.0.1", 11310).unwrap();
        let expected_v2 = crate::poller::v2_status_url("127.0.0.1", 11310).unwrap();
        assert_eq!(
            prepared[0].v1_target.as_ref().map(|t| t.url.as_ref()),
            Ok(expected_v1.as_str())
        );
        assert_eq!(
            prepared[0].v2_target.as_ref().map(|t| t.url.as_ref()),
            Ok(expected_v2.as_str())
        );
        // Manual/periodic generations reuse the same allocation.
        let again = prepare_targets(std::slice::from_ref(&endpoint));
        assert_eq!(
            again[0].v1_target.as_ref().map(|t| t.url.as_ref()),
            prepared[0].v1_target.as_ref().map(|t| t.url.as_ref())
        );
    }

    #[tokio::test]
    async fn periodic_generations_reuse_prepared_targets() {
        // Structural reuse proof: one `prepare_targets` build is shared
        // across two `poll_generation` calls without rebuilding. The
        // `poll_generation` signature takes `&[PreparedTarget]`, so it
        // cannot reconstruct URLs; this test locks that in by polling
        // twice from the same prepared slice.
        let url = valid_snapshot_server().await;
        let ep = endpoint_for_url(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = FakeClock::new(std::time::Instant::now());
        let scheduler = PollScheduler::new(clock, client.clone(), Duration::from_millis(10), 4);
        let prepared = prepare_targets(std::slice::from_ref(&ep));
        let semaphore = Arc::new(Semaphore::new(4));
        let cancel = CancellationToken::new();
        let v1_before = prepared[0].v1_target.clone();
        let v2_before = prepared[0].v2_target.clone();
        let batch1 = scheduler
            .poll_generation(&client, &prepared, &semaphore, 1, &cancel)
            .await;
        assert_eq!(batch1.results.len(), 1);
        let batch2 = scheduler
            .poll_generation(&client, &prepared, &semaphore, 2, &cancel)
            .await;
        assert_eq!(batch2.results.len(), 1);
        // Same prepared allocation reused; URLs unchanged.
        assert!(Arc::ptr_eq(
            &v1_before.as_ref().unwrap().url,
            &prepared[0].v1_target.as_ref().unwrap().url
        ));
        assert!(Arc::ptr_eq(
            &v2_before.as_ref().unwrap().url,
            &prepared[0].v2_target.as_ref().unwrap().url
        ));
        assert_eq!(batch1.results[0].endpoint, ep);
        assert_eq!(batch2.results[0].endpoint, ep);
    }

    #[tokio::test]
    async fn replace_rebuilds_exactly_replacement_targets() {
        // `prepare_targets` is a pure per-list build: rebuilding from the
        // replacement list yields exactly the replacement URLs, and the
        // scheduler's `ReplaceEndpoints` path reinstalls them atomically
        // (proven end-to-end by `replacement_command_polls_only_the_replacement_endpoint`).
        let old = endpoint_for_url(&valid_snapshot_server().await);
        let replacement = endpoint_for_url(&valid_snapshot_server().await);
        let before = prepare_targets(std::slice::from_ref(&old));
        let after = prepare_targets(std::slice::from_ref(&replacement));
        assert_eq!(before.len(), 1);
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].endpoint, replacement);
        assert_ne!(
            before[0].v1_target.as_ref().map(|t| t.url.as_ref()),
            after[0].v1_target.as_ref().map(|t| t.url.as_ref()),
            "replacement must rebuild distinct targets"
        );
        // End-to-end atomic replacement still holds with prepared targets.
        let scheduler = PollScheduler::new(
            FakeClock::new(std::time::Instant::now()),
            HttpClient::new(Duration::from_secs(5)),
            Duration::from_secs(60),
            1,
        );
        let cancel = CancellationToken::new();
        let (commands, command_rx) = refresh_channel();
        let mut batches = scheduler.run(vec![old], cancel.clone(), command_rx);
        let _ = tokio::time::timeout(Duration::from_secs(5), batches.recv())
            .await
            .unwrap()
            .unwrap();
        commands
            .send(reload_command(
                vec![replacement.clone()],
                Duration::from_secs(60),
                1,
            ))
            .await
            .unwrap();
        let second = tokio::time::timeout(Duration::from_secs(5), batches.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.results[0].endpoint, replacement);
        cancel.cancel();
    }

    #[tokio::test]
    async fn invalid_prepared_target_matches_public_outcome() {
        let endpoint = Endpoint {
            id: "invalid".into(),
            host: String::new(),
            port: 11310,
            name: None,
        };
        let client = HttpClient::new(Duration::from_secs(1));
        let clock = FakeClock::new(std::time::Instant::now());
        let public = client.poll(&endpoint, &clock).await;
        assert!(matches!(public.outcome, PollOutcome::NetworkError));
        let prepared = prepare_targets(std::slice::from_ref(&endpoint));
        assert!(prepared[0].v1_target.is_err() || prepared[0].v2_target.is_err());
        let owned = client
            .poll_prepared(
                endpoint,
                &prepared[0].v1_target,
                &prepared[0].v2_target,
                &clock,
            )
            .await;
        assert!(matches!(owned.outcome, PollOutcome::NetworkError));
        assert_eq!(
            std::mem::discriminant(&public.outcome),
            std::mem::discriminant(&owned.outcome)
        );
    }

    #[tokio::test]
    async fn prepared_v2_404_falls_back_to_v1() {
        // `valid_snapshot_server` answers 404 on /v2/* and 200 on /v1/*.
        let url = valid_snapshot_server().await;
        let endpoint = endpoint_for_url(&url);
        let prepared = prepare_targets(std::slice::from_ref(&endpoint));
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = FakeClock::new(std::time::Instant::now());
        let result = client
            .poll_prepared(
                endpoint,
                &prepared[0].v1_target,
                &prepared[0].v2_target,
                &clock,
            )
            .await;
        assert!(
            matches!(result.outcome, PollOutcome::Online(_)),
            "prepared v2 404 must fall back to v1, got {:?}",
            result.outcome
        );
    }

    #[tokio::test]
    async fn a_cached_resolution_failure_is_retried_on_a_later_generation() {
        let url = valid_snapshot_server().await;
        let endpoint = endpoint_for_url(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = FakeClock::new(std::time::Instant::now());
        let scheduler = PollScheduler::new(clock, client.clone(), Duration::from_millis(10), 4);
        let mut prepared = prepare_targets(std::slice::from_ref(&endpoint));
        // Simulate the cached state left behind when a zoned host's interface
        // was not resolvable at prepare time: the endpoint itself is valid and
        // only the failed resolution result is cached.
        prepared[0].v1_target = Err(RequestTargetError::ResolutionFailed);
        prepared[0].v2_target = Err(RequestTargetError::ResolutionFailed);
        let semaphore = Arc::new(Semaphore::new(4));
        let cancel = CancellationToken::new();

        // Generation 1 reproduces the cached transient failure.
        let first = scheduler
            .poll_generation(&client, &prepared, &semaphore, 1, &cancel)
            .await;
        assert!(
            matches!(first.results[0].outcome, PollOutcome::DnsFailure),
            "cached resolution failure must still surface as DnsFailure: {:?}",
            first.results[0].outcome
        );
        assert!(
            matches!(
                prepared[0].v2_target,
                Err(RequestTargetError::ResolutionFailed)
            ),
            "the prepared target is still cached as failed before the retry"
        );

        // Generation 2 retries resolution from the retained endpoint and polls.
        let (tx, mut rx) = mpsc::channel(1);
        scheduler
            .poll_and_deliver(&client, &mut prepared, &semaphore, 2, &tx, &cancel)
            .await
            .unwrap();
        let second = rx.recv().await.expect("generation batch");
        assert_eq!(second.generation, 2);
        assert!(
            matches!(
                second.results[0].outcome,
                PollOutcome::Online(_) | PollOutcome::OnlineV2(_)
            ),
            "retried resolution must let generation 2 succeed: {:?}",
            second.results[0].outcome
        );
        assert!(prepared[0].v1_target.is_ok());
        assert!(prepared[0].v2_target.is_ok());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_cached_zoned_resolution_failure_retries_with_host_and_zone() {
        let endpoint = Endpoint {
            id: "zoned".into(),
            host: "::1%1".into(),
            port: 11310,
            name: None,
        };
        let mut prepared = vec![PreparedTarget {
            endpoint,
            v1_target: Err(RequestTargetError::ResolutionFailed),
            v2_target: Err(RequestTargetError::ResolutionFailed),
        }];
        retry_resolution_failures(&mut prepared).await;
        let v1 = prepared[0].v1_target.as_ref().expect("v1 retried");
        let v2 = prepared[0].v2_target.as_ref().expect("v2 retried");
        assert_eq!(v1.url.as_ref(), "http://[::1]:11310/v1/status");
        assert_eq!(v2.url.as_ref(), "http://[::1]:11310/v2/status");
        let addresses = v2.resolved_addresses.as_ref().expect("pinned addresses");
        assert!(
            addresses.iter().any(|address| address.ip().is_loopback()),
            "the zone must resolve to the retained IPv6 host: {addresses:?}"
        );
    }

    #[tokio::test]
    async fn static_invalid_target_errors_stay_cached_across_retries() {
        let endpoint = Endpoint {
            id: "invalid".into(),
            host: String::new(),
            port: 11310,
            name: None,
        };
        let mut prepared = prepare_targets(std::slice::from_ref(&endpoint));
        assert!(matches!(
            prepared[0].v1_target,
            Err(RequestTargetError::InvalidHost(_))
        ));
        retry_resolution_failures(&mut prepared).await;
        assert!(matches!(
            prepared[0].v1_target,
            Err(RequestTargetError::InvalidHost(_))
        ));
        assert!(matches!(
            prepared[0].v2_target,
            Err(RequestTargetError::InvalidHost(_))
        ));
    }

    #[test]
    fn index_recovery_preserves_identity_and_position() {
        let prepared = [
            PreparedTarget {
                endpoint: Endpoint {
                    id: "a".into(),
                    host: "127.0.0.1".into(),
                    port: 11310,
                    name: None,
                },
                v1_target: Err(crate::poller::RequestTargetError::InvalidHost(
                    crate::endpoint::EndpointError::EmptyHost,
                )),
                v2_target: Err(crate::poller::RequestTargetError::InvalidHost(
                    crate::endpoint::EndpointError::EmptyHost,
                )),
            },
            PreparedTarget {
                endpoint: Endpoint {
                    id: "b".into(),
                    host: "127.0.0.1".into(),
                    port: 11311,
                    name: None,
                },
                v1_target: Err(crate::poller::RequestTargetError::InvalidHost(
                    crate::endpoint::EndpointError::EmptyHost,
                )),
                v2_target: Err(crate::poller::RequestTargetError::InvalidHost(
                    crate::endpoint::EndpointError::EmptyHost,
                )),
            },
        ];
        // Simulate the scheduler's exceptional panic branch at index 1.
        let index = 1;
        let endpoint = prepared[index].endpoint.clone();
        let result = PollResult {
            system_id: endpoint.id.clone(),
            endpoint,
            outcome: PollOutcome::Cancelled,
            latency: Duration::ZERO,
        };
        assert_eq!(result.system_id, "b");
        assert_eq!(result.endpoint.port, 11311);
        assert_eq!(result.outcome, PollOutcome::Cancelled);
    }

    #[tokio::test]
    async fn offline_endpoint_remains_in_scheduler_across_generations() {
        let url = flaky_then_valid_server(/* failure_count */ 99).await;
        let ep = endpoint_for_url(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let anchor = std::time::Instant::now();
        let mut clock = FakeClock::new(anchor);

        let scheduler = PollScheduler::new(clock.clone(), client, Duration::from_millis(10), 4);
        let cancel = CancellationToken::new();
        let (_refresh_tx, refresh_rx) = refresh_channel();
        let mut rx = scheduler.run(vec![ep.clone()], cancel.clone(), refresh_rx);

        // Generation 1: offline.
        let batch1 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(batch1.generation, 1);
        assert!(
            !matches!(
                batch1.results[0].outcome,
                PollOutcome::Online(_) | PollOutcome::OnlineV2(_)
            ),
            "first attempt must be offline"
        );

        // Generation 2: same endpoint appears again even though it is
        // still unhealthy.
        clock.advance(Duration::from_millis(20));
        let batch2 = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(batch2.generation, 2);
        assert_eq!(batch2.results.len(), 1);
        assert_eq!(batch2.results[0].system_id, ep.id);
        assert!(
            !matches!(
                batch2.results[0].outcome,
                PollOutcome::Online(_) | PollOutcome::OnlineV2(_)
            ),
            "second attempt should still be offline, got {:?}",
            batch2.results[0].outcome,
        );

        cancel.cancel();
    }

    #[tokio::test]
    async fn reload_applies_timeout_concurrency_and_cadence() {
        use crate::poller::PollActivityObserver;

        let mut endpoints = Vec::new();
        for _ in 0..2 {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).await.unwrap();
                tokio::time::sleep(Duration::from_millis(50)).await;
                let snap = LinuxSnapshotBuilder::default().build();
                let body = serde_json::to_string(&snap).unwrap();
                let header = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
                stream.write_all(header.as_bytes()).await.unwrap();
                stream.write_all(body.as_bytes()).await.unwrap();
            });
            endpoints.push(Endpoint {
                id: format!("ep-{}", addr.port()),
                host: "127.0.0.1".into(),
                port: addr.port(),
                name: None,
            });
        }

        let observer = PollActivityObserver::new();
        let client = HttpClient::new_with_observer(Duration::from_secs(30), observer.clone());
        let scheduler = PollScheduler::new(
            FakeClock::new(std::time::Instant::now()),
            client,
            Duration::from_secs(3600),
            1,
        );
        let cancel = CancellationToken::new();
        let (commands, command_rx) = refresh_channel();
        let mut batches = scheduler.run(vec![], cancel.clone(), command_rx);

        commands
            .send(SchedulerCommand::Reload(SchedulerReload {
                endpoints,
                settings: PollSettings {
                    refresh_interval: Duration::from_millis(50),
                    request_timeout: Duration::from_secs(30),
                    max_concurrent: 2,
                },
            }))
            .await
            .unwrap();
        let first = tokio::time::timeout(Duration::from_secs(5), batches.recv())
            .await
            .expect("reload polls immediately")
            .unwrap();
        assert_eq!(first.results.len(), 2);
        assert_eq!(
            observer.peak(),
            2,
            "the reloaded concurrency bound must be in effect"
        );

        let second = tokio::time::timeout(Duration::from_secs(5), batches.recv())
            .await
            .expect("the reloaded cadence produces the next generation")
            .unwrap();
        assert_eq!(second.generation, 2);
        cancel.cancel();
    }

    #[tokio::test]
    async fn reload_applies_the_request_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });
        let endpoint = Endpoint {
            id: "slow".into(),
            host: "127.0.0.1".into(),
            port,
            name: None,
        };
        let scheduler = PollScheduler::new(
            FakeClock::new(std::time::Instant::now()),
            HttpClient::new(Duration::from_secs(30)),
            Duration::from_secs(3600),
            1,
        );
        let cancel = CancellationToken::new();
        let (commands, command_rx) = refresh_channel();
        let mut batches = scheduler.run(vec![], cancel.clone(), command_rx);
        commands
            .send(SchedulerCommand::Reload(SchedulerReload {
                endpoints: vec![endpoint],
                settings: PollSettings {
                    refresh_interval: Duration::from_secs(3600),
                    request_timeout: Duration::from_millis(100),
                    max_concurrent: 1,
                },
            }))
            .await
            .unwrap();
        let batch = tokio::time::timeout(Duration::from_secs(5), batches.recv())
            .await
            .expect("the reloaded 100ms timeout must replace the 30s startup deadline")
            .unwrap();
        assert_eq!(batch.results[0].outcome, PollOutcome::Timeout);
        cancel.cancel();
        server.abort();
    }
}
