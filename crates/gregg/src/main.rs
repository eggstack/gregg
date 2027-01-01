use std::time::Duration;

use gregg::action;
use gregg::cli;
use gregg::clientd::frontend::FrameStream;
use gregg::clientd::protocol::FrontendFrame;
use gregg::clientd::snapshot::FrontendSnapshot;
use gregg::clientd::{ControlSink, EggpoolIntentRequest};
use gregg::event;
use gregg::input;
use gregg::state;
use gregg::terminal;
use gregg::ui;

/// How long the visual selection highlight remains active
/// after the most recent selection-changing Systems action.
pub(crate) const SELECTION_HIGHLIGHT_DURATION: Duration = Duration::from_secs(10);

/// A far-future sleep deadline used to keep the highlight
/// timer dormant when no selection highlight is active. The value is
/// chosen to be large enough that no realistic test or operator
/// session ever crosses it.
const HIGHLIGHT_DORMANT_DEADLINE: Duration = Duration::from_secs(60 * 60 * 24 * 365);

/// Does this action activate or reset the Systems selection
/// highlight when the operator is currently on the Systems pane? Used
/// by the event loop to decide when to reset the highlight deadline.
fn selection_changing_systems_action(action: action::Action, pane: state::Pane) -> bool {
    if pane != state::Pane::Systems {
        return false;
    }
    matches!(
        action,
        action::Action::MoveDown
            | action::Action::MoveUp
            | action::Action::PageDown
            | action::Action::PageUp
            | action::Action::SelectFirst
            | action::Action::SelectLast
    )
}

use clap::Parser;

fn main() {
    let cli = cli::Cli::parse();

    let config_path = cli::resolve_config_path(cli.config.as_ref());
    let store = gregg::config::ConfigStore::new(config_path);

    match &cli.command {
        None => {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(e) => {
                    eprintln!("error: failed to start runtime: {e}");
                    std::process::exit(3);
                }
            };
            if let Err(e) = runtime.block_on(run_tui(&store)) {
                eprintln!("error: {e}");
                std::process::exit(3);
            }
        }
        Some(command) => {
            if let Err(e) = cli::dispatch(command, &store) {
                eprintln!("error: {e}");
                let code = cli::exit_code_for_error(e.as_ref());
                std::process::exit(code as i32);
            }
        }
    }
}

/// Attach to the client daemon and run the TUI against it.
///
/// The TUI reads no configuration file and opens no network
/// connection. Everything it renders arrives as a complete document from the
/// per-config client daemon, and everything it controls — the reload boundary
/// and the `EggPool` pane's activation and window — is a request across the
/// same local channel. If the daemon cannot be reached, this fails with the
/// reason. It never resumes direct polling, because that would recreate the
/// duplicate ownership this architecture exists to remove and would hide the
/// daemon's failure from the operator.
async fn run_tui(store: &gregg::config::ConfigStore) -> Result<(), Box<dyn std::error::Error>> {
    use tokio_util::sync::CancellationToken;

    // Bare `gregg` ensures the daemon exists. The handshake is the
    // identity check, and a launch only happens when the endpoint is genuinely
    // absent, so this can never overwrite a peer it does not own or start a
    // second daemon for the same config.
    let attachment = gregg::clientd::ensure_running(store).await?;

    let cancel = CancellationToken::new();
    let signal_cancel = cancel.clone();
    tokio::spawn(async move {
        shutdown_signal().await;
        signal_cancel.cancel();
    });

    let mut app_state = state::AppState::blank();
    // Start the input stream before taking the terminal so an input-init
    // failure cannot leave the terminal in raw mode without restore().
    let (event_stream, mut event_rx) = input::EventStream::new()?;
    let mut terminal = terminal::Terminal::init()?;

    if let Ok((w, h)) = terminal::Terminal::size() {
        app_state.apply_action(action::Action::Resize {
            width: w,
            height: h,
        });
    }

    let result = run_event_loop(
        &mut terminal,
        &mut app_state,
        attachment.frames,
        &mut event_rx,
        &cancel,
        &attachment.frontend,
    )
    .await;

    event_stream.shutdown();
    terminal.restore();
    cancel.cancel();
    result
}

/// Wait for the signals that mean "stop cleanly" in the TUI.
///
/// `Ctrl-C` and, on Unix, `SIGTERM` both take the same shutdown path so the
/// event loop can reach `terminal.restore()` instead of leaving the terminal
/// in raw mode when a supervisor ends the process. Windows keeps `Ctrl-C`
/// only.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let Ok(mut term) = signal(SignalKind::terminate()) else {
            let _ = tokio::signal::ctrl_c().await;
            return;
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Frontend-local reason to leave the TUI, so a daemon-side problem is
/// reported as itself rather than as a generic transport error.
#[derive(Debug, thiserror::Error)]
enum FrontendExit {
    #[error("{0}")]
    Daemon(String),
    #[error("the client daemon connection failed: {0}")]
    Transport(String),
    #[error("the client daemon sent an invalid frame: {0}")]
    Protocol(String),
}

