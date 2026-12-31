//! Frontend side of local client-daemon IPC: handshake, complete state frames,
//! and bounded requests through one socket owner. There is no direct-polling
//! fallback when the daemon is absent. See `architecture/gregg-client.md`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::sync::mpsc;

use crate::clientd::identity::ClientDaemonIdentity;
use crate::clientd::ipc::{self, Connection, TransportError};
use crate::clientd::protocol::{
    encode_frame, DaemonRequest, DecodeError, FrontendFrame, PROTOCOL_VERSION,
};
use crate::clientd::snapshot::FrontendSnapshot;
use crate::eggpool::EggpoolPeriod;

/// Capacity of the per-frontend outbound request channel.
///
/// Requests are rare and idempotent-by-reduction. A full channel means the
/// frame reader is not draining, and the newest pending request supersedes the
/// older ones anyway, so the sender drops rather than blocks.
const REQUEST_CHANNEL_CAPACITY: usize = 8;

/// Read buffer for the frontend's connection.
const READ_BUFFER_BYTES: usize = 8192;

/// How long the frame reader sleeps when no new bytes arrived and the frame is
/// still incomplete.
///
/// Sleeping, not yielding, is what stops a buffered length prefix with a
/// missing body from spinning the task at full speed.
const FRAME_IDLE_WAIT: Duration = Duration::from_millis(10);

/// How long a frontend waits for a terminal frame before giving up.
///
/// Only terminal frames are awaited. A stop request must not block forever
/// behind a daemon that died without replying.
pub const TERMINAL_FRAME_TIMEOUT: Duration = Duration::from_secs(5);

/// A connected frontend, before it has been split into a sender and a reader.
pub struct FrontendLink {
    connection: Connection,
}

impl FrontendLink {
    /// Dial the first candidate endpoint that answers.
    ///
    /// # Errors
    ///
    /// Returns a [`TransportError`] when no candidate path exists or is
    /// connectable. A connect failure is the only failure
    /// classifies as "absent"; everything after this point is a live endpoint
    /// with something wrong with it.
    pub fn connect(candidates: &[PathBuf]) -> Result<Self, TransportError> {
        Ok(Self {
            connection: ipc::connect(candidates)?,
        })
    }

    /// Send the versioned handshake, identifying the config we expect.
    ///
    /// # Errors
    ///
    /// Returns a [`TransportError`] when the frame cannot be written.
    pub fn handshake(
        &mut self,
        identity: &ClientDaemonIdentity,
        version: &str,
    ) -> Result<(), TransportError> {
        self.handshake_with_protocol(identity, version, PROTOCOL_VERSION)
    }

    /// Send the handshake claiming an explicit local protocol version.
    ///
    /// Used to stop an owned daemon that reported a different protocol
    /// version: reconnecting at the daemon's own version is the only way to
    /// get past its handshake check and deliver the stop request.
    ///
    /// # Errors
    ///
    /// Returns a [`TransportError`] when the frame cannot be written.
    pub fn handshake_with_protocol(
        &mut self,
        identity: &ClientDaemonIdentity,
        version: &str,
        protocol_version: u16,
    ) -> Result<(), TransportError> {
        self.connection.write_frame(&DaemonRequest::Handshake {
            protocol_version,
            version: version.to_owned(),
            daemon_id: identity.id().to_owned(),
        })
    }

    /// Write one request frame immediately.
    ///
    /// Used by short-lived callers such as the CLI's post-mutation
    /// notification, which has no event loop to pump a reader. A TUI uses
    /// [`Self::split`] instead, because its writes have to interleave with
    /// incoming state documents.
    ///
    /// # Errors
    ///
    /// Returns a [`TransportError`] when the frame cannot be written.
    pub fn send(&mut self, request: &DaemonRequest) -> Result<(), TransportError> {
        self.connection.write_frame(request)
    }

