//! Pure, compact rendering for the optional `EggPool` summary pane.

use std::time::Instant;

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use crate::eggpool::{EggpoolFetchOutcome, EggpoolHealthFetchOutcome};
use crate::state::{AppState, EggpoolState, EggpoolWorkerState};
use crate::ui::text::truncate_width;

/// Separator between the header's bounded tokens.
const HEADER_GAP: usize = 4;

#[allow(clippy::too_many_lines)]
pub fn render(f: &mut Frame, area: Rect, state: &AppState) {
    let Some(eggpool) = state.eggpool.as_ref() else {
        return;
    };
    if area.width < 18 || area.height < 6 {
        super::diagnostics::render_too_small(f, area);
        return;
    }
    let header = header_line(eggpool, usize::from(area.width));
    f.render_widget(
        Paragraph::new(Line::from(Span::raw(header))),
        Rect { height: 1, ..area },
    );

    let body = Rect {
        y: area.y + 1,
        height: area.height.saturating_sub(1),
        ..area
    };
    let Some(summary) = eggpool.summary.as_ref() else {
        let message = if eggpool.worker_state == EggpoolWorkerState::WorkerUnavailable {
            "EggPool worker unavailable".to_owned()
        } else if eggpool.worker_state == EggpoolWorkerState::Refreshing {
            "Loading summary…".to_owned()
        } else if let Some(error) = eggpool.last_error.as_ref() {
            outcome_text(error)
        } else {
            "Loading summary…".to_owned()
        };
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                message,
                Style::default().fg(Color::Yellow),
            ))),
            body,
        );
        if area.height >= 7 {
            super::diagnostics::render_key_hint(f, area, state);
        }
        return;
    };

    let metrics = [
        format!(
            "Accounted tokens  {}",
            format_count(summary.accounted_tokens)
        ),
        format!(
            "Cache read share  {}",
            summary
                .cache_read_ratio
                .map_or("—".into(), |v| format!("{:.1}%", v * 100.0))
        ),
        format!(
            "Output tok/s      {}",
            format_rate(summary.output_tokens_per_second)
        ),
        format!(
            "Avg TTFT          {}",
            summary.avg_ttft_ms.map_or("—".into(), format_duration)
        ),
    ];
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1); 4])
        .split(body);
    for (metric, row) in metrics.iter().zip(rows.iter()) {
        f.render_widget(Paragraph::new(Line::from(Span::raw(metric))), *row);
    }
    let footer_y = body
        .y
        .saturating_add(4)
        .min(area.bottom().saturating_sub(1));
    if let Some(footer) = footer_line(eggpool, usize::from(area.width)) {
        f.render_widget(
            Paragraph::new(footer),
            Rect {
                x: area.x,
                y: footer_y,
                width: area.width,
                height: 1,
            },
        );
    }
    if area.height >= 7 {
        super::diagnostics::render_key_hint(f, area, state);
    }
}

/// One header line: identity, current health, and the selected window.
///
/// Priority is identity/window usability: the health token is dropped
/// before either of them is truncated, and the four metric rows never
/// wrap or shift.
fn header_line(eggpool: &EggpoolState, width: usize) -> String {
    let identity = eggpool
        .endpoint
        .name
        .as_deref()
        .unwrap_or(&eggpool.endpoint.host);
    let label = format!("EggPool — {}", truncate_width(identity, width));
    let window = format!("Window: {}", eggpool.period.display_label());
    let health = health_token(eggpool);
    if fits(width, &[&label, &health, &window]) {
        return join(&[&label, &health, &window]);
    }
    if fits(width, &[&label, &window]) {
        return join(&[&label, &window]);
    }
    // Neither the health token nor a full window fits: keep the identity
    // and the window label, truncated to the available width.
    truncate_width(&join(&[&label, &window]), width)
}