#[allow(clippy::too_many_arguments)]
// One branch per source of work; each is short, and splitting them across
// helpers would only move the same dispatch somewhere less readable.
#[allow(clippy::too_many_lines)]
async fn run_event_loop(
    terminal: &mut terminal::Terminal,
    app_state: &mut state::AppState,
    mut frames: FrameStream,
    event_rx: &mut tokio::sync::mpsc::Receiver<event::Event>,
    cancel: &tokio_util::sync::CancellationToken,
    sink: &dyn ControlSink,
) -> Result<(), Box<dyn std::error::Error>> {
    // Highlight deadline bookkeeping. The dormant sleep
    // sits far in the future so the highlight arm never fires while
    // no selection highlight is active.
    let mut highlight_deadline: Option<tokio::time::Instant> = None;
    let mut highlight_sleep: std::pin::Pin<Box<tokio::time::Sleep>> =
        Box::pin(tokio::time::sleep(HIGHLIGHT_DORMANT_DEADLINE));
    let mut request_generation = 0_u64;
    let mut last_intent: Option<EggpoolIntentRequest> = None;
    // The daemon initializes every subscriber with the closed cron intent on
    // handshake, so the frontend starts in agreement and sends nothing until
    // the pane opens or changes.
    let mut last_cron_intent: Option<CronIntentRequest> = Some(CronIntentRequest::closed());

    // Initial render.
    terminal.draw(|f| ui::render(f, app_state))?;

    loop {
        let mut dirty = false;
        tokio::select! {
            biased;

            () = cancel.cancelled() => {
                break;
            }

            // Input before daemon frames: a flood of state documents must not
            // starve `Quit` or other key handling.
            maybe_event = event_rx.recv() => {
                match maybe_event {
                    Some(evt) => {
                        if let Some(action) = event::translate_event(&evt) {
                            if matches!(action, action::Action::Quit) {
                                app_state.apply_action(action);
                                break;
                            }
                            let before_pane = app_state.active_pane;
                            let before_highlight = app_state.selection_highlight_active;
                            let resets_highlight =
                                selection_changing_systems_action(action, before_pane);
                            request_generation = request_generation.saturating_add(1);
                            dirty = dispatch_action(
                                app_state,
                                action,
                                sink,
                                &mut request_generation,
                                &mut last_intent,
                                &mut last_cron_intent,
                            );
                            // A successful Systems selection-
                            // changing action always arms/reset the
                            // highlight timer; leaving Systems or
                            // clearing the highlight explicitly disarms
                            // it so a stale reversed row cannot
                            // reappear later.
                            if resets_highlight {
                                let new_deadline = tokio::time::Instant::now()
                                    + SELECTION_HIGHLIGHT_DURATION;
                                highlight_sleep.as_mut().reset(new_deadline);
                                highlight_deadline = Some(new_deadline);
                            } else if !app_state.selection_highlight_active
                                && before_highlight
                            {
                                highlight_sleep
                                    .as_mut()
                                    .reset(tokio::time::Instant::now() + HIGHLIGHT_DORMANT_DEADLINE);
                                highlight_deadline = None;
                            }
                        }
                    }
                    None => break,
                }
            }

            next = frames.next() => {
                match next {
                    Ok(FrontendFrame::Snapshot(document)) => {
                        // A document that is not newer than the last applied
                        // one is skipped, not rendered: that is the whole point
                        // of a latest-state channel.
                        dirty |= apply_document(
                            app_state,
                            &document,
                            sink,
                            &mut request_generation,
                            &mut last_intent,
                            &mut last_cron_intent,
                        );
                    }
                    // The daemon's introduction carries no renderable state —
                    // the complete document that follows carries everything —
                    // and a control acknowledgement's outcome is visible only
                    // in the next document. Neither is a reason to draw.
                    Ok(FrontendFrame::Hello(_) | FrontendFrame::ControlAck { .. }) => {}
                    Ok(FrontendFrame::ShuttingDown) => {
                        return Err(Box::new(FrontendExit::Daemon(
                            "the client daemon stopped; run `gregg daemon run` to start it again"
                                .to_owned(),
                        )));
                    }
                    Ok(FrontendFrame::VersionMismatch(payload)) => {
                        return Err(Box::new(FrontendExit::Daemon(format!(
                            "the client daemon for this config speaks local protocol {}, but this gregg speaks {}; stop it with `gregg daemon stop` and start it again with the current binary",
                            payload.daemon, payload.frontend
                        ))));
                    }
                    Ok(FrontendFrame::ProtocolError { message }) => {
                        return Err(Box::new(FrontendExit::Protocol(message)));
                    }
                    Err(error) => {
                        return Err(Box::new(FrontendExit::Transport(error.to_string())));
                    }
                }
            }

            () = highlight_sleep.as_mut(), if highlight_deadline.is_some() => {
                highlight_deadline = None;
                highlight_sleep
                    .as_mut()
                    .reset(tokio::time::Instant::now() + HIGHLIGHT_DORMANT_DEADLINE);
                // Clearing an already-clear highlight is a no-op.
                dirty = app_state
                    .apply_action_changed(action::Action::ClearSelectionHighlight);
            }
        }

        if dirty {
            terminal.draw(|f| ui::render(f, app_state))?;
        }
    }

    Ok(())
}

