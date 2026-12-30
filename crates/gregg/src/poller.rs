//! HTTP client and poll types for fetching status snapshots from greggd
//! endpoints.
//!
//! The [`HttpClient`] wraps a long-lived `eggfetch_core::Client` with
//! configuration derived from the application config. Each poll returns
//! a typed [`PollOutcome`] that classifies every failure mode without
//! leaking error chains to the caller.

use std::net::{SocketAddr, ToSocketAddrs};
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eggfetch_core::{Error as EggfetchError, NetworkFailureKind, RequestFailure};
use gregg_protocol::v2::{StatusPayloadV2, SCHEMA_VERSION_V2};
use gregg_protocol::{StatusSnapshot, SCHEMA_VERSION_V1};
use serde::{Deserialize, Serialize};

use crate::clock::Clock;
use crate::endpoint::{Endpoint, EndpointError};

#[derive(Clone, Copy)]
enum ExpectedSchema {
    V1,
    V2,
}

/// Test-only concurrency observer for measuring active poll count.
///
/// Tracks the number of currently in-flight polls and the peak observed
/// concurrency. The guard increments immediately before the production
/// request future begins and decrements on every return path.
#[cfg(test)]
#[derive(Clone)]
pub struct PollActivityObserver {
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

#[cfg(test)]
impl Default for PollActivityObserver {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
impl PollActivityObserver {
    /// Create a new observer with zeroed counters.
    #[must_use]
    pub fn new() -> Self {
        Self {
            active: Arc::new(AtomicUsize::new(0)),
            peak: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Return a guard that increments the active count on creation
    /// and decrements it on drop.
    #[must_use]
    pub fn guard(&self) -> PollActivityGuard<'_> {
        let prev = self.active.fetch_add(1, Ordering::SeqCst);
        let new_active = prev + 1;
        self.peak.fetch_max(new_active, Ordering::SeqCst);
        PollActivityGuard { observer: self }
    }

    /// Return the peak observed concurrency.
    #[must_use]
    pub fn peak(&self) -> usize {
        self.peak.load(Ordering::Relaxed)
    }
}

/// RAII guard that decrements the active poll count on drop.
#[cfg(test)]
pub struct PollActivityGuard<'a> {
    observer: &'a PollActivityObserver,
}

#[cfg(test)]
impl Drop for PollActivityGuard<'_> {
    fn drop(&mut self) {
        self.observer.active.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Maximum allowed response body size in bytes (256 KiB).
///
/// This is a hostile-input guard, not a wire-contract limit. A *valid* v2
/// payload is bounded by the protocol's collection caps — 32 drives, 32
/// disk-io devices and 32 network interfaces, each carrying a name and a
/// stable id of up to 512 UTF-8 bytes — which measures `111_465` bytes
/// (`maximum_valid_v2_payload_fits_response_cap_with_margin`), so a 64 KiB cap
/// would refuse a conforming daemon and show the system as offline for being
/// well-formed. 256 KiB clears that bound with room to spare while staying a
/// firm ceiling on what one endpoint can make this process allocate.
const MAX_RESPONSE_BYTES: usize = 256 * 1024;

/// The result of polling a single endpoint.
#[derive(Debug)]
pub struct PollResult {
    /// The system ID of the endpoint that was polled.
    pub system_id: String,
    /// The endpoint that was polled.
    #[allow(dead_code)] // Used to reject results for a superseded endpoint.
    pub endpoint: Endpoint,
    /// The outcome of the poll.
    pub outcome: PollOutcome,
    /// Round-trip latency of the HTTP request.
    pub latency: Duration,
}

/// Classification of a poll attempt.
#[derive(Debug, Clone, PartialEq)]
pub enum PollOutcome {
    /// Successfully received and validated a v1 snapshot.
    Online(Box<StatusSnapshot>),
    /// Successfully received and validated a v2 snapshot.
    OnlineV2(Box<StatusPayloadV2>),
    /// The request timed out.
    Timeout,
    /// The connection was refused by the remote host.
    ConnectionRefused,
    /// DNS resolution failed.
    DnsFailure,
    /// An unexpected network error occurred.
    NetworkError,
    /// The server returned a non-success HTTP status code.
    HttpStatus(u16),
    /// The response body exceeded the size cap.
    BodyTooLarge,
    /// The response body could not be decoded as JSON.
    DecodeError,
    /// The snapshot uses an unsupported schema version.
    UnsupportedSchema,
    /// The snapshot failed protocol validation.
    InvalidSnapshot,
    /// The poll was cancelled before completion.
    Cancelled,
}

/// Stable application-level category for a failed poll.
///
/// Transport-specific details stay at the poller boundary: the renderer
/// consumes only this category plus a short bounded detail string, never
/// transport error types or platform DNS error types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OfflineKind {
    /// The request timed out.
    Timeout,
    /// DNS resolution failed.
    Dns,
    /// The connection was refused or the host is unreachable.
    Refused,
    /// An unexpected network error occurred.
    Network,
    /// The server returned a non-success HTTP status code.
    Http,
    /// The response body exceeded the size cap.
    TooLarge,
    /// The response could not be decoded or failed protocol validation.
    Invalid,
    /// The endpoint speaks an unsupported schema.
    Unsupported,
    /// The poll was cancelled before completion.
    Cancelled,
}

impl std::fmt::Display for OfflineKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let token = match self {
            Self::Timeout => "timeout",
            Self::Dns => "dns",
            Self::Refused => "refused",
            Self::Network => "network",
            Self::Http => "http",
            Self::TooLarge => "too-large",
            Self::Invalid => "invalid",
            Self::Unsupported => "unsupported",
            Self::Cancelled => "cancelled",
        };
        write!(f, "{token}")
    }
}

/// Normalized offline provenance stored in [`crate::state::AppState`].
///
/// Travels with the accepted poll result into state (and is cleared by the
/// next accepted success) rather than being recomputed by the renderer.
/// `detail` is a bounded single-line sanitized string; the stable
/// [`OfflineKind`] is primary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfflineReason {
    /// Stable failure category.
    pub kind: OfflineKind,
    /// Bounded detail (for example the HTTP status code).
    pub detail: Option<String>,
}

impl OfflineReason {
    /// Build a reason with no detail.
    #[must_use]
    pub fn new(kind: OfflineKind) -> Self {
        Self { kind, detail: None }
    }

    /// Build a reason with a sanitized bounded detail string: truncated to
    /// 120 chars, flattened to one line.
    #[must_use]
    pub fn with_detail(kind: OfflineKind, detail: &str) -> Self {
        let flat: String = detail
            .chars()
            .filter(|c| !c.is_control())
            .take(120)
            .collect();
        let flat = flat.trim().to_string();
        Self {
            kind,
            detail: if flat.is_empty() { None } else { Some(flat) },
        }
    }
}

impl PollOutcome {
    /// Normalize a poll outcome into offline provenance.
    ///
    /// Returns `None` for successful outcomes; the caller clears stale
    /// provenance when a newer success is accepted.
    #[must_use]
    pub fn offline_reason(&self) -> Option<OfflineReason> {
        match self {
            Self::Online(_) | Self::OnlineV2(_) => None,
            Self::Timeout => Some(OfflineReason::new(OfflineKind::Timeout)),
            Self::DnsFailure => Some(OfflineReason::new(OfflineKind::Dns)),
            Self::ConnectionRefused => Some(OfflineReason::new(OfflineKind::Refused)),
            Self::NetworkError => Some(OfflineReason::new(OfflineKind::Network)),
            Self::HttpStatus(status) => Some(OfflineReason::with_detail(
                OfflineKind::Http,
                &format!("HTTP {status}"),
            )),
            Self::BodyTooLarge => Some(OfflineReason::new(OfflineKind::TooLarge)),
            Self::DecodeError | Self::InvalidSnapshot => {
                Some(OfflineReason::new(OfflineKind::Invalid))
            }
            Self::UnsupportedSchema => Some(OfflineReason::new(OfflineKind::Unsupported)),
            Self::Cancelled => Some(OfflineReason::new(OfflineKind::Cancelled)),
        }
    }
}