/// Bounded current-health token, or an empty string when nothing is known.
///
/// The plain status word is the primary signal; a retained snapshot with a
/// failed refresh is marked stale rather than presented as current.
fn health_token(eggpool: &EggpoolState) -> String {
    match (eggpool.health.as_ref(), eggpool.last_health_error.as_ref()) {
        (Some(snapshot), None) => format!("Health: {}", snapshot.proxy.as_str()),
        (Some(snapshot), Some(_)) => format!("Health: {} (stale)", snapshot.proxy.as_str()),
        (None, Some(error)) => format!("Health: {}", health_error_text(error)),
        (None, None) => "Health: unknown".to_owned(),
    }
}

fn gap() -> String {
    " ".repeat(HEADER_GAP)
}

fn fits(width: usize, parts: &[&str]) -> bool {
    let separators = HEADER_GAP * parts.len().saturating_sub(1);
    // Terminal *cells*, not characters: `label` is built with `truncate_width`,
    // which measures cells, and the pane draws into a one-row rect, so a
    // character-count fit lets a wide glyph line overflow and get clipped —
    // taking the window label with it.
    parts
        .iter()
        .map(|part| crate::sanitize::cells(part))
        .sum::<usize>()
        + separators
        <= width
}

fn join(parts: &[&str]) -> String {
    parts.join(&gap())
}

/// One bounded footer line, chosen by diagnostic priority.
///
/// 1. local worker diagnostics, 2. summary refresh failure or staleness,
/// 3. compact provider counts, 4. nothing.
fn footer_line(eggpool: &EggpoolState, width: usize) -> Option<String> {
    let text = match eggpool.worker_state {
        EggpoolWorkerState::WorkerUnavailable => "worker unavailable".to_owned(),
        EggpoolWorkerState::Refreshing => "refreshing".to_owned(),
        EggpoolWorkerState::Idle => match eggpool.last_error.as_ref() {
            Some(error) => {
                // Absence of a timestamp is not a timestamp. A worker that has
                // never once succeeded has nothing that could be "updated", and
                // saying so is the same fabrication the success path avoids.
                let updated = eggpool
                    .last_success_at
                    .map_or("never updated".to_string(), |at| {
                        format!("Updated {}", clock_text(at))
                    });
                format!("{updated} — refresh failed: {}", outcome_text(error))
            }
            None => provider_counts_text(eggpool),
        },
    };
    if text.is_empty() {
        None
    } else {
        Some(truncate_width(&text, width))
    }
}

/// Bounded provider context, or an empty string when it is not worth the
/// footer budget.
fn provider_counts_text(eggpool: &EggpoolState) -> String {
    let Some(snapshot) = eggpool.health.as_ref() else {
        return String::new();
    };
    let counts = snapshot.provider_counts();
    if counts.iter().all(|count| *count == 0) {
        return "Providers: none reported".to_owned();
    }
    let words = ["ready", "degraded", "unavailable", "disabled", "unknown"];
    let parts: Vec<String> = counts
        .iter()
        .zip(words)
        .filter(|(count, _)| **count > 0)
        .map(|(count, word)| format!("{count} {word}"))
        .collect();
    format!("Providers: {}", parts.join(" · "))
}