/// Apply one presentation action and forward whatever it implies to the daemon.
///
/// The return value is the render-visible change the reducer reported. A
/// request that was sent but has not been answered yet changes nothing on
/// screen, so a key press that only crosses the process boundary does not
/// force a frame.
fn dispatch_action(
    app_state: &mut state::AppState,
    action: action::Action,
    sink: &dyn ControlSink,
    request_generation: &mut u64,
    last_intent: &mut Option<EggpoolIntentRequest>,
    last_cron_intent: &mut Option<CronIntentRequest>,
) -> bool {
    let is_refresh = matches!(action, action::Action::RefreshNow);
    let changed = app_state.apply_action_changed(action);

    // `Ctrl-R` is the config-reload boundary and is handled *before* any
    // pane-specific work. It used to sit behind an `EggPool`-configured check,
    // which meant `Ctrl-R` silently did nothing for every config without an
    // `EggPool` entry — the one boundary the whole architecture is built on.
    if is_refresh && app_state.active_pane != state::Pane::Eggpool {
        // The daemon re-reads, reconciles, and republishes; there is no watcher
        // and no local fallback, so an invalid file surfaces as the diagnostic
        // the daemon publishes rather than as a local guess.
        *request_generation = request_generation.saturating_add(1);
        let _ = sink.request_reload(*request_generation);
        return changed
            | forward_cron_intent(app_state, sink, request_generation, last_cron_intent);
    }

    // The cron intent is forwarded whatever the active pane is, because a cron
    // detail block lives inside a *system card* on the Systems pane.
    let changed =
        changed | forward_cron_intent(app_state, sink, request_generation, last_cron_intent);
    forward_eggpool_intent(app_state, sink, request_generation, last_intent, is_refresh);
    changed
}

/// Adopt one daemon document and settle everything it implies.
///
/// An arriving document is also the drain the intent path needs: a period
/// request the daemon refused earlier is re-offered here rather than waiting
/// for another key press. That changes nothing on screen, so it is not
/// returned as a redraw reason.
fn apply_document(
    app_state: &mut state::AppState,
    document: &FrontendSnapshot,
    sink: &dyn ControlSink,
    request_generation: &mut u64,
    last_intent: &mut Option<EggpoolIntentRequest>,
    last_cron_intent: &mut Option<CronIntentRequest>,
) -> bool {
    let dirty = app_state.adopt_snapshot(document);
    // A document can change the pane on its own — an EggPool-only config opens
    // the pane on the first document and a reload can switch into or out of
    // it — so the intent is derived from the adopted state on every document,
    // not only retried when a key press left a period request behind.
    forward_eggpool_intent(app_state, sink, request_generation, last_intent, false);
    let _ = forward_cron_intent(app_state, sink, request_generation, last_cron_intent);
    dirty
}

/// The `EggPool` intent the current state implies for this frontend.
///
/// With an `EggPool` entry this is the pane activation plus the requested or
/// displayed window. Once a reload removes the entry the frontend renders no
/// pane, but a previously active intent still has to be cleared or the daemon
/// keeps this subscriber marked active.
fn current_eggpool_intent(
    app_state: &state::AppState,
    last_intent: Option<EggpoolIntentRequest>,
) -> Option<EggpoolIntentRequest> {
    match app_state.eggpool.as_ref() {
        Some(eggpool) => Some(EggpoolIntentRequest {
            active: app_state.active_pane == state::Pane::Eggpool,
            period: app_state.eggpool_period_request.unwrap_or(eggpool.period),
            refresh: false,
        }),
        None => last_intent
            .filter(|intent| intent.active)
            .map(|intent| EggpoolIntentRequest {
                active: false,
                period: intent.period,
                refresh: false,
            }),
    }
}

/// Publish this frontend's `EggPool` `(active, period)` intent when it changed.
///
/// The daemon seeds every subscriber with `(inactive, Hour)` on handshake, so
/// a first document whose pane is closed already agrees and must not mint a
/// needless worker generation. A refused `try_send` is not remembered, so the
/// next action or arriving document re-offers the dropped intent.
fn forward_eggpool_intent(
    app_state: &state::AppState,
    sink: &dyn ControlSink,
    request_generation: &mut u64,
    last_intent: &mut Option<EggpoolIntentRequest>,
    refresh: bool,
) {
    let Some(mut intent) = current_eggpool_intent(app_state, *last_intent) else {
        return;
    };
    intent.refresh = refresh;
    let handshake_baseline = (*last_intent).is_none()
        && !intent.active
        && app_state.eggpool_period_request.is_none()
        && !refresh;
    // Re-sending an identical intent would mint no new worker generation, so
    // it is skipped rather than queued. The manual refresh is the one case
    // where an unchanged intent is still worth sending.
    if handshake_baseline || (!refresh && *last_intent == Some(intent)) {
        return;
    }
    *request_generation = request_generation.saturating_add(1);
    if sink
        .request_eggpool_intent(&intent, *request_generation)
        .is_ok()
    {
        *last_intent = Some(intent);
    }
}