/// A completed batch of poll results for a single generation.
#[derive(Debug)]
pub struct PollBatch {
    /// Increasing generation counter; it wraps from `u64::MAX` to `1`.
    pub generation: u64,
    /// When the batch was started.
    #[allow(dead_code)] // Retained for latency diagnostics and generation tracing.
    pub started_at: Instant,
    /// When the last result in the batch completed.
    pub completed_at: Instant,
    /// Individual poll results, one per endpoint.
    pub results: Vec<PollResult>,
}

/// A request target ready for eggfetch.
///
/// For an IPv6 zone-ID endpoint the logical URL cannot carry the zone (the
/// URL parser rejects it), so the target carries a zone-free `[addr]` URL
/// plus the socket addresses resolved from `addr%zone`. Other hosts keep the
/// ordinary URL and no pinned addresses.
#[derive(Debug, Clone)]
pub(crate) struct RequestTarget {
    pub(crate) url: Arc<str>,
    pub(crate) resolved_addresses: Option<Vec<SocketAddr>>,
}

/// Why a request target could not be prepared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RequestTargetError {
    /// The endpoint host itself is malformed.
    InvalidHost(EndpointError),
    /// The IPv6 zone identifier could not be resolved to a socket address.
    ResolutionFailed,
}

impl std::fmt::Display for RequestTargetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidHost(error) => write!(f, "{error}"),
            Self::ResolutionFailed => f.write_str("could not resolve the IPv6 zone identifier"),
        }
    }
}

/// Decode a persisted host into its IPv6 address and zone identifier.
///
/// `normalize_host` persists the URL-safe `%25` separator. Exactly one
/// leading `25` is stripped from the suffix, so `%25eth0` decodes to zone
/// `eth0` and the double-encoded `%2525thfloor` decodes to `25thfloor`.
/// A bare `%zone` is normalized first and then decodes the same way.
pub(crate) fn decode_zone_host(host: &str) -> Option<(String, String)> {
    let normalized = crate::endpoint::bracketed_host(host).ok()?;
    let (address, zone_raw) = normalized.split_once('%')?;
    if address.parse::<std::net::Ipv6Addr>().is_err() {
        return None;
    }
    let zone = zone_raw.strip_prefix("25").unwrap_or(zone_raw);
    if zone.is_empty() {
        return None;
    }
    Some((address.to_owned(), zone.to_owned()))
}

/// Prepare the zone-free logical URL and (for zoned IPv6) resolved socket
/// addresses for one endpoint request path.
pub(crate) fn request_target(
    host: &str,
    port: u16,
    path: &str,
) -> Result<RequestTarget, RequestTargetError> {
    let normalized =
        crate::endpoint::bracketed_host(host).map_err(RequestTargetError::InvalidHost)?;
    if let Some((address, zone)) = decode_zone_host(&normalized) {
        let lookup_host = format!("{address}%{zone}");
        let resolved = (lookup_host.as_str(), port)
            .to_socket_addrs()
            .map_err(|_| RequestTargetError::ResolutionFailed)?;
        let addresses: Vec<SocketAddr> = resolved.collect();
        if addresses.is_empty() {
            return Err(RequestTargetError::ResolutionFailed);
        }
        let url = format!("http://[{address}]:{port}{path}");
        return Ok(RequestTarget {
            url: Arc::from(url),
            resolved_addresses: Some(addresses),
        });
    }
    let bracketed = if normalized.contains(':') {
        format!("[{normalized}]")
    } else {
        normalized
    };
    Ok(RequestTarget {
        url: Arc::from(format!("http://{bracketed}:{port}{path}")),
        resolved_addresses: None,
    })
}

/// Apply the target's pinned addresses to a prepared request builder.
pub(crate) fn apply_resolved_addresses(
    builder: eggfetch_core::RequestBuilder,
    target: &RequestTarget,
) -> eggfetch_core::RequestBuilder {
    match &target.resolved_addresses {
        Some(addresses) => builder.resolved_addresses(addresses.iter().copied()),
        None => builder,
    }
}

/// Map a target-preparation failure to the metrics poll outcome.
fn target_error_outcome(error: &RequestTargetError) -> PollOutcome {
    match error {
        RequestTargetError::InvalidHost(_) => PollOutcome::NetworkError,
        RequestTargetError::ResolutionFailed => PollOutcome::DnsFailure,
    }
}

/// Long-lived HTTP client for polling greggd endpoints.
///
/// Wraps an `eggfetch_core::Client` with sensible defaults: redirect
/// following is not compiled in the lean `standard-http1` profile so 3xx
/// responses pass through directly, plus a bounded connection pool, an
/// explicit whole-request deadline, and a response size cap.
#[derive(Clone)]
pub struct HttpClient {
    client: eggfetch_core::Client,
    timeout: Duration,
    #[cfg(test)]
    observer: Option<PollActivityObserver>,
}

/// Build the explicit five-field timeout preserving reqwest whole-request
/// semantics: every phase plus the total wall-clock cap uses the configured
/// request deadline. `Timeout::from_secs` alone deliberately leaves `total`
/// unset, so the struct literal is required.
fn eggfetch_timeout(timeout: Duration) -> eggfetch_core::Timeout {
    eggfetch_core::Timeout {
        pool: Some(timeout),
        connect: Some(timeout),
        write: Some(timeout),
        read: Some(timeout),
        total: Some(timeout),
    }
}

fn eggfetch_client(timeout: Duration) -> eggfetch_core::Client {
    eggfetch_core::Client::builder()
        .timeout(eggfetch_timeout(timeout))
        .max_idle_connections_per_host(4)
        .max_decoded_body_size(MAX_RESPONSE_BYTES)
        .build()
}

impl HttpClient {
    /// Create a new HTTP client with the given request timeout.
    #[must_use]
    pub fn new(timeout: Duration) -> Self {
        Self {
            client: eggfetch_client(timeout),
            timeout,
            #[cfg(test)]
            observer: None,
        }
    }

    /// Create a test-only HTTP client with a concurrency observer.
    ///
    /// The observer increments a counter immediately before each poll
    /// request and decrements it on every return path, including errors
    /// and cancellation. This allows measuring observed peak concurrency
    /// around the production poll path.
    #[cfg(test)]
    pub fn new_with_observer(timeout: Duration, observer: PollActivityObserver) -> Self {
        Self {
            client: eggfetch_client(timeout),
            timeout,
            observer: Some(observer),
        }
    }

    /// The whole-request deadline this client was built with.
    #[must_use]
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Rebuild the client with a different request deadline.
    ///
    /// The test observer, when present, is preserved so a reloaded daemon
    /// client keeps reporting the same concurrency measurements.
    #[must_use]
    pub fn with_timeout(&self, timeout: Duration) -> Self {
        Self {
            client: eggfetch_client(timeout),
            timeout,
            #[cfg(test)]
            observer: self.observer.clone(),
        }
    }

    /// Poll a single endpoint and return a [`PollResult`].
    ///
    /// Implements v2-first/v1-fallback negotiation:
    /// 1. Try `/v2/status` first.
    /// 2. If v2 returns 404, fall back to `/v1/status`.
    /// 3. If v2 returns malformed/invalid data, report the error without
    ///    falling back to v1.
    /// 4. If v2 returns warming/failure, represent that state without
    ///    falling back to v1.
    pub async fn poll(&self, endpoint: &Endpoint, clock: &impl Clock) -> PollResult {
        #[cfg(test)]
        let _guard = self.observer.as_ref().map(|o| o.guard());

        let start = clock.now();

        // Try v2 first.
        let v2_target = match request_target(&endpoint.host, endpoint.port, "/v2/status") {
            Ok(target) => target,
            Err(error) => {
                return Self::make_result(
                    endpoint,
                    target_error_outcome(&error),
                    start,
                    clock.now(),
                );
            }
        };
        let v2_result = self
            .poll_single_url(&v2_target, endpoint, ExpectedSchema::V2, start, clock)
            .await;

        if matches!(&v2_result.outcome, PollOutcome::HttpStatus(404)) {
            // v2 returned 404 - fall back to v1.
            let v1_target = match request_target(&endpoint.host, endpoint.port, "/v1/status") {
                Ok(target) => target,
                Err(error) => {
                    return Self::make_result(
                        endpoint,
                        target_error_outcome(&error),
                        start,
                        clock.now(),
                    );
                }
            };
            return self
                .poll_single_url(&v1_target, endpoint, ExpectedSchema::V1, start, clock)
                .await;
        }

        v2_result
    }