    /// Split into a request sender and a frame stream.
    ///
    /// The reader is the only task that touches the socket. Requests are
    /// delivered to it through the channel so it can interleave writes with
    /// reads, which is what keeps `Ctrl-R` responsive while state documents
    /// are streaming in.
    ///
    /// The candidate path this link actually reached.
    ///
    /// Not necessarily the first candidate: a daemon binds a fallback when the
    /// config-adjacent location is unusable, and a diagnostic that names the
    /// primary would then point at a file that does not exist.
    #[must_use]
    pub fn endpoint(&self) -> Option<&Path> {
        self.connection.endpoint()
    }

    pub fn split(self) -> (FrontendSender, FrameStream) {
        let (request_tx, request_rx) = mpsc::channel(REQUEST_CHANNEL_CAPACITY);
        (
            FrontendSender {
                requests: request_tx,
            },
            FrameStream {
                connection: self.connection,
                requests: request_rx,
            },
        )
    }
}

/// The write side of a frontend connection.
pub struct FrontendSender {
    requests: mpsc::Sender<DaemonRequest>,
}

impl FrontendSender {
    /// Ask the daemon to re-read its configuration file.
    ///
    /// Reloads are explicit (`Ctrl-R`); there is no filesystem watcher.
    ///
    /// # Errors
    ///
    /// Returns [`FrontError::ChannelFull`] when the reader is not draining.
    /// This is a bounded `try_send`, not a coalescing slot: the refused
    /// request is dropped and the operator recovers by pressing `Ctrl-R` again
    /// once the channel drains.
    pub fn request_reload(&self, generation: u64) -> Result<(), FrontError> {
        self.requests
            .try_send(DaemonRequest::ReloadConfig { generation })
            .map_err(|_| FrontError::ChannelFull)
    }

    /// Ask the daemon to stop.
    ///
    /// # Errors
    ///
    /// Returns [`FrontError::ChannelFull`] when the reader is not draining.
    pub fn request_shutdown(&self, generation: u64) -> Result<(), FrontError> {
        self.requests
            .try_send(DaemonRequest::Shutdown { generation })
            .map_err(|_| FrontError::ChannelFull)
    }

    /// Report what this frontend currently wants from the `EggPool` worker.
    ///
    /// Replaces the previous intent wholesale, so a lost update cannot compose
    /// with a newer one into a state nobody asked for. The daemon reduces
    /// every attached frontend's intent into one converged worker state, so
    /// two windows cannot race the worker into two activations.
    ///
    /// # Errors
    ///
    /// Returns [`FrontError::ChannelFull`] when the reader is not draining.
    #[allow(clippy::fn_params_excessive_bools)]
    pub fn request_eggpool_intent(
        &self,
        active: bool,
        period: EggpoolPeriod,
        refresh: bool,
        generation: u64,
    ) -> Result<(), FrontError> {
        self.requests
            .try_send(DaemonRequest::SetEggpoolIntent {
                active,
                period,
                refresh,
                generation,
            })
            .map_err(|_| FrontError::ChannelFull)
    }

    /// Report what this frontend currently has open in the cron detail view.
    ///
    /// Replaces the previous intent wholesale, so closing the pane cannot leave
    /// the daemon transmitting records for a view nobody is looking at.
    ///
    /// This does not add a remote request. The scheduler plane is polled by the
    /// daemon on its own cadence; the intent only decides which retained records
    /// are published.
    ///
    /// # Errors
    ///
    /// Returns [`FrontError::ChannelFull`] when the reader is not draining.
    pub fn request_cron_intent(
        &self,
        system_id: Option<&str>,
        job: Option<&str>,
        display_history: usize,
        generation: u64,
    ) -> Result<(), FrontError> {
        self.requests
            .try_send(DaemonRequest::SetCronIntent {
                system_id: system_id.map(str::to_owned),
                job: job.map(str::to_owned),
                display_history,
                generation,
            })
            .map_err(|_| FrontError::ChannelFull)
    }
}

/// One frontend's declared wish for the `EggPool` worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EggpoolIntentRequest {
    /// Whether this frontend has the `EggPool` pane open.
    pub active: bool,
    /// The rolling window it is displaying.
    pub period: EggpoolPeriod,
    /// Force a new worker request even if nothing else changed.
    pub refresh: bool,
}