#[allow(clippy::cast_precision_loss)]
fn format_count(value: u64) -> String {
    const UNITS: [&str; 7] = ["", "K", "M", "B", "T", "P", "E"];
    let mut value = value as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        value.round().to_string()
    } else {
        format!("{value:.1}{}", UNITS[unit])
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn format_rate(value: f64) -> String {
    if !value.is_finite() || value < 0.0 {
        return "—".into();
    }
    if value < 1000.0 {
        format!("{value:.1} tok/s")
    } else {
        format!("{} tok/s", format_count(value as u64))
    }
}

fn format_duration(value: f64) -> String {
    if !value.is_finite() || value < 0.0 {
        "—".into()
    } else {
        format!("{value:.1} ms")
    }
}

/// How long ago the last successful `EggPool` refresh was, in whole units.
///
/// Elapsed wording (`for 3m`), never `… ago`, matching the cron pane's elapsed
/// states and its unit ladder — the two panes must not disagree about how long
/// three minutes is. The instant is the real one: a summary whose last success
/// was hours ago is stale, and an unconditional "recently" states the opposite
/// of what the footer exists to report.
fn clock_text(at: Instant) -> String {
    let age = Instant::now().saturating_duration_since(at);
    let millis = u64::try_from(age.as_millis()).unwrap_or(u64::MAX);
    format!("for {}", crate::ui::cron::duration_label(millis))
}

/// Bounded health diagnostic text. Raw bodies, credentials, and upstream
/// error text are never rendered.
fn health_error_text(outcome: &EggpoolHealthFetchOutcome) -> &'static str {
    match outcome {
        EggpoolHealthFetchOutcome::AuthenticationRequired => "auth required",
        EggpoolHealthFetchOutcome::Forbidden => "forbidden",
        EggpoolHealthFetchOutcome::Unsupported => "unsupported",
        EggpoolHealthFetchOutcome::InvalidApiKey => "invalid api key",
        EggpoolHealthFetchOutcome::Timeout => "timed out",
        // Every local transport failure renders the same bounded word: a
        // transport failure is never a `EggPool`-reported proxy status.
        EggpoolHealthFetchOutcome::ConnectionRefused
        | EggpoolHealthFetchOutcome::DnsFailure
        | EggpoolHealthFetchOutcome::NetworkError => "unreachable",
        EggpoolHealthFetchOutcome::HttpStatus(code) if *code == 503 => "unavailable",
        EggpoolHealthFetchOutcome::BodyTooLarge => "response too large",
        EggpoolHealthFetchOutcome::DecodeError => "invalid response",
        EggpoolHealthFetchOutcome::UnsupportedSchema => "schema unsupported",
        EggpoolHealthFetchOutcome::InvalidStatus => "invalid status",
        EggpoolHealthFetchOutcome::InvalidEndpoint => "invalid endpoint",
        EggpoolHealthFetchOutcome::HttpStatus(_) => "unavailable",
        EggpoolHealthFetchOutcome::Online(_) => "unknown",
    }
}

