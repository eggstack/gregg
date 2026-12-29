//! Derives macOS CPU utilization from Mach tick deltas; macOS has no aggregate I/O-wait metric.
//! See `architecture/collectors.md`.

use crate::error::CollectError;
use crate::macos::ffi::RawCpuTicks;

/// Percentage result derived from a counter interval.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CpuSample {
    pub usage_pct: f32,
}

/// Compute interval-derived CPU percentage from two [`RawCpuTicks`] readings.
///
/// - Returns [`crate::error::CollectErrorKind::Warming`] when this is the first sample
///   (callers should establish a baseline).
/// - Returns [`crate::error::CollectErrorKind::CounterReset`] when any counter decreased
///   between samples.
/// - Returns [`crate::error::CollectErrorKind::CounterReset`] when `delta_total == 0`
///   to avoid division by zero.
/// - Returns [`crate::error::CollectErrorKind::Numeric`] when the result is not finite.
pub fn compute_cpu_percentages(
    prev: &RawCpuTicks,
    curr: &RawCpuTicks,
) -> Result<CpuSample, CollectError> {
    let delta = |before: u64, after: u64| -> Result<u64, CollectError> {
        if after < before {
            return Err(CollectError::counter_reset(
                "CPU counter decreased between samples; baseline discarded",
            ));
        }
        Ok(after - before)
    };

    // Check every stored counter, not only the derived sums: a decrease in
    // one field can be masked when another rises enough that both `busy` and
    // `total` still increase.
    for (before, after) in [
        (prev.user, curr.user),
        (prev.system, curr.system),
        (prev.idle, curr.idle),
        (prev.nice, curr.nice),
    ] {
        delta(before, after)?;
    }

    let delta_busy = delta(prev.busy(), curr.busy())?;
    let delta_total = delta(prev.total(), curr.total())?;

    if delta_total == 0 {
        return Err(CollectError::counter_reset(
            "CPU total delta is zero; baseline discarded to avoid division by zero",
        ));
    }

    #[allow(clippy::cast_precision_loss)]
    let usage_pct = (delta_busy as f64) * 100.0 / (delta_total as f64);

    Ok(CpuSample {
        usage_pct: crate::finalize_percentage(usage_pct)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::CollectErrorKind;

    #[test]
    fn normal_delta() {
        let prev = RawCpuTicks {
            user: 1000,
            system: 500,
            idle: 8000,
            nice: 100,
        };
        let curr = RawCpuTicks {
            user: 1500,
            system: 700,
            idle: 8500,
            nice: 200,
        };
        let sample = compute_cpu_percentages(&prev, &curr).expect("computes");
        // busy_prev = 1600, busy_curr = 2400, delta_busy = 800
        // total_prev = 9600, total_curr = 10900, delta_total = 1300
        // usage_pct = 800 / 1300 * 100 ≈ 61.5385
        assert!((sample.usage_pct - 61.538_5_f32).abs() < 0.01);
    }

    #[test]
    fn zero_delta_returns_counter_reset() {
        let ticks = RawCpuTicks {
            user: 1000,
            system: 500,
            idle: 8000,
            nice: 100,
        };
        let err = compute_cpu_percentages(&ticks, &ticks).expect_err("zero delta");
        assert_eq!(err.kind, CollectErrorKind::CounterReset);
    }

    #[test]
    fn counter_decrease_returns_counter_reset() {
        let prev = RawCpuTicks {
            user: 2000,
            system: 1000,
            idle: 5000,
            nice: 200,
        };
        let curr = RawCpuTicks {
            user: 1000,
            system: 500,
            idle: 8000,
            nice: 100,
        };
        let err = compute_cpu_percentages(&prev, &curr).expect_err("decrease");
        assert_eq!(err.kind, CollectErrorKind::CounterReset);
    }

    #[test]
    fn full_busy_yields_100_percent() {
        let prev = RawCpuTicks {
            user: 0,
            system: 0,
            idle: 0,
            nice: 0,
        };
        let curr = RawCpuTicks {
            user: 100,
            system: 0,
            idle: 0,
            nice: 0,
        };
        let sample = compute_cpu_percentages(&prev, &curr).expect("computes");
        assert!((sample.usage_pct - 100.0).abs() < 1e-6);
    }

    #[test]
    fn raw_ticks_total_and_busy() {
        let ticks = RawCpuTicks {
            user: 100,
            system: 50,
            idle: 800,
            nice: 10,
        };
        assert_eq!(ticks.busy(), 160);
        assert_eq!(ticks.total(), 960);
    }

    #[test]
    fn masked_idle_decrease_returns_counter_reset() {
        let prev = RawCpuTicks {
            user: 100,
            system: 0,
            idle: 1000,
            nice: 0,
        };
        let curr = RawCpuTicks {
            user: 200,
            system: 0,
            idle: 950,
            nice: 0,
        };
        // busy rises 100->200 and total rises 1100->1150; only idle fell.
        let err = compute_cpu_percentages(&prev, &curr).expect_err("idle decrease");
        assert_eq!(err.kind, CollectErrorKind::CounterReset);
    }
}