/// Everything the TUI's event loop needs from its connection.
///
/// The event loop does not care that requests travel over a Unix socket or a
/// named pipe, and it must not care: a `Ctrl-R` and a pane change are the same
/// action whichever transport carries them. This trait is the seam that keeps
/// the event loop testable without a live socket, and it is deliberately
/// narrow — four requests, no general RPC.
pub trait ControlSink {
    /// `Ctrl-R`: re-read the configuration file.
    ///
    /// # Errors
    ///
    /// Returns [`FrontError::ChannelFull`] when the request could not be
    /// queued. The newest request supersedes older ones, so a dropped one is
    /// recovered by the operator pressing the key again.
    fn request_reload(&self, generation: u64) -> Result<(), FrontError>;

    /// Report this frontend's `EggPool` intent.
    ///
    /// # Errors
    ///
    /// Returns [`FrontError::ChannelFull`] when the request could not be
    /// queued.
    fn request_eggpool_intent(
        &self,
        intent: &EggpoolIntentRequest,
        generation: u64,
    ) -> Result<(), FrontError>;

    /// Report what this frontend currently has open in the cron detail view.
    ///
    /// # Errors
    ///
    /// Returns [`FrontError::ChannelFull`] when the request could not be
    /// queued.
    fn request_cron_intent(
        &self,
        system_id: Option<&str>,
        job: Option<&str>,
        display_history: usize,
        generation: u64,
    ) -> Result<(), FrontError>;
}

impl ControlSink for FrontendSender {
    fn request_reload(&self, generation: u64) -> Result<(), FrontError> {
        self.request_reload(generation)
    }

    fn request_eggpool_intent(
        &self,
        intent: &EggpoolIntentRequest,
        generation: u64,
    ) -> Result<(), FrontError> {
        self.request_eggpool_intent(intent.active, intent.period, intent.refresh, generation)
    }

    fn request_cron_intent(
        &self,
        system_id: Option<&str>,
        job: Option<&str>,
        display_history: usize,
        generation: u64,
    ) -> Result<(), FrontError> {
        self.request_cron_intent(system_id, job, display_history, generation)
    }
}

/// The read side of a frontend connection, and the only socket owner.
pub struct FrameStream {
    connection: Connection,
    requests: mpsc::Receiver<DaemonRequest>,
}

impl FrameStream {
    /// Pull the next frame, writing any pending request first.
    ///
    /// # Errors
    ///
    /// Returns [`FrontError::Disconnected`] when the daemon closed the
    /// connection, and a decode or protocol error when a frame violated the
    /// channel contract.
    pub async fn next(&mut self) -> Result<FrontendFrame, FrontError> {
        loop {
            // Flush whatever the peer would not take earlier before considering
            // another request. A backpressured request must never be appended
            // behind a frame in flight, and the single queued slot belongs to
            // the newest document rather than to an ordered request backlog.
            let flushed = self
                .connection
                .flush_outbound()
                .map_err(FrontError::Transport)?;
            if flushed && self.connection.outbound_clear() {
                if let Ok(request) = self.requests.try_recv() {
                    self.connection
                        .write_frame(&request)
                        .map_err(FrontError::Transport)?;
                    // Drive the frame as far as the peer accepts it now; the
                    // next iteration finishes any tail before pulling another
                    // request, so nothing can overwrite it.
                    self.connection
                        .flush_outbound()
                        .map_err(FrontError::Transport)?;
                }
            }
            if let Some(frame) = self
                .connection
                .try_read_frame::<FrontendFrame>()
                .map_err(FrontError::Transport)?
            {
                return Ok(frame);
            }
            let mut read_buffer = [0_u8; READ_BUFFER_BYTES];
            let received = match self.connection.read_available(&mut read_buffer) {
                Ok(count) => {
                    self.connection
                        .push_bytes(&read_buffer[..count])
                        .map_err(FrontError::Transport)?;
                    true
                }
                // Nothing is available right now; the payload is incomplete.
                Err(TransportError::WouldBlock) => false,
                Err(TransportError::Disconnected) => return Err(FrontError::Disconnected),
                Err(error) => return Err(FrontError::Transport(error)),
            };
            if received {
                // New bytes are in hand, so check again immediately; yield so
                // a streaming peer cannot starve the rest of the runtime.
                tokio::task::yield_now().await;
            } else {
                // No new bytes arrived and the frame is still incomplete.
                // Yielding here would spin at full speed whenever the length
                // prefix is buffered but the body is not; sleep instead, and
                // loop immediately again once a read makes progress.
                tokio::time::sleep(FRAME_IDLE_WAIT).await;
            }
        }
    }