/// What this frontend currently has open in a cron detail block.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CronIntentRequest {
    system_id: Option<String>,
    job: Option<String>,
    display_history: usize,
}

impl CronIntentRequest {
    /// The closed-pane intent the daemon already initializes on handshake.
    fn closed() -> Self {
        Self {
            system_id: None,
            job: None,
            display_history: 0,
        }
    }
}

/// Forward the current cron-detail intent when it has changed.
///
/// Only a *change* is sent. An identical re-send would be indistinguishable
/// from a duplicate, and the daemon replaces intents wholesale, so the operator
/// pressing a key that changes nothing would churn the published document for
/// no reason.
fn forward_cron_intent(
    app_state: &state::AppState,
    sink: &dyn ControlSink,
    request_generation: &mut u64,
    last_sent: &mut Option<CronIntentRequest>,
) -> bool {
    // A closed pane, or a system with no scheduler to show, asks for nothing.
    // The daemon initializes a closed intent on handshake, so a frontend that
    // never opens the pane never sends anything at all.
    let intent = if app_state.cron_expanded {
        match (app_state.selected_id.clone(), app_state.selected_cron_job()) {
            (Some(system_id), Some(job)) => CronIntentRequest {
                system_id: Some(system_id),
                job: Some(job.to_owned()),
                display_history: app_state.cron_display_history,
            },
            // Expanded but nothing to show yet: the summary has not arrived, or
            // the daemon does not serve the scheduler routes. Asking for a job
            // that does not exist would be a request the daemon cannot answer.
            _ => CronIntentRequest::closed(),
        }
    } else {
        CronIntentRequest::closed()
    };

    if *last_sent == Some(intent.clone()) {
        return false;
    }
    *request_generation = request_generation.saturating_add(1);
    if sink
        .request_cron_intent(
            intent.system_id.as_deref(),
            intent.job.as_deref(),
            intent.display_history,
            *request_generation,
        )
        .is_ok()
    {
        *last_sent = Some(intent);
    }
    // A dropped intent must not be remembered as sent: the daemon never heard
    // it, so remembering it would suppress the retry that would otherwise
    // happen on the next drain.
    // A request that has been sent but not answered changes nothing on screen.
    false
}

/// The event loop's forwarding of pane intent to the daemon.
///
/// The `last_*_intent` memories exist so an unchanged intent is not re-sent on
/// every key press. They are only correct if they record what the daemon
/// actually *heard*, so a refused send must not be recorded: otherwise the
/// pane's window is never re-offered and the daemon keeps driving the worker
/// with a window no attached frontend asked for.
#[cfg(test)]
mod tests {
    use super::{
        apply_document, dispatch_action, forward_cron_intent, forward_eggpool_intent, ControlSink,
        CronIntentRequest, EggpoolIntentRequest,
    };
    use gregg::action;
    use gregg::clientd::frontend::FrontError;
    use gregg::clientd::snapshot::{
        EggpoolSnapshotDto, FrontendSnapshot, SystemCronDto, SystemSnapshotDto,
    };
    use gregg::config::{EggpoolEntry, EggpoolScheme};
    use gregg::eggpool::EggpoolPeriod;
    use gregg::state::{AppState, EggpoolWorkerState, Reachability};
    use std::cell::RefCell;

    #[test]
    fn tui_shutdown_handles_sigterm_without_changing_terminal_init_order() {
        let source = include_str!("main.rs");
        let terminate = concat!("SignalKind::", "terminate()");
        assert!(
            source.contains(terminate),
            "Unix must register SIGTERM so the terminal is restored instead of left in raw mode"
        );
        let helper = concat!("async fn shutdown_", "signal()");
        assert!(
            source.contains(helper),
            "the TUI must wait on one shared signal helper"
        );
        let awaited = concat!("shutdown_signal(", ").await");
        assert!(
            source.contains(awaited),
            "run_tui must await the shared signal helper before cancelling"
        );
        let ctrl_c = concat!("tokio::signal::", "ctrl_c()");
        assert!(
            source.matches(ctrl_c).count() >= 2,
            "both the Unix signal select and the non-Unix fallback must handle Ctrl-C"
        );
        let new_input = source
            .find("input::EventStream::new()?")
            .expect("input stream is created");
        let init_terminal = source
            .find("terminal::Terminal::init()?")
            .expect("terminal is initialized");
        let event_loop = source.find("run_event_loop(").expect("event loop runs");
        let restore = source
            .find("terminal.restore();")
            .expect("terminal is restored on shutdown");
        assert!(
            new_input < init_terminal,
            "input init must stay before raw-mode terminal init"
        );
        assert!(
            init_terminal < event_loop && event_loop < restore,
            "restore must follow the event loop"
        );
    }

    /// A sink that records what it was asked to send, and can refuse.
    struct RefusingSink {
        accept: bool,
        eggpool_intents: RefCell<usize>,
        eggpool_requests: RefCell<Vec<EggpoolIntentRequest>>,
        cron_intents: RefCell<usize>,
    }