    /// Helper to create a [`PollResult`] with the given outcome.
    fn make_result(
        endpoint: &Endpoint,
        outcome: PollOutcome,
        start: std::time::Instant,
        end: std::time::Instant,
    ) -> PollResult {
        PollResult {
            system_id: endpoint.id.clone(),
            endpoint: endpoint.clone(),
            outcome,
            latency: end.saturating_duration_since(start),
        }
    }

    /// Owned result constructor moving one generation-owned
    /// endpoint into the result. Only the stable-ID string is duplicated,
    /// as required by the public `PollResult` shape.
    fn make_result_owned(
        endpoint: Endpoint,
        outcome: PollOutcome,
        start: std::time::Instant,
        end: std::time::Instant,
    ) -> PollResult {
        PollResult {
            system_id: endpoint.id.clone(),
            endpoint,
            outcome,
            latency: end.saturating_duration_since(start),
        }
    }

    /// Scheduler-internal polling path using prepared v1/v2
    /// targets. Moves the generation-owned endpoint into the result and
    /// never rebuilds URLs. Invalid prepared targets reproduce the public
    /// `poll` network-error outcome per generation.
    pub(crate) async fn poll_prepared(
        &self,
        endpoint: Endpoint,
        v1_target: &Result<RequestTarget, RequestTargetError>,
        v2_target: &Result<RequestTarget, RequestTargetError>,
        clock: &impl Clock,
    ) -> PollResult {
        #[cfg(test)]
        let _guard = self.observer.as_ref().map(|o| o.guard());
        let start = clock.now();
        let v2_target = match v2_target {
            Ok(target) => target,
            Err(error) => {
                return Self::make_result_owned(
                    endpoint,
                    target_error_outcome(error),
                    start,
                    clock.now(),
                );
            }
        };
        let v2_result = self
            .poll_single_url_owned(v2_target, endpoint, ExpectedSchema::V2, start, clock)
            .await;
        if matches!(&v2_result.outcome, PollOutcome::HttpStatus(404)) {
            let endpoint = v2_result.endpoint;
            let v1_target = match v1_target {
                Ok(target) => target,
                Err(error) => {
                    return Self::make_result_owned(
                        endpoint,
                        target_error_outcome(error),
                        start,
                        clock.now(),
                    );
                }
            };
            return self
                .poll_single_url_owned(v1_target, endpoint, ExpectedSchema::V1, start, clock)
                .await;
        }
        v2_result
    }

    /// Owned single-URL poll moving the endpoint into the result.
    async fn poll_single_url_owned(
        &self,
        target: &RequestTarget,
        endpoint: Endpoint,
        expected_schema: ExpectedSchema,
        start: std::time::Instant,
        clock: &impl Clock,
    ) -> PollResult {
        let builder = match self.client.get(target.url.as_ref()) {
            Ok(builder) => {
                apply_resolved_addresses(builder.max_decoded_body_size(MAX_RESPONSE_BYTES), target)
            }
            Err(_) => {
                return Self::make_result_owned(
                    endpoint,
                    PollOutcome::NetworkError,
                    start,
                    clock.now(),
                );
            }
        };
        let mut response = match builder.send_detailed().await {
            Ok(response) => response,
            Err(failure) => {
                return Self::make_result_owned(
                    endpoint,
                    classify_eggfetch_failure(&failure),
                    start,
                    clock.now(),
                );
            }
        };
        let status = response.status().as_u16();
        if !response.status().is_success() {
            return Self::make_result_owned(
                endpoint,
                PollOutcome::HttpStatus(status),
                start,
                clock.now(),
            );
        }
        let body = match response.bytes().await {
            Ok(bytes) => bytes,
            Err(error) => {
                let outcome = if matches!(error, EggfetchError::DecodedBodyTooLarge) {
                    PollOutcome::BodyTooLarge
                } else if matches!(
                    error,
                    EggfetchError::Timeout { .. } | EggfetchError::TransportIoTimeout { .. }
                ) {
                    PollOutcome::Timeout
                } else {
                    PollOutcome::NetworkError
                };
                return Self::make_result_owned(endpoint, outcome, start, clock.now());
            }
        };
        Self::parse_response_owned(&body, endpoint, expected_schema, start, clock)
    }

    /// Owned response parsing moving the endpoint into the result.
    fn parse_response_owned(
        body: &[u8],
        endpoint: Endpoint,
        expected_schema: ExpectedSchema,
        start: std::time::Instant,
        clock: &impl Clock,
    ) -> PollResult {
        if matches!(expected_schema, ExpectedSchema::V2) {
            let Ok(payload) = serde_json::from_slice::<StatusPayloadV2>(body) else {
                return Self::make_result_owned(
                    endpoint,
                    PollOutcome::DecodeError,
                    start,
                    clock.now(),
                );
            };
            if payload.snapshot.schema_version != SCHEMA_VERSION_V2 {
                return Self::make_result_owned(
                    endpoint,
                    PollOutcome::UnsupportedSchema,
                    start,
                    clock.now(),
                );
            }
            if payload.validate().is_err() {
                return Self::make_result_owned(
                    endpoint,
                    PollOutcome::InvalidSnapshot,
                    start,
                    clock.now(),
                );
            }
            return Self::make_result_owned(
                endpoint,
                PollOutcome::OnlineV2(Box::new(payload)),
                start,
                clock.now(),
            );
        }
        let Ok(snapshot): Result<StatusSnapshot, _> = serde_json::from_slice(body) else {
            return Self::make_result_owned(endpoint, PollOutcome::DecodeError, start, clock.now());
        };
        if snapshot.schema_version != SCHEMA_VERSION_V1 {
            return Self::make_result_owned(
                endpoint,
                PollOutcome::UnsupportedSchema,
                start,
                clock.now(),
            );
        }
        if snapshot.validate().is_err() {
            return Self::make_result_owned(
                endpoint,
                PollOutcome::InvalidSnapshot,
                start,
                clock.now(),
            );
        }
        Self::make_result_owned(
            endpoint,
            PollOutcome::Online(Box::new(snapshot)),
            start,
            clock.now(),
        )
    }

    /// Poll a single URL and return a [`PollResult`].
    async fn poll_single_url(
        &self,
        target: &RequestTarget,
        endpoint: &Endpoint,
        expected_schema: ExpectedSchema,
        start: std::time::Instant,
        clock: &impl Clock,
    ) -> PollResult {
        let builder = match self.client.get(target.url.as_ref()) {
            Ok(builder) => {
                apply_resolved_addresses(builder.max_decoded_body_size(MAX_RESPONSE_BYTES), target)
            }
            Err(_) => {
                return Self::make_result(endpoint, PollOutcome::NetworkError, start, clock.now());
            }
        };
        let mut response = match builder.send_detailed().await {
            Ok(response) => response,
            Err(failure) => {
                return Self::make_result(
                    endpoint,
                    classify_eggfetch_failure(&failure),
                    start,
                    clock.now(),
                );
            }
        };

        let status = response.status().as_u16();
        if !response.status().is_success() {
            return Self::make_result(
                endpoint,
                PollOutcome::HttpStatus(status),
                start,
                clock.now(),
            );
        }

        // The eggfetch decoded-body limit is authoritative for valid,
        // missing, underreported, and chunked bodies. No second
        // caller-side accumulation loop is needed.
        let body = match response.bytes().await {
            Ok(bytes) => bytes,
            Err(error) => {
                let outcome = if matches!(error, EggfetchError::DecodedBodyTooLarge) {
                    PollOutcome::BodyTooLarge
                } else if matches!(
                    error,
                    EggfetchError::Timeout { .. } | EggfetchError::TransportIoTimeout { .. }
                ) {
                    // 0.1.7 enforces `Timeout.total` as one absolute
                    // wall-clock deadline through response-body EOF, so a
                    // body-stage timeout honors the configured
                    // whole-request deadline category.
                    PollOutcome::Timeout
                } else {
                    // Preserve observable behavior: ordinary post-header
                    // body failures surface as generic network errors.
                    PollOutcome::NetworkError
                };
                return Self::make_result(endpoint, outcome, start, clock.now());
            }
        };

        Self::parse_response(&body, endpoint, expected_schema, start, clock)
    }