    /// Wait for a frame that ends the session, bounded.
    ///
    /// # Errors
    ///
    /// Propagates any transport or decode failure, and reports
    /// [`FrontError::Timeout`] rather than hanging when the daemon neither
    /// replies nor closes.
    pub async fn next_terminal(&mut self) -> Result<FrontendFrame, FrontError> {
        tokio::time::timeout(TERMINAL_FRAME_TIMEOUT, self.next())
            .await
            .map_err(|_| FrontError::Timeout)?
    }
}

/// Why a frontend could not talk to its daemon.
#[derive(Debug, thiserror::Error)]
pub enum FrontError {
    /// The connection failed or closed.
    #[error("the client daemon connection failed: {0}")]
    Transport(#[source] TransportError),
    /// A frame header violated the channel contract.
    #[error("the client daemon sent an invalid frame: {0}")]
    Decode(#[source] DecodeError),
    /// A frame body was not a valid value.
    #[error("the client daemon sent a malformed frame: {0}")]
    Malformed(String),
    /// The daemon closed the connection.
    #[error("the client daemon closed the connection")]
    Disconnected,
    /// The daemon did not answer a terminal request in time.
    #[error("the client daemon did not answer in time")]
    Timeout,
    /// Too many requests are outstanding and unacknowledged.
    #[error("the client daemon has not acknowledged recent requests")]
    ChannelFull,
}

impl FrontError {
    /// Whether the daemon is gone rather than misbehaving.
    #[must_use]
    pub fn is_disconnect(&self) -> bool {
        matches!(self, Self::Disconnected)
    }
}

/// Encode a frame for tests and for bounded CLI probes.
pub fn encode<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, FrontError> {
    encode_frame(value).map_err(|error| FrontError::Malformed(error.to_string()))
}

/// A first document for a frontend that has not received one.
///
/// Not a fallback: this exists so `AppState` has a structurally valid starting
/// point and so tests can assert what a TUI renders before any state arrives.
#[must_use]
pub fn placeholder_snapshot() -> FrontendSnapshot {
    FrontendSnapshot::empty(Vec::new())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::clientd::ipc;
    use crate::clientd::protocol::{DaemonRequest, HelloPayload, LEN_PREFIX_BYTES};
    use std::time::Duration;

    /// Three large requests cannot all fit in the socket at once. A request
    /// that is still in flight must keep the following ones in the bounded
    /// request channel, not overwrite them in the single latest-document slot.
    #[tokio::test]
    async fn backpressured_requests_are_written_in_order_without_overwrite() {
        let dir = std::env::temp_dir().join(format!(
            "gregg-frontend-writes-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("gregg-client-test.sock");

        let mut listener = ipc::bind(std::slice::from_ref(&path)).expect("binds");
        let link = FrontendLink::connect(std::slice::from_ref(&path)).expect("connects");
        let (sender, mut frames) = link.split();

        let big = "x".repeat(1024 * 1024);
        for generation in 1..=3_u64 {
            sender
                .request_cron_intent(
                    None,
                    Some(&big),
                    usize::try_from(generation).expect("test generation fits usize"),
                    generation,
                )
                .expect("the bounded request channel has room");
        }

        let server = async {
            let mut connection = listener.accept().await.expect("accepts");
            let mut read_buffer = vec![0_u8; 64 * 1024];
            let mut received = Vec::new();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
            while received.len() < 3 {
                while let Some(frame) = connection
                    .try_read_frame::<DaemonRequest>()
                    .expect("frames stay parsed")
                {
                    received.push(frame);
                }
                if received.len() == 3 {
                    break;
                }
                match connection.read_available(&mut read_buffer) {
                    Ok(count) => connection
                        .push_bytes(&read_buffer[..count])
                        .expect("buffered bytes fit"),
                    Err(TransportError::WouldBlock) => {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                    Err(error) => panic!("server read failed: {error}"),
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "timed out waiting for the three requests"
                );
            }
            connection
                .write_frame(&FrontendFrame::Hello(Box::new(HelloPayload {
                    protocol_version: PROTOCOL_VERSION,
                    version: "test".to_owned(),
                    daemon_id: "0123456789abcdef".to_owned(),
                    current_generation: 0,
                })))
                .expect("writes hello");
            received
        };

        let (frame, received) = tokio::join!(frames.next(), server);
        assert!(matches!(
            frame.expect("the hello arrives after the writes"),
            FrontendFrame::Hello(_)
        ));
        assert_eq!(received.len(), 3);
        for (index, frame) in received.iter().enumerate() {
            match frame {
                DaemonRequest::SetCronIntent {
                    job, generation, ..
                } => {
                    assert_eq!(
                        *generation,
                        index as u64 + 1,
                        "requests must arrive in the order they were sent"
                    );
                    assert_eq!(job.as_deref(), Some(big.as_str()));
                }
                other => panic!("unexpected request: {other:?}"),
            }
        }
        ipc::cleanup(&path);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A frame whose length prefix arrived but whose body is still incomplete
    /// must park on the idle sleep instead of spinning on `yield_now`.
    #[tokio::test(start_paused = true)]
    async fn a_partial_frame_sleeps_instead_of_busy_spinning() {
        use std::future::Future as _;
        use std::io::Write as _;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::task::{Context, Poll, Wake, Waker};

        struct WakeCounter(AtomicUsize);
        impl Wake for WakeCounter {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
            fn wake_by_ref(self: &Arc<Self>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "gregg-frontend-partial-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("gregg-client-test.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).expect("binds raw socket");
        let link = FrontendLink::connect(std::slice::from_ref(&path)).expect("connects");
        let (_sender, mut frames) = link.split();
        let (mut server, _) = listener.accept().expect("accepts the frontend");

        let hello = FrontendFrame::Hello(Box::new(HelloPayload {
            protocol_version: PROTOCOL_VERSION,
            version: "test".to_owned(),
            daemon_id: "0123456789abcdef".to_owned(),
            current_generation: 0,
        }));
        let encoded = encode_frame(&hello).expect("encodes");
        let split_at = LEN_PREFIX_BYTES + 2;
        assert!(
            encoded.len() > split_at,
            "the frame must have a longer body"
        );
        server
            .write_all(&encoded[..split_at])
            .expect("writes a partial frame");

        let wake_counter = Arc::new(WakeCounter(AtomicUsize::new(0)));
        let waker = Waker::from(Arc::clone(&wake_counter));
        let mut context = Context::from_waker(&waker);
        let mut next = Box::pin(frames.next());
        // First poll consumes the bytes that did arrive and yields once after
        // making progress.
        assert!(matches!(next.as_mut().poll(&mut context), Poll::Pending));
        let baseline = wake_counter.0.load(Ordering::SeqCst);
        // With the prefix buffered and no new bytes, another poll must park on
        // the idle sleep. `yield_now` would wake itself on every poll instead.
        for _ in 0..8 {
            assert!(matches!(next.as_mut().poll(&mut context), Poll::Pending));
        }
        assert_eq!(
            wake_counter.0.load(Ordering::SeqCst),
            baseline,
            "an incomplete frame with no new bytes must sleep rather than re-wake itself"
        );
        drop(next);

        // Completing the body still delivers the frame.
        server
            .write_all(&encoded[split_at..])
            .expect("writes the rest of the frame");
        let frame = tokio::time::timeout(Duration::from_secs(5), frames.next())
            .await
            .expect("the completed frame must arrive")
            .expect("reads the frame");
        assert!(matches!(frame, FrontendFrame::Hello(_)), "got {frame:?}");
        ipc::cleanup(&path);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