    impl RefusingSink {
        fn accepting() -> Self {
            Self {
                accept: true,
                eggpool_intents: RefCell::new(0),
                eggpool_requests: RefCell::new(Vec::new()),
                cron_intents: RefCell::new(0),
            }
        }

        fn refusing() -> Self {
            Self {
                accept: false,
                eggpool_intents: RefCell::new(0),
                eggpool_requests: RefCell::new(Vec::new()),
                cron_intents: RefCell::new(0),
            }
        }

        /// The newest `EggPool` intent this sink was asked to send.
        fn last_eggpool_intent(&self) -> Option<EggpoolIntentRequest> {
            self.eggpool_requests.borrow().last().copied()
        }

        fn outcome(&self) -> Result<(), FrontError> {
            if self.accept {
                Ok(())
            } else {
                Err(FrontError::ChannelFull)
            }
        }
    }

    impl ControlSink for RefusingSink {
        fn request_reload(&self, _generation: u64) -> Result<(), FrontError> {
            self.outcome()
        }

        fn request_eggpool_intent(
            &self,
            intent: &EggpoolIntentRequest,
            _generation: u64,
        ) -> Result<(), FrontError> {
            *self.eggpool_intents.borrow_mut() += 1;
            self.eggpool_requests.borrow_mut().push(*intent);
            self.outcome()
        }

        fn request_cron_intent(
            &self,
            _system_id: Option<&str>,
            _job: Option<&str>,
            _display_history: usize,
            _generation: u64,
        ) -> Result<(), FrontError> {
            *self.cron_intents.borrow_mut() += 1;
            self.outcome()
        }
    }

    fn snapshot_with_eggpool_entry(
        systems: Vec<SystemSnapshotDto>,
        period: EggpoolPeriod,
    ) -> FrontendSnapshot {
        let mut snapshot = FrontendSnapshot::empty(systems);
        snapshot.eggpool = Some(EggpoolSnapshotDto {
            endpoint: EggpoolEntry {
                id: "pool".to_owned(),
                host: "127.0.0.1".to_owned(),
                port: 1,
                scheme: EggpoolScheme::Http,
                name: None,
                api_key_env: None,
            },
            period,
            request_generation: 0,
            worker_state: EggpoolWorkerState::Idle,
            summary: None,
            last_success_at_unix_ms: None,
            last_attempt_at_unix_ms: None,
            last_error: None,
            health: None,
            last_health_success_at_unix_ms: None,
            last_health_attempt_at_unix_ms: None,
            last_health_error: None,
        });
        snapshot
    }

    fn snapshot_with_eggpool(period: EggpoolPeriod) -> FrontendSnapshot {
        snapshot_with_eggpool_entry(
            vec![SystemSnapshotDto::placeholder(0, Reachability::Pending)],
            period,
        )
    }

    fn app_with_eggpool() -> AppState {
        AppState::from_snapshot(&snapshot_with_eggpool(EggpoolPeriod::Day))
    }

    fn snapshot_with_cron_job() -> FrontendSnapshot {
        let mut snapshot = FrontendSnapshot::empty(vec![SystemSnapshotDto::placeholder(
            0,
            Reachability::Pending,
        )]);
        snapshot.cron = vec![SystemCronDto {
            system_id: "system-0".to_owned(),
            capability: gregg::cron::CronCapability::Supported,
            summary: Some(gregg_protocol::SchedulerSummaryV2 {
                schema_version: 2,
                generated_at_unix_ms: 1_700_000_000_000,
                epoch: gregg_protocol::SchedulerEpochV2 {
                    started_at_unix_ms: 1,
                    nonce: 1,
                },
                history_revision: 0,
                jobs: vec![gregg_protocol::SchedulerJobV2 {
                    name: "backup".to_owned(),
                    schedule: "0 3 * * *".to_owned(),
                    next_due_unix_ms: 0,
                    state: gregg_protocol::SchedulerJobStateV2::Idle,
                    load: None,
                    pending_since_unix_ms: None,
                    next_retry_unix_ms: None,
                    running_since_unix_ms: None,
                    last: None,
                }],
            }),
            epoch: None,
            history_revision: None,
            last_attempt_at_unix_ms: None,
            last_success_at_unix_ms: None,
            last_error: None,
            history: Vec::new(),
        }];
        snapshot
    }

    /// The daemon initializes every subscriber closed, so the first document
    /// of a closed pane must not send a redundant `SetCronIntent`.
    #[test]
    fn a_closed_cron_pane_sends_no_intent_on_the_first_document() {
        let mut app_state = app_with_eggpool();
        let sink = RefusingSink::accepting();
        let mut generation = 0_u64;
        let mut last_intent = None;
        let mut last_cron_intent = Some(CronIntentRequest::closed());

        let _ = apply_document(
            &mut app_state,
            &snapshot_with_eggpool(EggpoolPeriod::Day),
            &sink,
            &mut generation,
            &mut last_intent,
            &mut last_cron_intent,
        );

        assert_eq!(
            *sink.cron_intents.borrow(),
            0,
            "the daemon already holds the closed intent from handshake"
        );
        assert_eq!(generation, 0, "no redundant request generation is minted");
    }