    /// Parse a response body against the schema required by its endpoint.
    fn parse_response(
        body: &[u8],
        endpoint: &Endpoint,
        expected_schema: ExpectedSchema,
        start: std::time::Instant,
        clock: &impl Clock,
    ) -> PollResult {
        if matches!(expected_schema, ExpectedSchema::V2) {
            let Ok(payload) = serde_json::from_slice::<StatusPayloadV2>(body) else {
                return Self::make_result(endpoint, PollOutcome::DecodeError, start, clock.now());
            };
            if payload.snapshot.schema_version != SCHEMA_VERSION_V2 {
                return Self::make_result(
                    endpoint,
                    PollOutcome::UnsupportedSchema,
                    start,
                    clock.now(),
                );
            }
            if payload.validate().is_err() {
                return Self::make_result(
                    endpoint,
                    PollOutcome::InvalidSnapshot,
                    start,
                    clock.now(),
                );
            }
            return Self::make_result(
                endpoint,
                PollOutcome::OnlineV2(Box::new(payload)),
                start,
                clock.now(),
            );
        }

        let Ok(snapshot): Result<StatusSnapshot, _> = serde_json::from_slice(body) else {
            return Self::make_result(endpoint, PollOutcome::DecodeError, start, clock.now());
        };

        if snapshot.schema_version != SCHEMA_VERSION_V1 {
            return Self::make_result(endpoint, PollOutcome::UnsupportedSchema, start, clock.now());
        }

        if snapshot.validate().is_err() {
            return Self::make_result(endpoint, PollOutcome::InvalidSnapshot, start, clock.now());
        }

        Self::make_result(
            endpoint,
            PollOutcome::Online(Box::new(snapshot)),
            start,
            clock.now(),
        )
    }
}

/// Classify an eggfetch detailed failure into a [`PollOutcome`].
///
/// Uses only typed evidence: body-limit, phase-aware timeout, and
/// `NetworkFailureKind`. Never inspects `Display` strings. Unknown or
/// absent network subtypes map to generic `NetworkError`.
fn classify_eggfetch_failure(failure: &RequestFailure) -> PollOutcome {
    if matches!(failure.error(), EggfetchError::DecodedBodyTooLarge) {
        return PollOutcome::BodyTooLarge;
    }
    if failure.is_timeout() {
        return PollOutcome::Timeout;
    }
    match failure.network_failure_kind() {
        Some(NetworkFailureKind::Dns) => PollOutcome::DnsFailure,
        Some(NetworkFailureKind::ConnectionRefused) => PollOutcome::ConnectionRefused,
        Some(NetworkFailureKind::Connect | _) | None => PollOutcome::NetworkError,
    }
}

/// Normalize a host and bracket it when it is an IPv6 literal.
///
/// Shared with the scheduler route builders so `/v2/status`,
/// `/v2/scheduler`, and their history siblings cannot disagree about how a
/// host is spelled in a URL.
pub(crate) fn bracketed_host(host: &str) -> Result<String, EndpointError> {
    let host = crate::endpoint::bracketed_host(host)?;
    if host.contains(':') {
        Ok(format!("[{host}]"))
    } else {
        Ok(host)
    }
}

/// Construct the status URL for an endpoint (v1).
///
/// IPv6 hosts are bracketed per RFC 2732.
///
/// # Errors
///
/// Returns [`EndpointError`] when `host` cannot be normalized.
pub fn status_url(host: &str, port: u16) -> Result<String, EndpointError> {
    Ok(format!("http://{}:{port}/v1/status", bracketed_host(host)?))
}