fn outcome_text(outcome: &EggpoolFetchOutcome) -> String {
    match outcome {
        EggpoolFetchOutcome::MissingApiKeyEnv { name } => {
            format!("API key environment variable {name} is not set")
        }
        EggpoolFetchOutcome::Unauthorized => "authentication required or key rejected".into(),
        EggpoolFetchOutcome::InvalidApiKey => "invalid api key".into(),
        EggpoolFetchOutcome::Forbidden => "access forbidden".into(),
        EggpoolFetchOutcome::StatsUnavailable => {
            "stats unavailable — enable EggPool dashboard/statistics routes".into()
        }
        EggpoolFetchOutcome::Timeout => "request timed out".into(),
        EggpoolFetchOutcome::ConnectionRefused => "connection refused".into(),
        EggpoolFetchOutcome::DnsFailure => "DNS lookup failed".into(),
        EggpoolFetchOutcome::NetworkError => "network error".into(),
        EggpoolFetchOutcome::HttpStatus(code) => format!("HTTP {code}"),
        EggpoolFetchOutcome::BodyTooLarge => "response too large".into(),
        EggpoolFetchOutcome::DecodeError => "invalid JSON response".into(),
        EggpoolFetchOutcome::InvalidSummary => "invalid summary response".into(),
        EggpoolFetchOutcome::Cancelled => "refresh cancelled".into(),
        EggpoolFetchOutcome::InvalidEndpoint => "invalid endpoint".into(),
        EggpoolFetchOutcome::Online(_) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, EggpoolEntry, EggpoolScheme};
    use std::time::Duration;

    /// The footer's age counts up from the last success.
    ///
    /// The subtraction had its operands reversed, so every age saturated to
    /// zero and the footer always read "for 0ms" — the pane claimed a fresh
    /// refresh no matter how old the data was.
    #[test]
    fn the_elapsed_label_counts_up_from_the_last_success() {
        let past = Instant::now()
            .checked_sub(Duration::from_secs(90))
            .expect("a minute ago is representable");
        let label = clock_text(past);
        assert_eq!(label, "for 1m30s", "a minute-old refresh reads in minutes");
    }

    /// A clock that jumps backwards reads as zero, never as a wrapped age.
    #[test]
    fn a_stamp_in_the_future_reads_as_fresh_rather_than_wrapping() {
        let label = clock_text(Instant::now() + Duration::from_secs(60));
        assert_eq!(label, "for 0ms", "a future stamp saturates to zero");
    }

    /// A success timestamp published by the daemon and adopted through the
    /// real document path renders the true age in the footer instead of the
    /// old future-stamp `for 0ms`.
    #[test]
    fn adopted_success_timestamp_renders_its_true_age() {
        let config = Config {
            eggpool: Some(EggpoolEntry {
                id: "pool".into(),
                host: "127.0.0.1".into(),
                port: 11300,
                scheme: EggpoolScheme::Http,
                name: None,
                api_key_env: None,
            }),
            ..Config::default()
        };
        let mut fleet = crate::state::FleetState::from_config(&config);
        let now = Instant::now();
        let now_unix_ms = crate::state::now_unix_ms();
        let eggpool = fleet.eggpool.as_mut().expect("configured");
        eggpool.worker_state = EggpoolWorkerState::Idle;
        eggpool.last_error = Some(EggpoolFetchOutcome::Timeout);
        eggpool.last_success_at = Some(
            now.checked_sub(Duration::from_secs(90))
                .expect("a minute and a half ago is representable"),
        );
        let document = fleet.to_dto(now, now_unix_ms, 1);
        let mut state = AppState::from_snapshot(&document);
        with_summary(&mut state);
        let output = buffer(&state, 100, 8);
        let footer = output
            .lines()
            .find(|line| line.contains("refresh failed"))
            .unwrap_or_else(|| panic!("no footer: {output}"));
        assert!(
            footer.contains("Updated for 1m30s"),
            "the footer must render the adopted age, not 0ms: {footer:?}"
        );
    }
    use crate::eggpool::{EggpoolHealthSnapshot, EggpoolProviderHealth, EggpoolProxyHealth};
    use crate::state::AppState;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn state() -> AppState {
        let config = Config {
            eggpool: Some(EggpoolEntry {
                id: "pool".into(),
                host: "pool.local".into(),
                port: 11300,
                scheme: EggpoolScheme::Http,
                name: Some("Main EggPool".into()),
                api_key_env: Some("SECRET_ENV".into()),
            }),
            ..Config::default()
        };
        AppState::synthetic(&config)
    }

    fn buffer(state: &AppState, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), state))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer.cell((x, y)).unwrap().symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn snapshot(proxy: crate::eggpool::EggpoolProxyHealth) -> EggpoolHealthSnapshot {
        EggpoolHealthSnapshot {
            schema_version: 1,
            proxy,
            available: true,
            reason_code: None,
            uptime_seconds: None,
            model_count: None,
            routable_accounts: None,
            enabled_accounts: None,
            providers: vec![
                provider_row("a", EggpoolProviderHealth::Ready),
                provider_row("b", EggpoolProviderHealth::Ready),
                provider_row("c", EggpoolProviderHealth::Degraded),
                provider_row("d", EggpoolProviderHealth::Unavailable),
            ],
        }
    }

    fn provider_row(id: &str, status: EggpoolProviderHealth) -> crate::eggpool::EggpoolProviderRow {
        crate::eggpool::EggpoolProviderRow {
            id: id.into(),
            status,
            observation: None,
        }
    }

    fn with_summary(state: &mut AppState) {
        state.eggpool.as_mut().unwrap().summary = Some(crate::eggpool::EggpoolSummary {
            accounted_tokens: 1_250_000,
            cache_read_ratio: None,
            output_tokens_per_second: 12.5,
            avg_ttft_ms: None,
            period: crate::eggpool::EggpoolPeriod::Hour,
        });
    }

    #[test]
    fn large_count_is_bounded() {
        assert_eq!(format_count(u64::MAX), "18.4E");
    }

    #[test]
    fn errors_do_not_expose_raw_outcomes() {
        assert_eq!(
            outcome_text(&EggpoolFetchOutcome::Timeout),
            "request timed out"
        );
        assert_eq!(
            health_error_text(&EggpoolHealthFetchOutcome::AuthenticationRequired),
            "auth required"
        );
        assert_eq!(
            health_error_text(&EggpoolHealthFetchOutcome::Unsupported),
            "unsupported"
        );
    }

    #[test]
    fn pending_buffer_identifies_window_without_secret() {
        let output = buffer(&state(), 80, 8);
        assert!(output.contains("EggPool — Main EggPool"));
        assert!(output.contains("Health: unknown"));
        assert!(output.contains("Window: 1 hour"));
        assert!(output.contains("Loading summary…"));
        assert!(!output.contains("SECRET_ENV"));
    }

    #[test]
    fn success_buffer_has_exact_four_metric_labels() {
        let mut state = state();
        with_summary(&mut state);
        let output = buffer(&state, 100, 8);
        for label in [
            "Accounted tokens",
            "Cache read share",
            "Output tok/s",
            "Avg TTFT",
        ] {
            assert!(output.contains(label), "missing {label}: {output}");
        }
        assert!(output.contains("1.2M"));
        assert!(!output.contains("SECRET_ENV"));
    }

    #[test]
    fn proxy_health_is_a_plain_header_token_with_bounded_provider_counts() {
        for (proxy, word) in [
            (EggpoolProxyHealth::Ready, "ready"),
            (EggpoolProxyHealth::Degraded, "degraded"),
            (EggpoolProxyHealth::Unready, "unready"),
        ] {
            let mut state = state();
            with_summary(&mut state);
            state.eggpool.as_mut().unwrap().health = Some(snapshot(proxy));
            let output = buffer(&state, 100, 8);
            assert!(
                output.contains(&format!("Health: {word}")),
                "missing health token: {output}"
            );
            assert!(output.contains("Providers: 2 ready · 1 degraded · 1 unavailable"));
            // The four metric labels are unchanged by the health plane.
            assert!(output.contains("Accounted tokens"));
            assert!(output.contains("Avg TTFT"));
        }
    }

    #[test]
    fn failed_health_refresh_keeps_but_marks_the_snapshot_stale() {
        let mut state = state();
        with_summary(&mut state);
        state.eggpool.as_mut().unwrap().health = Some(snapshot(EggpoolProxyHealth::Degraded));
        state.eggpool.as_mut().unwrap().last_health_error =
            Some(EggpoolHealthFetchOutcome::ConnectionRefused);
        let output = buffer(&state, 100, 8);
        assert!(output.contains("Health: degraded (stale)"), "{output}");
        assert!(output.contains("Accounted tokens"));
    }

    #[test]
    fn health_failures_without_a_snapshot_render_a_bounded_reason() {
        let mut state = state();
        with_summary(&mut state);
        state.eggpool.as_mut().unwrap().last_health_error =
            Some(EggpoolHealthFetchOutcome::AuthenticationRequired);
        let output = buffer(&state, 100, 8);
        assert!(output.contains("Health: auth required"), "{output}");
        // No provider counts without a snapshot.
        assert!(!output.contains("Providers:"));
    }

    #[test]
    fn worker_unavailable_outranks_health_and_summary_diagnostics() {
        let mut state = state();
        with_summary(&mut state);
        state.eggpool.as_mut().unwrap().health = Some(snapshot(EggpoolProxyHealth::Ready));
        state.eggpool.as_mut().unwrap().last_error = Some(EggpoolFetchOutcome::Timeout);
        state.eggpool.as_mut().unwrap().worker_state = EggpoolWorkerState::WorkerUnavailable;
        let output = buffer(&state, 100, 8);
        assert!(output.contains("worker unavailable"), "{output}");
        assert!(!output.contains("refresh failed"));
        assert!(!output.contains("Providers:"));
    }

    #[test]
    fn summary_failure_outranks_provider_counts() {
        let mut state = state();
        with_summary(&mut state);
        state.eggpool.as_mut().unwrap().health = Some(snapshot(EggpoolProxyHealth::Ready));
        state.eggpool.as_mut().unwrap().last_error = Some(EggpoolFetchOutcome::Timeout);
        let output = buffer(&state, 100, 8);
        assert!(
            output.contains("refresh failed: request timed out"),
            "{output}"
        );
        assert!(!output.contains("Providers:"));
    }

    #[test]
    fn narrow_panes_keep_identity_and_window_and_drop_health_first() {
        let mut state = state();
        with_summary(&mut state);
        state.eggpool.as_mut().unwrap().health = Some(snapshot(EggpoolProxyHealth::Degraded));
        let output = buffer(&state, 40, 8);
        assert!(output.contains("EggPool — Main EggPool"), "{output}");
        assert!(output.contains("Window: 1 hour"), "{output}");
        assert!(!output.contains("Health:"), "{output}");
        assert!(output.contains("Accounted tokens"), "{output}");

        // Below the identity/window budget the line truncates instead of
        // wrapping, and the four metric rows still render.
        let output = buffer(&state, 24, 8);
        assert!(output.contains("EggPool — Main EggP"), "{output}");
        assert!(output.contains("Accounted tokens"), "{output}");
    }

    #[test]
    fn unknown_health_with_no_snapshot_reports_a_stable_bounded_word() {
        let mut state = state();
        with_summary(&mut state);
        state.eggpool.as_mut().unwrap().health = Some(EggpoolHealthSnapshot {
            providers: Vec::new(),
            ..snapshot(EggpoolProxyHealth::Ready)
        });
        let output = buffer(&state, 100, 8);
        assert!(output.contains("Health: ready"), "{output}");
        assert!(output.contains("Providers: none reported"), "{output}");
    }

    /// A worker that has never succeeded has nothing that could be "updated".
    #[test]
    fn a_first_ever_refresh_failure_never_says_updated() {
        let mut state = state();
        with_summary(&mut state);
        let eggpool = state.eggpool.as_mut().unwrap();
        eggpool.worker_state = EggpoolWorkerState::Idle;
        eggpool.last_error = Some(EggpoolFetchOutcome::Timeout);
        eggpool.last_success_at = None;
        let output = buffer(&state, 100, 8);
        let footer = output
            .lines()
            .find(|line| line.contains("refresh failed"))
            .unwrap_or_else(|| panic!("no footer: {output}"));
        assert!(
            footer.trim_start().starts_with("never updated"),
            "absence of a timestamp must be stated, not rendered as one: {footer:?}"
        );
        assert!(
            !footer.trim_start().starts_with("updated"),
            "the footer must never claim a successful update: {footer:?}"
        );
    }

    /// Fit is measured in terminal cells, not characters.
    ///
    /// `label` is built by `truncate_width`, which measures cells, and the
    /// header is drawn into a one-row rect. Counting characters let a wide-glyph
    /// identity pass the fit test while overflowing the pane, and the clipped
    /// surplus was the window label — the very thing the pane must never drop.
    #[test]
    fn header_fit_is_measured_in_cells_not_characters() {
        let wide = "테스트 서버";
        assert_eq!(wide.chars().count(), 6, "six characters …");
        assert_eq!(crate::sanitize::cells(wide), 11, "… but eleven cells");

        assert!(
            fits(11, &[wide]),
            "an eleven-cell line fits an eleven-cell pane even though it is six characters"
        );
        assert!(!fits(10, &[wide]), "eleven cells cannot fit in ten");
        // 11 + 4 (separator) + 1 for the second part.
        assert!(!fits(15, &[wide, "x"]), "separators count toward the fit");
        assert!(fits(16, &[wide, "x"]));
    }

    /// A wide-glyph identity keeps the rest of the header intact.
    #[test]
    fn a_wide_glyph_identity_does_not_cost_the_pane_its_window_label() {
        let mut state = state();
        with_summary(&mut state);
        let eggpool = state.eggpool.as_mut().unwrap();
        eggpool.endpoint.name = Some("테스트 서버".to_owned());
        eggpool.health = Some(snapshot(EggpoolProxyHealth::Degraded));

        // label 21 cells + health 16 + window 13 + two 4-cell gaps = 58.
        let output = buffer(&state, 60, 8);
        // The extracted buffer pads a wide glyph's second cell with a space, so
        // the identity is matched on its ASCII-safe parts rather than on the
        // glyph run itself.
        assert!(output.contains("테 스 트"), "identity: {output}");
        assert!(output.contains("Window: 1 hour"), "window: {output}");
        assert!(output.contains("Health: degraded"), "health: {output}");
    }
}