    /// Opening a real cron job from the closed baseline sends exactly one
    /// intent; an unchanged second document sends nothing.
    #[test]
    fn opening_a_cron_job_sends_one_intent_from_the_closed_baseline() {
        let mut app_state = AppState::from_snapshot(&snapshot_with_cron_job());
        assert_eq!(app_state.selected_cron_job(), Some("backup"));
        assert!(!app_state.cron_expanded);
        let sink = RefusingSink::accepting();
        let mut generation = 0_u64;
        let mut last_intent = None;
        let mut last_cron_intent = Some(CronIntentRequest::closed());

        let _ = apply_document(
            &mut app_state,
            &snapshot_with_cron_job(),
            &sink,
            &mut generation,
            &mut last_intent,
            &mut last_cron_intent,
        );
        assert_eq!(*sink.cron_intents.borrow(), 0);

        app_state.cron_expanded = true;
        let _ = apply_document(
            &mut app_state,
            &snapshot_with_cron_job(),
            &sink,
            &mut generation,
            &mut last_intent,
            &mut last_cron_intent,
        );
        assert_eq!(
            *sink.cron_intents.borrow(),
            1,
            "opening the pane sends exactly one intent"
        );
        assert_eq!(
            last_cron_intent,
            Some(CronIntentRequest {
                system_id: Some("system-0".to_owned()),
                job: Some("backup".to_owned()),
                display_history: app_state.cron_display_history,
            })
        );

        let _ = apply_document(
            &mut app_state,
            &snapshot_with_cron_job(),
            &sink,
            &mut generation,
            &mut last_intent,
            &mut last_cron_intent,
        );
        assert_eq!(
            *sink.cron_intents.borrow(),
            1,
            "an unchanged open intent is not re-sent"
        );
    }

    /// The intent carries the exact remote job name, even when display has to
    /// escape it: the daemon keys retained history by the raw name.
    #[test]
    fn an_escaped_cron_job_name_is_forwarded_verbatim() {
        let raw = "back\u{202e}up";
        let mut snapshot = snapshot_with_cron_job();
        snapshot.cron[0].summary.as_mut().expect("summary").jobs[0].name = raw.to_owned();
        let mut app_state = AppState::from_snapshot(&snapshot);
        app_state.cron_expanded = true;
        assert_eq!(app_state.selected_cron_job(), Some(raw));

        let sink = RefusingSink::accepting();
        let mut generation = 0_u64;
        let mut last_cron_intent = None;
        let _ = forward_cron_intent(&app_state, &sink, &mut generation, &mut last_cron_intent);
        assert_eq!(*sink.cron_intents.borrow(), 1);
        assert_eq!(
            last_cron_intent,
            Some(CronIntentRequest {
                system_id: Some("system-0".to_owned()),
                job: Some(raw.to_owned()),
                display_history: app_state.cron_display_history,
            })
        );
    }

    /// An intent the daemon accepted is remembered, so an unchanged pane is not
    /// re-sent on every key press.
    #[test]
    fn an_accepted_intent_is_not_resent_unchanged() {
        let mut app_state = app_with_eggpool();
        let sink = RefusingSink::accepting();
        let mut generation = 0_u64;
        let mut last_intent = None;
        let mut last_cron_intent = None;

        dispatch_action(
            &mut app_state,
            action::Action::NextPane,
            &sink,
            &mut generation,
            &mut last_intent,
            &mut last_cron_intent,
        );
        assert_eq!(*sink.eggpool_intents.borrow(), 1);
        dispatch_action(
            &mut app_state,
            action::Action::ClearSelectionHighlight,
            &sink,
            &mut generation,
            &mut last_intent,
            &mut last_cron_intent,
        );
        assert_eq!(
            *sink.eggpool_intents.borrow(),
            1,
            "an unchanged intent the daemon already has must not be re-sent"
        );
    }

    /// A refused intent is not remembered, so the next drain re-offers it.
    #[test]
    fn a_refused_intent_is_remembered_as_unsent_and_retried() {
        let mut app_state = app_with_eggpool();
        let sink = RefusingSink::refusing();
        let mut generation = 0_u64;
        let mut last_intent: Option<EggpoolIntentRequest> = None;
        let mut last_cron_intent: Option<CronIntentRequest> = None;

        // Open the pane: the send is refused, as a full request channel would.
        dispatch_action(
            &mut app_state,
            action::Action::NextPane,
            &sink,
            &mut generation,
            &mut last_intent,
            &mut last_cron_intent,
        );
        assert_eq!(*sink.eggpool_intents.borrow(), 1);
        assert!(
            last_intent.is_none(),
            "a request the daemon never received must not be remembered as sent"
        );
        // Any later action re-offers it: the pane's window is otherwise never
        // told to the daemon at all. `ClearSelectionHighlight` changes nothing,
        // so the *only* reason to send again is that the first one was dropped.
        dispatch_action(
            &mut app_state,
            action::Action::ClearSelectionHighlight,
            &sink,
            &mut generation,
            &mut last_intent,
            &mut last_cron_intent,
        );
        assert_eq!(
            *sink.eggpool_intents.borrow(),
            2,
            "the dropped intent must be re-offered on the next drain"
        );
        assert!(
            last_cron_intent.is_none(),
            "a refused cron intent must not be remembered as sent either"
        );
        assert_eq!(
            *sink.cron_intents.borrow(),
            2,
            "the dropped cron intent must be re-offered on the next drain"
        );
        dispatch_action(
            &mut app_state,
            action::Action::ClearSelectionHighlight,
            &sink,
            &mut generation,
            &mut last_intent,
            &mut last_cron_intent,
        );
        assert_eq!(
            *sink.cron_intents.borrow(),
            3,
            "and again, for as long as the daemon has not taken one"
        );
    }