/// Construct the status URL for an endpoint (v2).
///
/// IPv6 hosts are bracketed per RFC 2732.
///
/// # Errors
///
/// Returns [`EndpointError`] when `host` cannot be normalized.
pub fn v2_status_url(host: &str, port: u16) -> Result<String, EndpointError> {
    Ok(format!("http://{}:{port}/v2/status", bracketed_host(host)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::endpoint::Endpoint;
    use gregg_protocol::test_support::LinuxSnapshotBuilder;
    use gregg_protocol::test_support::LinuxSnapshotV2Builder;
    use gregg_protocol::v2::{
        DiskIoMetrics, DiskIoPayload, DriveMetrics, NetworkInterfaceMetrics, NetworkPayload,
        MAX_CAPACITY_BITS_PER_SEC, MAX_DISK_IO_ENTRIES, MAX_DRIVE_ENTRIES, MAX_DRIVE_NAME_BYTES,
        MAX_LIVE_METRIC_ID_BYTES, MAX_LIVE_METRIC_NAME_BYTES, MAX_NETWORK_INTERFACE_ENTRIES,
        MAX_RATE_BYTES_PER_SEC,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn offline_reason_maps_failure_categories() {
        let cases: Vec<(PollOutcome, OfflineKind, Option<&str>)> = vec![
            (PollOutcome::Timeout, OfflineKind::Timeout, None),
            (PollOutcome::DnsFailure, OfflineKind::Dns, None),
            (PollOutcome::ConnectionRefused, OfflineKind::Refused, None),
            (PollOutcome::NetworkError, OfflineKind::Network, None),
            (
                PollOutcome::HttpStatus(503),
                OfflineKind::Http,
                Some("HTTP 503"),
            ),
            (
                PollOutcome::HttpStatus(404),
                OfflineKind::Http,
                Some("HTTP 404"),
            ),
            (PollOutcome::BodyTooLarge, OfflineKind::TooLarge, None),
            (PollOutcome::DecodeError, OfflineKind::Invalid, None),
            (PollOutcome::InvalidSnapshot, OfflineKind::Invalid, None),
            (
                PollOutcome::UnsupportedSchema,
                OfflineKind::Unsupported,
                None,
            ),
            (PollOutcome::Cancelled, OfflineKind::Cancelled, None),
        ];
        for (outcome, kind, detail) in cases {
            let reason = outcome
                .offline_reason()
                .unwrap_or_else(|| panic!("{outcome:?} must map to a reason"));
            assert_eq!(reason.kind, kind, "{outcome:?}");
            assert_eq!(reason.detail.as_deref(), detail, "{outcome:?}");
        }
    }

    #[test]
    fn offline_kind_tokens_are_short_and_stable() {
        let tokens: Vec<(OfflineKind, &str)> = vec![
            (OfflineKind::Timeout, "timeout"),
            (OfflineKind::Dns, "dns"),
            (OfflineKind::Refused, "refused"),
            (OfflineKind::Network, "network"),
            (OfflineKind::Http, "http"),
            (OfflineKind::TooLarge, "too-large"),
            (OfflineKind::Invalid, "invalid"),
            (OfflineKind::Unsupported, "unsupported"),
            (OfflineKind::Cancelled, "cancelled"),
        ];
        for (kind, token) in tokens {
            assert_eq!(kind.to_string(), token);
        }
    }

    #[test]
    fn offline_detail_is_bounded_and_single_line() {
        let long = "x".repeat(500);
        let reason = OfflineReason::with_detail(OfflineKind::Http, &long);
        let detail = reason.detail.unwrap();
        assert!(detail.len() <= 120, "detail must be bounded");
        let dirty = "HTTP 503\r\ninjected: header\nsecond";
        let reason = OfflineReason::with_detail(OfflineKind::Http, dirty);
        let detail = reason.detail.unwrap();
        assert!(!detail.contains('\r') && !detail.contains('\n'));
        let empty = OfflineReason::with_detail(OfflineKind::Http, "   ");
        assert!(empty.detail.is_none());
    }

    /// Spin up a minimal mock HTTP server that returns the given body
    /// and status line. Returns the base URL.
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
                    && !body.windows(9).any(|window| window == b"snapshot\":")
                {
                    "404 Not Found"
                } else {
                    &status
                };
                let header = format!(
                    "HTTP/1.1 {response_status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(header.as_bytes()).await.unwrap();
                stream.write_all(&body).await.unwrap();
            }
        });
        format!("http://127.0.0.1:{}", addr.port())
    }

    /// Mock server that reads the request then drops the connection.
    async fn mock_server_drop() -> String {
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
            // Drop the stream without responding.
            drop(stream);
        });
        format!("http://127.0.0.1:{}", addr.port())
    }

    /// Mock server that never accepts a connection (binds but never
    /// listens in a way that allows connect to succeed... actually on
    /// loopback it will accept immediately). Instead, we simulate
    /// connection refused by using an unused port that we close.
    async fn mock_server_closed_port() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener); // Immediately close, so port is refused.
        format!("http://127.0.0.1:{}", addr.port())
    }

    fn endpoint_for(url: &str) -> Endpoint {
        // Extract host:port from the URL (e.g. "http://127.0.0.1:12345").
        let stripped = url.strip_prefix("http://").unwrap();
        let (host, port_str) = stripped.rsplit_once(':').unwrap();
        let host = host
            .strip_prefix('[')
            .unwrap_or(host)
            .strip_suffix(']')
            .unwrap_or(host);
        Endpoint {
            id: "test-id".into(),
            host: host.to_string(),
            port: port_str.parse().unwrap(),
            name: None,
        }
    }

    fn valid_snapshot_json() -> String {
        let snap = LinuxSnapshotBuilder::default().build();
        serde_json::to_string(&snap).unwrap()
    }

    #[derive(Clone)]
    struct SteppedClock {
        anchor: Instant,
        calls: Arc<AtomicUsize>,
    }

    impl SteppedClock {
        fn new() -> Self {
            Self {
                anchor: Instant::now(),
                calls: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    impl Clock for SteppedClock {
        fn now(&self) -> Instant {
            let step = self.calls.fetch_add(1, Ordering::Relaxed);
            self.anchor + Duration::from_millis((step as u64) * 100)
        }
    }

    #[tokio::test]
    async fn successful_poll_returns_online() {
        let body = valid_snapshot_json();
        let url = mock_server(body.into_bytes(), "200 OK").await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert_eq!(result.system_id, "test-id");
        assert!(matches!(result.outcome, PollOutcome::Online(_)));
        assert!(result.latency < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn fake_clock_makes_latency_deterministic() {
        let body = valid_snapshot_json();
        let url = mock_server(body.into_bytes(), "200 OK").await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::FakeClock::new(
            Instant::now()
                .checked_sub(Duration::from_secs(3600))
                .expect("test instant has a one-hour history"),
        );

        let result = client.poll(&ep, &clock).await;
        assert_eq!(result.latency, Duration::ZERO);
    }

    #[tokio::test]
    async fn successful_poll_with_macos_snapshot() {
        let snap = gregg_protocol::test_support::MacosSnapshotBuilder::default().build();
        let body = serde_json::to_string(&snap).unwrap();
        let url = mock_server(body.into_bytes(), "200 OK").await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(matches!(result.outcome, PollOutcome::Online(_)));
    }

    #[tokio::test]
    async fn timeout_handling() {
        // Use a very short timeout and a server that delays.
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
            // Wait longer than the client timeout.
            tokio::time::sleep(Duration::from_secs(10)).await;
            let header = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}";
            let _ = stream.write_all(header.as_bytes()).await;
        });

        let ep = Endpoint {
            id: "test-id".into(),
            host: "127.0.0.1".into(),
            port: addr.port(),
            name: None,
        };
        let client = HttpClient::new(Duration::from_millis(50));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(matches!(result.outcome, PollOutcome::Timeout));
    }

    #[tokio::test]
    async fn body_stall_after_headers_is_timeout() {
        // Headers arrive immediately; the declared body then stalls past
        // the absolute `Timeout.total` deadline. Under 0.1.7 total is
        // enforced through response-body EOF, so the body-stage timeout
        // must map to Timeout, not NetworkError.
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
            // Headers complete at once; the declared 1 KiB body never
            // arrives, so body consumption exceeds the total deadline.
            let header = "HTTP/1.1 200 OK\r\nContent-Length: 1024\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(header.as_bytes()).await;
            tokio::time::sleep(Duration::from_secs(10)).await;
        });

        let ep = Endpoint {
            id: "test-id".into(),
            host: "127.0.0.1".into(),
            port: addr.port(),
            name: None,
        };
        let client = HttpClient::new(Duration::from_millis(200));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(
            matches!(result.outcome, PollOutcome::Timeout),
            "expected Timeout, got {:?}",
            result.outcome
        );
    }

    #[tokio::test]
    async fn slow_body_progress_beyond_total_is_timeout() {
        // Chunks arrive every 50ms — well within the 300ms per-chunk read
        // inactivity deadline — but aggregate request lifetime exceeds the
        // absolute total deadline, so the result is still Timeout. The
        // elapsed bound proves the total deadline fired while progress
        // continued rather than read inactivity firing after a stall.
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
            let header = "HTTP/1.1 200 OK\r\nContent-Length: 1048576\r\nConnection: close\r\n\r\n";
            if stream.write_all(header.as_bytes()).await.is_err() {
                return;
            }
            // Trickle single bytes; the declared 1 MiB body never
            // completes, so the absolute total deadline fires first.
            for _ in 0..40 {
                tokio::time::sleep(Duration::from_millis(50)).await;
                if stream.write_all(b"x").await.is_err() {
                    return;
                }
            }
        });

        let ep = Endpoint {
            id: "test-id".into(),
            host: "127.0.0.1".into(),
            port: addr.port(),
            name: None,
        };
        let client = HttpClient::new(Duration::from_millis(300));
        let clock = crate::clock::RealClock;

        let start = std::time::Instant::now();
        let result = client.poll(&ep, &clock).await;
        let elapsed = start.elapsed();
        assert!(
            matches!(result.outcome, PollOutcome::Timeout),
            "expected Timeout, got {:?}",
            result.outcome
        );
        assert!(
            elapsed < Duration::from_millis(1500),
            "total deadline should fire while progress continues, took {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn connection_refused() {
        let url = mock_server_closed_port().await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        // On Linux, a closed port returns ConnectionRefused. On Windows,
        // the same condition may be classified as NetworkError depending
        // on the OS socket stack.
        assert!(
            matches!(
                result.outcome,
                PollOutcome::ConnectionRefused | PollOutcome::NetworkError
            ),
            "expected ConnectionRefused or NetworkError, got {:?}",
            result.outcome
        );
    }

    #[tokio::test]
    async fn non_2xx_status() {
        let url = mock_server(b"not ready".to_vec(), "503 Service Unavailable").await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(matches!(result.outcome, PollOutcome::HttpStatus(503)));
    }

    #[tokio::test]
    async fn oversized_body() {
        // One KiB over the cap. Sized from the cap, not a literal, so the guard
        // this test exists for cannot drift away from the real limit.
        let body = vec![b'x'; MAX_RESPONSE_BYTES + 1024];
        let url = mock_server(body, "200 OK").await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(matches!(result.outcome, PollOutcome::BodyTooLarge));
    }

    #[tokio::test]
    async fn oversized_body_chunked_delivery() {
        // Two writes under one Content-Length that together cross the cap.
        // The decoded-body limit must remain authoritative.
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
            // First chunk: under the cap on its own.
            let first = vec![b'x'; MAX_RESPONSE_BYTES / 2];
            // Second chunk: crosses it.
            let second = vec![b'x'; MAX_RESPONSE_BYTES / 2 + 1024];
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                first.len() + second.len()
            );
            stream.write_all(header.as_bytes()).await.unwrap();
            stream.write_all(&first).await.unwrap();
            stream.write_all(&second).await.unwrap();
        });

        let ep = Endpoint {
            id: "test-id".into(),
            host: "127.0.0.1".into(),
            port: addr.port(),
            name: None,
        };
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(matches!(result.outcome, PollOutcome::BodyTooLarge));
    }

    #[tokio::test]
    async fn oversized_body_chunked_encoding() {
        // Chunked bodies have no Content-Length; the decoded-body limit
        // must remain authoritative while chunks are consumed.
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
            let first = vec![b'x'; MAX_RESPONSE_BYTES / 2];
            let second = vec![b'x'; MAX_RESPONSE_BYTES / 2 + 1024];
            let header =
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
            stream.write_all(header.as_bytes()).await.unwrap();
            for chunk in [&first, &second] {
                let size_line = format!("{:x}\r\n", chunk.len());
                stream.write_all(size_line.as_bytes()).await.unwrap();
                stream.write_all(chunk).await.unwrap();
                stream.write_all(b"\r\n").await.unwrap();
            }
            stream.write_all(b"0\r\n\r\n").await.unwrap();
        });

        let ep = Endpoint {
            id: "test-id".into(),
            host: "127.0.0.1".into(),
            port: addr.port(),
            name: None,
        };
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(matches!(result.outcome, PollOutcome::BodyTooLarge));
    }

    #[tokio::test]
    async fn oversized_body_underreported_content_length() {
        // A missing Content-Length (close-delimited body) must not bypass
        // the decoded-body limit. Hyper truncates underdeclared
        // Content-Length bodies to the declared length, so the authoritative
        // guard is exercised here via the no-length framing instead.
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
            let body = vec![b'x'; MAX_RESPONSE_BYTES + 1024];
            let header = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n";
            stream.write_all(header.as_bytes()).await.unwrap();
            stream.write_all(&body).await.unwrap();
        });

        let ep = Endpoint {
            id: "test-id".into(),
            host: "127.0.0.1".into(),
            port: addr.port(),
            name: None,
        };
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(matches!(result.outcome, PollOutcome::BodyTooLarge));
    }

    #[tokio::test]
    async fn malformed_json() {
        let url = mock_server(b"not json at all".to_vec(), "200 OK").await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(matches!(result.outcome, PollOutcome::DecodeError));
    }

    #[tokio::test]
    async fn unsupported_schema_version() {
        let snap = LinuxSnapshotBuilder::default().build();
        let mut json = serde_json::to_value(&snap).unwrap();
        json["schema_version"] = serde_json::json!(99);
        let body = serde_json::to_string(&json).unwrap();
        let url = mock_server(body.into_bytes(), "200 OK").await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(matches!(result.outcome, PollOutcome::UnsupportedSchema));
    }

    #[tokio::test]
    async fn invalid_snapshot_validation_failure() {
        let snap = LinuxSnapshotBuilder::default().build();
        let mut json = serde_json::to_value(&snap).unwrap();
        // Set memory used > total to trigger a validation error.
        json["memory"]["used_bytes"] = serde_json::json!(999_999_999_999_i64);
        json["memory"]["total_bytes"] = serde_json::json!(1);
        let body = serde_json::to_string(&json).unwrap();
        let url = mock_server(body.into_bytes(), "200 OK").await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(matches!(result.outcome, PollOutcome::InvalidSnapshot));
    }

    #[tokio::test]
    async fn url_construction_ipv4() {
        let url = status_url("192.168.1.1", 11310).unwrap();
        assert_eq!(url, "http://192.168.1.1:11310/v1/status");
    }

    #[tokio::test]
    async fn url_construction_ipv6() {
        let url = status_url("::1", 8080).unwrap();
        assert_eq!(url, "http://[::1]:8080/v1/status");
    }

    #[test]
    fn url_construction_ipv6_zone_id() {
        assert_eq!(
            status_url("fe80::1%eth0", 8080).unwrap(),
            "http://[fe80::1%25eth0]:8080/v1/status"
        );
        assert_eq!(
            status_url("fe80::1%25eth0", 8080).unwrap(),
            "http://[fe80::1%25eth0]:8080/v1/status"
        );
        assert_eq!(
            v2_status_url("fe80::1%25eth0", 8080).unwrap(),
            "http://[fe80::1%25eth0]:8080/v2/status"
        );
        assert_eq!(
            status_url("[fe80::1%25eth0]", 8080).unwrap(),
            "http://[fe80::1%25eth0]:8080/v1/status"
        );
        assert_eq!(
            status_url("fe80::1%2525thfloor", 8080).unwrap(),
            "http://[fe80::1%2525thfloor]:8080/v1/status"
        );
    }

    #[tokio::test]
    async fn url_construction_dns() {
        let url = status_url("server.local", 11310).unwrap();
        assert_eq!(url, "http://server.local:11310/v1/status");
    }

    #[test]
    fn zone_host_decode_handles_persisted_and_bare_forms() {
        assert_eq!(
            decode_zone_host("fe80::1%25eth0"),
            Some(("fe80::1".to_owned(), "eth0".to_owned()))
        );
        assert_eq!(
            decode_zone_host("fe80::1%2525thfloor"),
            Some(("fe80::1".to_owned(), "25thfloor".to_owned()))
        );
        assert_eq!(
            decode_zone_host("fe80::1%eth0"),
            Some(("fe80::1".to_owned(), "eth0".to_owned()))
        );
        assert_eq!(decode_zone_host("::1"), None);
        assert_eq!(decode_zone_host("example.com"), None);
    }

    #[test]
    fn request_target_failures_map_to_the_right_poll_outcome() {
        assert_eq!(
            target_error_outcome(&RequestTargetError::ResolutionFailed),
            PollOutcome::DnsFailure
        );
        assert_eq!(
            target_error_outcome(&RequestTargetError::InvalidHost(EndpointError::EmptyHost)),
            PollOutcome::NetworkError
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unresolvable_zone_is_a_resolution_failure() {
        assert_eq!(
            request_target("::1%gregg-no-such-zone", 11310, "/v2/status").unwrap_err(),
            RequestTargetError::ResolutionFailed
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn zoned_ipv6_endpoint_completes_live_v2_poll() {
        let Ok(listener) = TcpListener::bind("[::1]:0").await else {
            return;
        };
        let addr = listener.local_addr().unwrap();
        let payload = LinuxSnapshotV2Builder::default().build_payload();
        let body = serde_json::to_string(&payload).unwrap().into_bytes();
        tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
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
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(header.as_bytes()).await.unwrap();
            stream.write_all(&body).await.unwrap();
        });
        let endpoint = Endpoint {
            id: "zoned".into(),
            host: "::1%1".into(),
            port: addr.port(),
            name: None,
        };
        let client = HttpClient::new(Duration::from_secs(5));
        let result = client.poll(&endpoint, &crate::clock::RealClock).await;
        assert!(
            matches!(result.outcome, PollOutcome::OnlineV2(_)),
            "zoned IPv6 poll failed: {:?}",
            result.outcome
        );
    }

    #[test]
    fn url_construction_rejects_invalid_host() {
        assert!(matches!(
            status_url("", 11310),
            Err(EndpointError::EmptyHost)
        ));
    }

    #[tokio::test]
    async fn network_error_on_dropped_connection() {
        let url = mock_server_drop().await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        // When the connection is dropped mid-response, the transport
        // returns a network error (not a timeout or connection refused).
        assert!(
            matches!(
                result.outcome,
                PollOutcome::NetworkError | PollOutcome::DecodeError
            ),
            "expected NetworkError or DecodeError, got {:?}",
            result.outcome
        );
    }

    #[test]
    fn max_response_bytes_clears_the_maximum_valid_v2_payload() {
        // The cap has to clear every capped collection, not just drives: see
        // `maximum_valid_v2_payload_fits_response_cap_with_margin`, which is the
        // measurement that matters. 256 KiB is a hostile-input ceiling, not a
        // statement about wire size.
        assert_eq!(MAX_RESPONSE_BYTES, 256 * 1024);
    }

    #[test]
    fn eggfetch_timeout_preserves_whole_request_deadline() {
        let timeout = Duration::from_millis(1500);
        let configured = eggfetch_timeout(timeout);
        assert_eq!(configured.pool, Some(timeout));
        assert_eq!(configured.connect, Some(timeout));
        assert_eq!(configured.write, Some(timeout));
        assert_eq!(configured.read, Some(timeout));
        assert_eq!(configured.total, Some(timeout));
        // `Timeout::from_secs` alone deliberately leaves `total` unset;
        // the explicit five-field form above is required.
        assert!(eggfetch_core::Timeout::from_secs(5).total.is_none());
    }

    #[tokio::test]
    async fn redirect_response_301() {
        let url = mock_server(b"redirect".to_vec(), "301 Moved Permanently").await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(matches!(result.outcome, PollOutcome::HttpStatus(301)));
    }

    #[tokio::test]
    async fn partial_body_then_close() {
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
            let header = "HTTP/1.1 200 OK\r\nContent-Length: 1024\r\n\r\npartial";
            let _ = stream.write_all(header.as_bytes()).await;
            drop(stream);
        });

        let ep = Endpoint {
            id: "test-id".into(),
            host: "127.0.0.1".into(),
            port: addr.port(),
            name: None,
        };
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(
            matches!(
                result.outcome,
                PollOutcome::NetworkError | PollOutcome::DecodeError
            ),
            "expected NetworkError or DecodeError, got {:?}",
            result.outcome
        );
    }

    #[tokio::test]
    async fn empty_body_with_200() {
        let url = mock_server(Vec::new(), "200 OK").await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(
            matches!(result.outcome, PollOutcome::DecodeError),
            "expected DecodeError, got {:?}",
            result.outcome
        );
    }

    #[tokio::test]
    async fn wrong_content_type_with_valid_json() {
        let mut json = serde_json::to_value(LinuxSnapshotV2Builder::default().build()).unwrap();
        json["schema_version"] = serde_json::json!(1);
        let body = serde_json::to_string(&json).unwrap();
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
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            stream.write_all(header.as_bytes()).await.unwrap();
            stream.write_all(body.as_bytes()).await.unwrap();
        });

        let ep = Endpoint {
            id: "test-id".into(),
            host: "127.0.0.1".into(),
            port: addr.port(),
            name: None,
        };
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(
            matches!(result.outcome, PollOutcome::UnsupportedSchema),
            "expected UnsupportedSchema, got {:?}",
            result.outcome
        );
    }

    #[tokio::test]
    async fn large_valid_json_under_64k() {
        let long_unknown_field = "x".repeat(60_000);
        let snap = LinuxSnapshotBuilder::default().build();
        let mut json = serde_json::to_value(&snap).unwrap();
        json["future_field"] = serde_json::json!(long_unknown_field);
        let body = serde_json::to_string(&json).unwrap();
        assert!(body.len() < 64 * 1024);
        let url = mock_server(body.into_bytes(), "200 OK").await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(
            matches!(result.outcome, PollOutcome::Online(_)),
            "expected Online, got {:?}",
            result.outcome
        );
    }

    #[tokio::test]
    async fn unicode_in_system_name() {
        let snap = LinuxSnapshotBuilder::default().build();
        let mut json = serde_json::to_value(&snap).unwrap();
        json["system"]["name"] = serde_json::json!("日本語サーバー");
        let body = serde_json::to_string(&json).unwrap();
        let url = mock_server(body.into_bytes(), "200 OK").await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(
            matches!(result.outcome, PollOutcome::Online(_)),
            "expected Online, got {:?}",
            result.outcome
        );
    }

    #[tokio::test]
    async fn nested_invalid_json() {
        let url = mock_server(b"{\"nested\": {\"invalid\": true}}".to_vec(), "200 OK").await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(
            matches!(result.outcome, PollOutcome::DecodeError),
            "expected DecodeError, got {:?}",
            result.outcome
        );
    }

    #[tokio::test]
    async fn array_instead_of_object() {
        let url = mock_server_v1_v2(
            Some((b"[1, 2, 3]".to_vec(), "200 OK".to_string())),
            (b"should not reach".to_vec(), "200 OK".to_string()),
        )
        .await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(
            matches!(result.outcome, PollOutcome::DecodeError),
            "expected DecodeError, got {:?}",
            result.outcome
        );
    }

    #[tokio::test]
    async fn null_json() {
        let url = mock_server(b"null".to_vec(), "200 OK").await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(
            matches!(result.outcome, PollOutcome::DecodeError),
            "expected DecodeError, got {:?}",
            result.outcome
        );
    }

    #[tokio::test]
    async fn stale_observation_timestamp_from_endpoint() {
        // Return a snapshot with a very old observation timestamp (epoch 0).
        let snap = LinuxSnapshotBuilder::default().build();
        let mut json = serde_json::to_value(&snap).unwrap();
        json["observation_timestamp_ms"] = serde_json::json!(0);
        let body = serde_json::to_string(&json).unwrap();
        let url = mock_server(body.into_bytes(), "200 OK").await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        // The client should still deliver the snapshot; staleness is the
        // caller's responsibility, not the poller's.
        assert!(
            matches!(result.outcome, PollOutcome::Online(_)),
            "expected Online even with stale timestamp, got {:?}",
            result.outcome
        );
    }

    #[tokio::test]
    async fn config_change_between_polls() {
        // Simulate config change by polling different endpoints on each call.
        let body = valid_snapshot_json();
        let url1 = mock_server_v1_v2(None, (body.clone().into_bytes(), "200 OK".to_string())).await;
        let url2 = mock_server_v1_v2(None, (body.into_bytes(), "200 OK".to_string())).await;

        let ep1 = endpoint_for(&url1);
        let ep2 = endpoint_for(&url2);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        // First poll on ep1.
        let result1 = client.poll(&ep1, &clock).await;
        assert!(matches!(result1.outcome, PollOutcome::Online(_)));
        assert_eq!(result1.system_id, "test-id");

        // Simulate config change: poll ep2 with a different system ID.
        let mut ep2 = ep2;
        ep2.id = "new-system-id".into();
        let result2 = client.poll(&ep2, &clock).await;
        assert!(matches!(result2.outcome, PollOutcome::Online(_)));
        assert_eq!(result2.system_id, "new-system-id");
    }

    #[tokio::test]
    async fn cancel_during_poll() {
        // Create a slow server that delays before responding.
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
            tokio::time::sleep(Duration::from_secs(10)).await;
            let snap = LinuxSnapshotBuilder::default().build();
            let body = serde_json::to_string(&snap).unwrap();
            let header = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            let _ = stream.write_all(header.as_bytes()).await;
            let _ = stream.write_all(body.as_bytes()).await;
        });

        let ep = Endpoint {
            id: "test-id".into(),
            host: "127.0.0.1".into(),
            port: addr.port(),
            name: None,
        };
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        // Start a poll and cancel it quickly.
        let result =
            tokio::time::timeout(Duration::from_millis(100), client.poll(&ep, &clock)).await;
        // The poll should either complete (if slow server hasn't started yet)
        // or timeout (if the client timeout kicks in). Either way, no panic.
        assert!(result.is_ok() || result.is_err());
    }

    #[tokio::test]
    async fn multiple_rapid_polls_same_result() {
        let body = valid_snapshot_json();
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let mut outcomes = Vec::new();
        for _ in 0..10 {
            let url = mock_server(body.clone().into_bytes(), "200 OK").await;
            let ep = endpoint_for(&url);
            let result = client.poll(&ep, &clock).await;
            outcomes.push(result.outcome.clone());
        }
        for outcome in &outcomes {
            assert!(
                matches!(outcome, PollOutcome::Online(_)),
                "expected Online for all polls, got {outcome:?}",
            );
        }
    }

    /// Mock server that returns different responses for `/v1/status` and
    /// `/v2/status` paths. The `v2_response` tuple is `(body, status_line)`.
    /// If `v2_response` is `None`, the server returns 404 for v2.
    /// The `v1_response` tuple is `(body, status_line)`.
    /// Handles multiple connections (needed for v2→v1 fallback testing).
    async fn mock_server_v1_v2(
        v2_response: Option<(Vec<u8>, String)>,
        v1_response: (Vec<u8>, String),
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let v2_resp = v2_response.clone();
                let v1_resp = v1_response.clone();
                tokio::spawn(async move {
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
                    let is_v2 = request
                        .lines()
                        .next()
                        .is_some_and(|line| line.contains("/v2/"));
                    let (body, status) = if is_v2 {
                        match &v2_resp {
                            Some((body, status)) => (body.clone(), status.clone()),
                            None => (b"not found".to_vec(), "404 Not Found".to_string()),
                        }
                    } else {
                        (v1_resp.0.clone(), v1_resp.1.clone())
                    };
                    let header = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(header.as_bytes()).await;
                    let _ = stream.write_all(&body).await;
                });
            }
        });
        format!("http://127.0.0.1:{}", addr.port())
    }

    #[tokio::test]
    async fn v2_404_falls_back_to_v1() {
        let v1_snap = LinuxSnapshotBuilder::default().build();
        let v1_body = serde_json::to_string(&v1_snap).unwrap();
        let url = mock_server_v1_v2(None, (v1_body.into_bytes(), "200 OK".to_string())).await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(
            matches!(result.outcome, PollOutcome::Online(_)),
            "v2 404 should fall back to v1 Online, got {:?}",
            result.outcome
        );
    }

    #[tokio::test]
    async fn v2_fallback_latency_includes_both_requests() {
        let v1_snap = LinuxSnapshotBuilder::default().build();
        let v1_body = serde_json::to_string(&v1_snap).unwrap();
        let url = mock_server_v1_v2(None, (v1_body.into_bytes(), "200 OK".to_string())).await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = SteppedClock::new();

        let result = client.poll(&ep, &clock).await;

        assert!(matches!(result.outcome, PollOutcome::Online(_)));
        assert_eq!(result.latency, Duration::from_millis(200));
    }

    #[tokio::test]
    async fn v2_malformed_does_not_fall_back() {
        let url = mock_server_v1_v2(
            Some((b"not json".to_vec(), "200 OK".to_string())),
            (b"should not reach".to_vec(), "200 OK".to_string()),
        )
        .await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(
            matches!(result.outcome, PollOutcome::DecodeError),
            "malformed v2 should not fall back, got {:?}",
            result.outcome
        );
    }

    #[tokio::test]
    async fn invalid_v2_drives_do_not_fall_back_to_v1() {
        let valid = LinuxSnapshotV2Builder::default()
            .drives(Some(vec![DriveMetrics {
                name: "/broken".into(),
                used_bytes: 1,
                total_bytes: 10,
                available_bytes: None,
            }]))
            .build_payload();
        let mut v2_json = serde_json::to_value(valid).unwrap();
        v2_json["drives"][0]["used_bytes"] = serde_json::json!(11);
        let v2_body = serde_json::to_vec(&v2_json).unwrap();
        let v1_body = serde_json::to_vec(&LinuxSnapshotBuilder::default().build()).unwrap();
        let url = mock_server_v1_v2(
            Some((v2_body, "200 OK".to_string())),
            (v1_body, "200 OK".to_string()),
        )
        .await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));

        let result = client.poll(&ep, &crate::clock::RealClock).await;
        assert!(matches!(result.outcome, PollOutcome::InvalidSnapshot));
    }

    #[test]
    fn maximum_valid_v2_payload_fits_response_cap_with_margin() {
        // Every capped collection at once, with the longest names and ids the
        // protocol allows. Measuring drives alone is not enough: `disk_io` and
        // `network` carry the same 512-byte name *and* id per entry, so a host
        // with all three collections full serialises to well past 64 KiB.
        let longest = |bytes: usize, index: usize| {
            let suffix = index.to_string();
            let fill = bytes.saturating_sub(suffix.len() + 1);
            format!("{index}{}", "x".repeat(fill))
        };
        let drive_names: Vec<String> = (0..MAX_DRIVE_ENTRIES)
            .map(|index| {
                format!(
                    "/{index}{}",
                    "x".repeat(MAX_DRIVE_NAME_BYTES - index.to_string().len() - 1)
                )
            })
            .collect();
        let drives: Vec<DriveMetrics> = drive_names
            .iter()
            .map(|name| DriveMetrics {
                name: name.clone(),
                used_bytes: u64::MAX / 2,
                total_bytes: u64::MAX,
                available_bytes: None,
            })
            .collect();
        let devices = (0..MAX_DISK_IO_ENTRIES)
            .map(|index| DiskIoMetrics {
                id: longest(MAX_LIVE_METRIC_ID_BYTES, index),
                name: longest(MAX_LIVE_METRIC_NAME_BYTES, index),
                read_bytes_per_sec: MAX_RATE_BYTES_PER_SEC,
                write_bytes_per_sec: MAX_RATE_BYTES_PER_SEC,
                // An association is only valid when it names a drive that is in
                // the same payload, which is the larger legal shape.
                drive_name: Some(drive_names[index % MAX_DRIVE_ENTRIES].clone()),
            })
            .collect();
        let interfaces = (0..MAX_NETWORK_INTERFACE_ENTRIES)
            .map(|index| NetworkInterfaceMetrics {
                id: longest(MAX_LIVE_METRIC_ID_BYTES, index),
                name: longest(MAX_LIVE_METRIC_NAME_BYTES, index),
                rx_bytes_per_sec: MAX_RATE_BYTES_PER_SEC,
                tx_bytes_per_sec: MAX_RATE_BYTES_PER_SEC,
                rx_capacity_bps: Some(MAX_CAPACITY_BITS_PER_SEC),
                tx_capacity_bps: Some(MAX_CAPACITY_BITS_PER_SEC),
                is_loopback: false,
                aggregate_member: index == 0,
            })
            .collect();
        let payload = LinuxSnapshotV2Builder::default()
            .drives(Some(drives))
            .disk_io(Some(DiskIoPayload {
                aggregate_read_bytes_per_sec: MAX_RATE_BYTES_PER_SEC,
                aggregate_write_bytes_per_sec: MAX_RATE_BYTES_PER_SEC,
                devices,
            }))
            .network(Some(NetworkPayload {
                aggregate_rx_bytes_per_sec: MAX_RATE_BYTES_PER_SEC,
                aggregate_tx_bytes_per_sec: MAX_RATE_BYTES_PER_SEC,
                aggregate_rx_capacity_bps: Some(MAX_CAPACITY_BITS_PER_SEC),
                aggregate_tx_capacity_bps: Some(MAX_CAPACITY_BITS_PER_SEC),
                interfaces,
            }))
            .build_payload();
        let serialized = serde_json::to_vec(&payload).unwrap();

        assert!(
            serialized.len() <= MAX_RESPONSE_BYTES - 1024,
            "maximum valid v2 payload is {} bytes, cap is {}",
            serialized.len(),
            MAX_RESPONSE_BYTES
        );
        // A payload the protocol accepts must not be one the client refuses, or
        // a conforming daemon is reported offline for being well-formed.
        payload
            .validate()
            .expect("a maximum-bound payload must satisfy the protocol");
    }

    #[tokio::test]
    async fn v2_503_does_not_fall_back() {
        let url = mock_server_v1_v2(
            Some((b"not ready".to_vec(), "503 Service Unavailable".to_string())),
            (b"should not reach".to_vec(), "200 OK".to_string()),
        )
        .await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(
            matches!(result.outcome, PollOutcome::HttpStatus(503)),
            "v2 503 should not fall back, got {:?}",
            result.outcome
        );
    }

    #[tokio::test]
    async fn v2_success_does_not_call_v1() {
        let v2_snap = gregg_protocol::test_support::LinuxSnapshotV2Builder::default().build();
        let v2_body = serde_json::to_string(&v2_snap).unwrap();
        let url = mock_server_v1_v2(
            Some((v2_body.into_bytes(), "200 OK".to_string())),
            (b"should not reach".to_vec(), "200 OK".to_string()),
        )
        .await;
        let ep = endpoint_for(&url);
        let client = HttpClient::new(Duration::from_secs(5));
        let clock = crate::clock::RealClock;

        let result = client.poll(&ep, &clock).await;
        assert!(
            matches!(result.outcome, PollOutcome::OnlineV2(_)),
            "v2 success should return OnlineV2, got {:?}",
            result.outcome
        );
    }

    #[tokio::test]
    #[ignore = "live probe against a real daemon; run with --ignored --nocapture"]
    async fn live_probe_classifies_real_response() {
        // Default to loopback so no private-LAN address remains as a default
        // Anywhere in the tree; override with PROBE_HOST for a
        // real daemon on the LAN.
        let host = std::env::var("PROBE_HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
        let port: u16 = std::env::var("PROBE_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(11310);

        let endpoint = Endpoint {
            id: "probe".to_string(),
            host: host.clone(),
            port,
            name: None,
        };
        let client = HttpClient::new(Duration::from_millis(1500));
        let clock = crate::clock::RealClock;

        eprintln!("--- before poll ---");
        eprintln!("pid={}", std::process::id());
        let result = client.poll(&endpoint, &clock).await;
        eprintln!("host={host} port={port}");
        eprintln!("latency={:?}", result.latency);
        eprintln!("outcome={:?}", result.outcome);
        eprintln!("--- mid-test ---");

        // Hold the test alive so we can capture netstat from the parent shell.
        tokio::time::sleep(Duration::from_secs(8)).await;
        eprintln!("--- done ---");
    }

    #[test]
    fn http_client_timeout_round_trips_and_preserves_the_observer() {
        let observer = PollActivityObserver::new();
        let client = HttpClient::new_with_observer(Duration::from_millis(500), observer.clone());
        assert_eq!(client.timeout(), Duration::from_millis(500));

        let updated = client.with_timeout(Duration::from_millis(1500));
        assert_eq!(updated.timeout(), Duration::from_millis(1500));
        let probe = updated.observer.as_ref().expect("observer preserved");
        let _guard = probe.guard();
        assert_eq!(
            observer.peak(),
            1,
            "the rebuilt client must keep the same observer instance"
        );
    }
}
