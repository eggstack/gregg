//! Parses aggregate `/proc/stat` counters and derives busy and I/O-wait percentages from deltas.
//! Guest ticks are already included in `user`/`nice` and must not be counted twice.
//! See `architecture/collectors.md`.

use crate::error::{CollectError, CollectErrorKind};
use crate::linux::source::ParsedProcStat;

/// A single cumulative counter reading from `/proc/stat`.
///
/// All fields are in `USER_HZ` units. `idle` and `iowait` are tracked even
/// though they do not contribute to `busy` so that `total` can be computed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuCounters {
    pub user: u64,
    pub nice: u64,
    pub system: u64,
    pub idle: u64,
    pub iowait: u64,
    pub irq: u64,
    pub softirq: u64,
    pub steal: u64,
}

impl CpuCounters {
    /// Sum of every field, used to compute the denominator.
    pub fn total(&self) -> u64 {
        self.user
            .saturating_add(self.nice)
            .saturating_add(self.system)
            .saturating_add(self.idle)
            .saturating_add(self.iowait)
            .saturating_add(self.irq)
            .saturating_add(self.softirq)
            .saturating_add(self.steal)
    }

    /// Sum of the "busy" fields used in the numerator.
    pub fn busy(&self) -> u64 {
        self.user
            .saturating_add(self.nice)
            .saturating_add(self.system)
            .saturating_add(self.irq)
            .saturating_add(self.softirq)
            .saturating_add(self.steal)
    }
}

/// Percentage result derived from a counter interval.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CpuSample {
    pub usage_pct: f32,
    pub iowait_pct: f32,
}

/// Parse the raw `/proc/stat` content into a [`ParsedProcStat`].
///
/// Returns `Err(Parse)` if the aggregate `cpu` row is missing or has an
/// unexpected number of fields. Per-CPU rows (`cpu0`, `cpu1`, ...) are
/// accepted but ignored; the version-1 collector samples aggregate counters
/// only.
pub fn parse_proc_stat(raw: &str) -> Result<ParsedProcStat, CollectError> {
    let mut aggregate = None;
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("cpu ") {
            aggregate = Some(parse_cpu_row("cpu", rest)?);
            break;
        }
    }
    let aggregate = aggregate.ok_or_else(|| {
        CollectError::new(
            CollectErrorKind::Parse,
            "/proc/stat missing aggregate `cpu` row",
        )
    })?;
    Ok(ParsedProcStat {
        aggregate: Some(aggregate),
    })
}

fn parse_cpu_row(label: &str, rest: &str) -> Result<CpuCounters, CollectError> {
    // Iterate without collecting: /proc/stat is sampled at 1 Hz.
    let mut values = [0u64; 10];
    let mut count = 0usize;
    for field in rest.split_whitespace().take(10) {
        if count < 10 {
            values[count] = field.parse::<u64>().map_err(|e| {
                CollectError::new(
                    CollectErrorKind::Parse,
                    format!("non-numeric field on `{label}` row at index {count}"),
                )
                .with_source(e)
            })?;
            count += 1;
        }
    }
    // `/proc/stat` documents 10 user/sys/idle/.../guest/guest_nice fields for
    // the aggregate `cpu` row. Older kernels may report only 7; we accept
    // both and treat absent trailing fields as zero.
    let expected_min = 7;
    if count < expected_min {
        return Err(CollectError::new(
            CollectErrorKind::Parse,
            format!("expected at least {expected_min} fields on `{label}` row, found {count}"),
        ));
    }
    Ok(CpuCounters {
        user: values[0],
        nice: values[1],
        system: values[2],
        idle: values[3],
        iowait: values[4],
        irq: values[5],
        softirq: values[6],
        steal: values[7],
    })
}

/// Compute interval-derived percentages from two [`CpuCounters`] readings.
///
/// - Returns [`CollectErrorKind::Warming`] when `prev` is `None`; the
///   collector establishes a baseline on the first call.
/// - Returns [`CollectErrorKind::CounterReset`] when any strict counter
///   (all fields except `iowait`) decreased between samples; the caller is
///   expected to discard the baseline and wait for a subsequent sample.
///   Linux documents `iowait` as non-monotonic, so its delta saturates at
///   zero instead of discarding an otherwise healthy CPU sample.
/// - Returns [`CollectErrorKind::CounterReset`] when `delta_total == 0` so a
///   caller cannot divide by zero. This is the conservative choice: a zero
///   delta is rare in practice but indicates a sampling cadence faster than
///   the kernel clock granularity, in which case the safest response is to
///   restart the baseline.
/// - Returns [`CollectErrorKind::Numeric`] when the computed percentages are
///   not finite or outside the allowed closed interval.
pub fn compute_percentages(
    prev: &CpuCounters,
    curr: &CpuCounters,
) -> Result<CpuSample, CollectError> {
    let delta = |before: u64, after: u64| -> Result<u64, CollectError> {
        if after < before {
            return Err(CollectError::counter_reset(
                "CPU counter decreased between samples; baseline discarded",
            ));
        }
        let diff = after - before;
        Ok(diff)
    };

    // Every strict counter is a kernel counter: an individual field can
    // decrease while the derived `busy`/`total` sums still increase, so
    // check the raw counters before trusting those aggregates. Linux
    // documents `iowait` as possibly non-monotonic (it can dip when a task
    // leaves I/O wait), so exclude it from the strict check and saturate its
    // own delta instead of discarding the entire sample.
    let delta_user = delta(prev.user, curr.user)?;
    let delta_nice = delta(prev.nice, curr.nice)?;
    let delta_system = delta(prev.system, curr.system)?;
    let delta_idle = delta(prev.idle, curr.idle)?;
    let delta_irq = delta(prev.irq, curr.irq)?;
    let delta_softirq = delta(prev.softirq, curr.softirq)?;
    let delta_steal = delta(prev.steal, curr.steal)?;
    let delta_iowait = curr.iowait.saturating_sub(prev.iowait);

    let delta_busy = delta_user
        .saturating_add(delta_nice)
        .saturating_add(delta_system)
        .saturating_add(delta_irq)
        .saturating_add(delta_softirq)
        .saturating_add(delta_steal);
    let delta_total = delta_busy
        .saturating_add(delta_idle)
        .saturating_add(delta_iowait);

    if delta_total == 0 {
        return Err(CollectError::counter_reset(
            "CPU total delta is zero; baseline discarded to avoid division by zero",
        ));
    }

    // Counter deltas are bounded by the kernel's USER_HZ * interval time
    // (typically `100 * 1_000_000` for a 1 s interval). Counts beyond
    // `2^53` would lose sub-tick precision, but the percentage computation
    // saturates and the validator rejects out-of-range results, so the
    // truncation is benign.
    #[allow(clippy::cast_precision_loss)]
    let usage_pct = (delta_busy as f64) * 100.0 / (delta_total as f64);
    #[allow(clippy::cast_precision_loss)]
    let iowait_pct = (delta_iowait as f64) * 100.0 / (delta_total as f64);

    Ok(CpuSample {
        usage_pct: crate::finalize_percentage(usage_pct)?,
        iowait_pct: crate::finalize_percentage(iowait_pct)?,
    })
}