    /// A refused cron intent must be re-offered when a document arrives even
    /// without a key press, matching the `EggPool` retry drain.
    #[test]
    fn a_refused_cron_intent_is_re_offered_on_document_arrival() {
        let mut app_state = app_with_eggpool();
        let sink = RefusingSink::refusing();
        let mut generation = 0_u64;
        let mut last_intent: Option<EggpoolIntentRequest> = None;
        let mut last_cron_intent: Option<CronIntentRequest> = None;

        dispatch_action(
            &mut app_state,
            action::Action::ToggleCron,
            &sink,
            &mut generation,
            &mut last_intent,
            &mut last_cron_intent,
        );
        let after_key = *sink.cron_intents.borrow();
        assert!(after_key >= 1, "the key press attempted a cron intent");
        assert!(last_cron_intent.is_none(), "refused, so not remembered");

        let before = *sink.cron_intents.borrow();
        let dirty = apply_document(
            &mut app_state,
            &snapshot_with_eggpool(EggpoolPeriod::Day),
            &sink,
            &mut generation,
            &mut last_intent,
            &mut last_cron_intent,
        );
        let _ = dirty;
        assert_eq!(
            *sink.cron_intents.borrow(),
            before + 1,
            "an arriving document re-offers the refused cron intent"
        );
    }

    /// The reported defect: a `j`/`k` period request the daemon refused was
    /// erased by the next document, so nothing ever re-offered it and the pane
    /// silently kept the old window.
    #[test]
    fn a_refused_period_survives_a_document_and_is_re_offered_without_a_key_press() {
        let mut app_state = app_with_eggpool();
        let sink = RefusingSink::refusing();
        let mut generation = 0_u64;
        let mut last_intent: Option<EggpoolIntentRequest> = None;
        let mut last_cron_intent: Option<CronIntentRequest> = None;

        // Open the pane and lengthen the window; the send is refused.
        dispatch_action(
            &mut app_state,
            action::Action::NextPane,
            &sink,
            &mut generation,
            &mut last_intent,
            &mut last_cron_intent,
        );
        dispatch_action(
            &mut app_state,
            action::Action::MoveDown,
            &sink,
            &mut generation,
            &mut last_intent,
            &mut last_cron_intent,
        );
        let requested = app_state.eggpool_period_request;
        assert!(requested.is_some(), "the key press recorded a request");
        assert!(
            last_intent.is_none(),
            "the refused period must not be remembered as sent"
        );

        // An unrelated document arrives carrying the *old* converged window.
        app_state.adopt_snapshot(&snapshot_with_eggpool(EggpoolPeriod::Day));
        assert_eq!(
            app_state.eggpool_period_request, requested,
            "an unrelated document must not erase a request the daemon never took"
        );

        // The arriving document is the retry: no key press in between.
        forward_eggpool_intent(&app_state, &sink, &mut generation, &mut last_intent, false);
        assert_eq!(
            *sink.eggpool_intents.borrow(),
            3,
            "the dropped period must be re-offered by the next document"
        );
        assert!(last_intent.is_none(), "still refused, so still unsent");
    }

    /// Once the daemon converges, the request is cleared and the retry stops.
    #[test]
    fn a_confirmed_period_stops_the_retry() {
        let mut initial = snapshot_with_eggpool(EggpoolPeriod::Day);
        initial.generation = 1;
        let mut app_state = AppState::from_snapshot(&initial);
        let sink = RefusingSink::accepting();
        let mut generation = 0_u64;
        let mut last_intent: Option<EggpoolIntentRequest> = None;
        let mut last_cron_intent: Option<CronIntentRequest> = None;

        dispatch_action(
            &mut app_state,
            action::Action::NextPane,
            &sink,
            &mut generation,
            &mut last_intent,
            &mut last_cron_intent,
        );
        dispatch_action(
            &mut app_state,
            action::Action::MoveDown,
            &sink,
            &mut generation,
            &mut last_intent,
            &mut last_cron_intent,
        );
        let requested = app_state
            .eggpool_period_request
            .expect("the key press recorded a request");

        // The daemon answers with the window it converged on.
        let mut snapshot = snapshot_with_eggpool(requested);
        snapshot.generation = 2;
        snapshot
            .eggpool
            .as_mut()
            .expect("the entry is set")
            .request_generation = 1;
        app_state.adopt_snapshot(&snapshot);
        assert_eq!(
            app_state.eggpool_period_request, None,
            "the confirmed request is cleared"
        );

        let before = *sink.eggpool_intents.borrow();
        forward_eggpool_intent(&app_state, &sink, &mut generation, &mut last_intent, false);
        assert_eq!(
            *sink.eggpool_intents.borrow(),
            before,
            "a converged window must not keep re-offering an intent"
        );
    }

    /// An EggPool-only configuration auto-opens the pane on its first
    /// document; without sending that activation the daemon keeps the worker
    /// inactive and the pane stays on its loading line forever.
    #[test]
    fn eggpool_only_first_document_sends_activation_intent() {
        let mut app_state = AppState::blank();
        let sink = RefusingSink::accepting();
        let mut generation = 0_u64;
        let mut last_intent: Option<EggpoolIntentRequest> = None;
        let mut last_cron_intent: Option<CronIntentRequest> = Some(CronIntentRequest::closed());
        let mut snapshot = snapshot_with_eggpool_entry(Vec::new(), EggpoolPeriod::Day);
        snapshot.generation = 1;

        let _ = apply_document(
            &mut app_state,
            &snapshot,
            &sink,
            &mut generation,
            &mut last_intent,
            &mut last_cron_intent,
        );

        assert_eq!(app_state.active_pane, gregg::state::Pane::Eggpool);
        assert_eq!(
            sink.last_eggpool_intent(),
            Some(EggpoolIntentRequest {
                active: true,
                period: EggpoolPeriod::Day,
                refresh: false,
            })
        );
        assert_eq!(last_intent, sink.last_eggpool_intent());
    }

    /// A reload that empties Systems while `EggPool` remains auto-switches the
    /// pane into `EggPool`, and that transition must publish activation intent.
    #[test]
    fn reload_auto_switch_to_eggpool_sends_activation_intent() {
        let mut app_state = AppState::blank();
        let sink = RefusingSink::accepting();
        let mut generation = 0_u64;
        let mut last_intent: Option<EggpoolIntentRequest> = None;
        let mut last_cron_intent: Option<CronIntentRequest> = Some(CronIntentRequest::closed());
        let mut first = snapshot_with_eggpool(EggpoolPeriod::Day);
        first.generation = 1;

        let _ = apply_document(
            &mut app_state,
            &first,
            &sink,
            &mut generation,
            &mut last_intent,
            &mut last_cron_intent,
        );
        assert_eq!(app_state.active_pane, gregg::state::Pane::Systems);
        assert_eq!(
            *sink.eggpool_intents.borrow(),
            0,
            "the handshake baseline already agrees while the pane is closed"
        );

        let mut switched = snapshot_with_eggpool_entry(Vec::new(), EggpoolPeriod::Day);
        switched.generation = 2;
        let _ = apply_document(
            &mut app_state,
            &switched,
            &sink,
            &mut generation,
            &mut last_intent,
            &mut last_cron_intent,
        );

        assert_eq!(app_state.active_pane, gregg::state::Pane::Eggpool);
        assert_eq!(
            sink.last_eggpool_intent(),
            Some(EggpoolIntentRequest {
                active: true,
                period: EggpoolPeriod::Day,
                refresh: false,
            })
        );
    }

    /// A reload that removes `EggPool` auto-closes the pane; the previous
    /// activation must be cleared so the daemon does not keep this subscriber
    /// marked active for a pane that no longer exists.
    #[test]
    fn reload_auto_close_deactivates_previous_intent() {
        let mut app_state = AppState::blank();
        let sink = RefusingSink::accepting();
        let mut generation = 0_u64;
        let mut last_intent: Option<EggpoolIntentRequest> = None;
        let mut last_cron_intent: Option<CronIntentRequest> = Some(CronIntentRequest::closed());
        let mut open = snapshot_with_eggpool_entry(Vec::new(), EggpoolPeriod::Day);
        open.generation = 1;

        let _ = apply_document(
            &mut app_state,
            &open,
            &sink,
            &mut generation,
            &mut last_intent,
            &mut last_cron_intent,
        );
        assert_eq!(app_state.active_pane, gregg::state::Pane::Eggpool);

        let mut closed = FrontendSnapshot::empty(vec![SystemSnapshotDto::placeholder(
            0,
            Reachability::Pending,
        )]);
        closed.generation = 2;
        let _ = apply_document(
            &mut app_state,
            &closed,
            &sink,
            &mut generation,
            &mut last_intent,
            &mut last_cron_intent,
        );

        assert!(app_state.eggpool.is_none());
        assert_eq!(app_state.active_pane, gregg::state::Pane::Systems);
        assert_eq!(
            sink.last_eggpool_intent(),
            Some(EggpoolIntentRequest {
                active: false,
                period: EggpoolPeriod::Day,
                refresh: false,
            })
        );
        assert_eq!(*sink.eggpool_intents.borrow(), 2);
    }
}
