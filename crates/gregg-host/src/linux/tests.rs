//! Host Linux collector tests.
//!
//! Asserts on [`HostSample`](crate::model::HostSample) directly; wire
//! validation stays in `greggd`.

use std::path::Path;

use super::fixtures::read_fixture;
use super::identity::collect_identity;
use super::memory::{compute_memory, compute_swap, parse_meminfo};
use super::source::{MemorySource, ProcSource};
use super::{compute_percentages, parse_proc_stat, LinuxCollector};
use crate::error::CollectErrorKind;
use crate::HostCollector;

fn source_from(
    fixtures: &[(&str, &str)],
    cores: usize,
    os_release_fixture: Option<&str>,
) -> ProcSource {
    let mut mem = MemorySource::new().with_logical_cores(cores);
    for (fixture_name, path) in fixtures {
        mem = mem.with_file(Path::new(path), read_fixture(fixture_name));
    }
    if !mem.has_file("/proc/sys/kernel/hostname") {
        mem = mem.with_file(Path::new("/proc/sys/kernel/hostname"), "test-host\n");
    }
    let mut source = ProcSource::for_memory(mem);
    if let Some(name) = os_release_fixture {
        let path = Path::new("/etc/os-release").to_path_buf();
        source
            .memory_source_mut()
            .expect("memory source")
            .add_file(&path, read_fixture(name));
        source = source.with_os_release_path(path);
    }
    source
}

#[test]
fn parses_aggregate_cpu_row() {
    let raw = read_fixture("ubuntu_x86_64_proc_stat_a.txt");
    let parsed = parse_proc_stat(&raw).expect("parses");
    let aggregate = parsed.aggregate.expect("aggregate present");
    assert_eq!(aggregate.user, 100);
    assert_eq!(aggregate.idle, 8000);
    assert_eq!(aggregate.iowait, 30);
}

#[test]
fn missing_aggregate_cpu_row_is_parse_error() {
    let raw = "cpu0 1 2 3 4 5 6 7 0 0 0\nintr 1\n";
    let err = parse_proc_stat(raw).expect_err("aggregate row is required");
    assert_eq!(err.kind, CollectErrorKind::Parse);
}

#[test]
fn masked_raw_field_decrease_returns_counter_reset() {
    use super::CpuCounters;
    let prev = CpuCounters {
        user: 100,
        nice: 0,
        system: 0,
        idle: 1000,
        iowait: 0,
        irq: 0,
        softirq: 0,
        steal: 0,
    };
    let curr = CpuCounters {
        user: 200,
        nice: 0,
        system: 0,
        idle: 950,
        iowait: 0,
        irq: 0,
        softirq: 0,
        steal: 0,
    };
    // busy rises 100->200 and total rises 1100->1150, so only the raw idle
    // field reveals the reset.
    let err = compute_percentages(&prev, &curr).expect_err("idle decrease");
    assert_eq!(err.kind, CollectErrorKind::CounterReset);
}

#[test]
fn iowait_decrease_does_not_reset_healthy_cpu_sample() {
    use super::CpuCounters;
    let prev = CpuCounters {
        user: 100,
        nice: 0,
        system: 50,
        idle: 8000,
        iowait: 80,
        irq: 5,
        softirq: 2,
        steal: 1,
    };
    let curr = CpuCounters {
        user: 150,
        nice: 0,
        system: 60,
        idle: 8050,
        iowait: 30,
        irq: 6,
        softirq: 3,
        steal: 1,
    };
    let sample = compute_percentages(&prev, &curr).expect("iowait dip is not a reset");
    // Deltas: user 50 + system 10 + irq 1 + softirq 1 = 62 busy; idle 50;
    // iowait saturates to 0; total = 112.
    assert!((sample.usage_pct - (62.0 * 100.0 / 112.0)).abs() < 1e-3);
    assert!(sample.iowait_pct.abs() < 1e-6);
}

#[test]
fn counter_delta_matches_hand_calculated_fixture() {
    use super::CpuCounters;
    let prev = CpuCounters {
        user: 100,
        nice: 0,
        system: 50,
        idle: 8000,
        iowait: 30,
        irq: 5,
        softirq: 2,
        steal: 1,
    };
    let curr = CpuCounters {
        user: 150,
        nice: 0,
        system: 60,
        idle: 8050,
        iowait: 50,
        irq: 6,
        softirq: 3,
        steal: 1,
    };
    let sample = compute_percentages(&prev, &curr).expect("computes");
    assert!((sample.usage_pct - 46.969_7_f32).abs() < 1e-3);
    assert!((sample.iowait_pct - 15.151_5_f32).abs() < 1e-3);
}

#[test]
fn first_sample_is_warming() {
    let mut collector = LinuxCollector::with_source(
        source_from(
            &[
                ("ubuntu_x86_64_proc_stat_a.txt", "/proc/stat"),
                ("ubuntu_x86_64_proc_loadavg.txt", "/proc/loadavg"),
                ("ubuntu_x86_64_proc_meminfo.txt", "/proc/meminfo"),
            ],
            4,
            Some("ubuntu_x86_64_os_release.txt"),
        ),
        None,
    )
    .expect("collector constructs");
    let err = collector.sample().expect_err("first sample warms");
    assert_eq!(err.kind, CollectErrorKind::Warming);
}

#[test]
fn warming_then_valid_sample_yields_host_sample() {
    let mut collector = LinuxCollector::with_source(
        source_from(
            &[
                ("ubuntu_x86_64_proc_stat_a.txt", "/proc/stat"),
                ("ubuntu_x86_64_proc_loadavg.txt", "/proc/loadavg"),
                ("ubuntu_x86_64_proc_meminfo.txt", "/proc/meminfo"),
            ],
            8,
            Some("ubuntu_x86_64_os_release.txt"),
        ),
        Some("deadpool"),
    )
    .expect("collector constructs");
    let _ = collector.sample().expect_err("warming");
    collector
        .source_mut()
        .memory_source_mut()
        .expect("memory source")
        .add_file("/proc/stat", read_fixture("ubuntu_x86_64_proc_stat_b.txt"));
    let metrics = collector.sample().expect("second sample succeeds");
    assert_eq!(metrics.logical_cores, 8);
    assert!((metrics.cpu_usage_pct.expect("cpu") - 46.969_7_f32).abs() < 1e-3);
    assert!((metrics.cpu_iowait_pct.expect("iowait") - 15.151_5_f32).abs() < 1e-3);
    let load = metrics.load.expect("load");
    assert!((load.one - 1.32).abs() < 1e-3);
    assert!(metrics.memory.total_bytes > 0);
    assert!(metrics.swap.is_some());
    assert!(metrics.commit.is_none());
    let identity = collector.identity().expect("identity");
    assert!(identity.name.contains("deadpool"));
    assert_eq!(identity.os_name, "Ubuntu 24.04 LTS");
    let caps = collector.capabilities();
    assert!(caps.cpu_iowait && caps.load_average && caps.swap);
    assert!(!caps.memory_commit);
}

#[test]
fn counter_reset_then_recovery_without_spike() {
    let mut collector = LinuxCollector::with_source(
        source_from(
            &[
                ("cpu_reset_proc_stat_a.txt", "/proc/stat"),
                ("ubuntu_x86_64_proc_loadavg.txt", "/proc/loadavg"),
                ("ubuntu_x86_64_proc_meminfo.txt", "/proc/meminfo"),
            ],
            8,
            Some("ubuntu_x86_64_os_release.txt"),
        ),
        None,
    )
    .expect("collector constructs");
    let _ = collector.sample().expect_err("warming baseline");
    collector
        .source_mut()
        .memory_source_mut()
        .expect("memory source")
        .add_file("/proc/stat", read_fixture("cpu_reset_proc_stat_b.txt"));
    let err = collector.sample().expect_err("counter reset reported");
    assert_eq!(err.kind, CollectErrorKind::CounterReset);
    collector
        .source_mut()
        .memory_source_mut()
        .expect("memory source")
        .add_file("/proc/stat", read_fixture("ubuntu_x86_64_proc_stat_b.txt"));
    // Recovery would need a fresh monotonic increase over the reset
    // baseline; at minimum the collector must not spike and must either
    // warm, reset, or yield a finite percentage.
    match collector.sample() {
        Ok(metrics) => {
            let cpu = metrics.cpu_usage_pct.expect("cpu");
            assert!(cpu.is_finite() && (0.0..=100.0).contains(&cpu));
        }
        Err(err) => assert!(
            matches!(
                err.kind,
                CollectErrorKind::Warming | CollectErrorKind::CounterReset
            ),
            "unexpected kind {:?}",
            err.kind
        ),
    }
}

#[test]
fn zero_swap_is_handled_without_panic() {
    let raw = read_fixture("zero_swap_proc_meminfo.txt");
    let parsed = parse_meminfo(&raw).expect("parses");
    let swap = compute_swap(&parsed).expect("zero swap parses");
    assert_eq!(swap.total_bytes, 0);
    assert_eq!(swap.used_bytes, 0);
}

#[test]
fn memory_fallback_used_when_memavailable_missing() {
    let raw = read_fixture("missing_mem_available_proc_meminfo.txt");
    let parsed = parse_meminfo(&raw).expect("parses");
    let mem = compute_memory(&parsed).expect("fallback computes");
    assert!(mem.fallback_used);
}

#[test]
fn memory_zero_total_is_parse_error() {
    let parsed = parse_meminfo("MemTotal: 0 kB\nMemAvailable: 0 kB\n").expect("parses");
    let err = compute_memory(&parsed).expect_err("zero total is not a measurement");
    assert_eq!(err.kind, CollectErrorKind::Parse);
}

#[test]
fn memory_clamps_available_above_total() {
    // A transient kernel counter race must not fail the whole host sample:
    // the macOS/Windows/FreeBSD collectors all clamp, so Linux must too.
    let raw = "MemTotal:        1000 kB\nMemAvailable:     2000 kB\n";
    let parsed = parse_meminfo(raw).expect("parses");
    let mem = compute_memory(&parsed).expect("clamped");
    assert_eq!(mem.total_bytes, 1_024_000);
    assert_eq!(mem.used_bytes, 0);
    assert!(!mem.fallback_used);
}

#[test]
fn cpu_hotplug_refreshes_core_count() {
    let mut collector = LinuxCollector::with_source(
        source_from(
            &[
                ("hotplug_2core_proc_stat_a.txt", "/proc/stat"),
                ("container_proc_loadavg.txt", "/proc/loadavg"),
                ("container_proc_meminfo.txt", "/proc/meminfo"),
            ],
            2,
            None,
        ),
        None,
    )
    .expect("collector constructs");
    let _ = collector.sample().expect_err("warming");
    collector
        .source_mut()
        .memory_source_mut()
        .expect("memory source")
        .add_file("/proc/stat", read_fixture("hotplug_4core_proc_stat_b.txt"));
    collector
        .source_mut()
        .memory_source_mut()
        .expect("memory source")
        .set_logical_cores(4);
    let metrics = collector.sample().expect("sample after hotplug succeeds");
    assert_eq!(metrics.logical_cores, 4);
}

#[test]
fn optional_families_absent_preserve_core_sample() {
    let mut mem = MemorySource::new().with_logical_cores(2);
    mem.add_file(Path::new("/proc/stat"), "cpu  100 0 50 8000 30 5 2 1 0 0\n");
    mem.add_file(Path::new("/proc/loadavg"), "0.10 0.20 0.30 1/50 1\n");
    mem.add_file(
        Path::new("/proc/meminfo"),
        "MemTotal:        8000000 kB\nMemAvailable:     4000000 kB\nSwapTotal:              0 kB\nSwapFree:               0 kB\n",
    );
    mem.add_file(Path::new("/proc/sys/kernel/hostname"), "freeze-host\n");
    let mut collector =
        LinuxCollector::with_source(ProcSource::for_memory(mem), None).expect("constructs");
    let _ = collector.sample().expect_err("warming");
    collector
        .source_mut()
        .memory_source_mut()
        .expect("memory source")
        .add_file(Path::new("/proc/stat"), "cpu  150 0 60 8050 50 6 3 1 0 0\n");
    let metrics = collector.sample().expect("core succeeds");
    assert!(metrics.cpu_usage_pct.is_some());
    assert_eq!(metrics.cpu_frequency_hz, None);
    assert_eq!(metrics.disk_io, None);
    assert_eq!(metrics.network, None);
    assert_eq!(metrics.drives, None);
}

/// Missing `SwapTotal` is a malformed read, not zero swap; only an explicit `SwapTotal: 0` is a valid zero sample.
#[test]
fn absent_swap_total_fails_closed_instead_of_reporting_zero_swap() {
    let truncated = parse_meminfo("MemTotal:        8000000 kB\nMemAvailable:     4000000 kB\n")
        .expect("meminfo parses");
    let err = compute_swap(&truncated).expect_err("absent SwapTotal must not fabricate");
    assert_eq!(err.kind, CollectErrorKind::Parse);

    let no_free = parse_meminfo("MemTotal:        8000000 kB\nSwapTotal:        4000000 kB\n")
        .expect("meminfo parses");
    // Absent `SwapFree` beside a present total would fabricate full usage.
    let err = compute_swap(&no_free).expect_err("absent SwapFree must not fabricate 100% usage");
    assert_eq!(err.kind, CollectErrorKind::Parse);

    // A real zero-swap host still yields the legitimate zero sample.
    let genuine_zero = parse_meminfo(
        "MemTotal:        8000000 kB\nSwapTotal:              0 kB\nSwapFree:               0 kB\n",
    )
    .expect("meminfo parses");
    let swap = compute_swap(&genuine_zero).expect("genuine zero swap is valid");
    assert_eq!(swap.used_bytes, 0);
    assert_eq!(swap.total_bytes, 0);

    // And an ordinary populated host is unchanged.
    let populated = parse_meminfo(
        "MemTotal:        8000000 kB\nSwapTotal:        4000000 kB\nSwapFree:        1000000 kB\n",
    )
    .expect("meminfo parses");
    let swap = compute_swap(&populated).expect("populated swap");
    assert_eq!(swap.total_bytes, 4_000_000 * 1024);
    assert_eq!(swap.used_bytes, 3_000_000 * 1024);
}

#[test]
fn over_limit_disk_and_network_names_are_clipped_to_collection_limits() {
    use super::source::{MemorySource, ProcSource};
    use crate::model::CollectionLimits;
    use crate::HostCollector;
    use std::path::Path;
    use std::time::Duration;

    let mut mem = MemorySource::new().with_logical_cores(4);
    mem.add_file(Path::new("/proc/stat"), "cpu  100 0 50 8000 30 5 2 1 0 0\n");
    mem.add_file(Path::new("/proc/loadavg"), "0.10 0.20 0.30 1/50 1\n");
    mem.add_file(
        Path::new("/proc/meminfo"),
        "MemTotal:        8000000 kB\nMemAvailable:     4000000 kB\nSwapTotal:              0 kB\nSwapFree:               0 kB\n",
    );
    mem.add_file(Path::new("/proc/sys/kernel/hostname"), "limit-host\n");
    mem.add_file(
        Path::new("/sys/block/very-long-disk-id/stat"),
        "1 2 10 4 5 6 20 8 9 10 11\n",
    );
    mem.add_file(
        Path::new("/proc/net/dev"),
        "Inter-|   Receive\n face |bytes packets\nvery-long-interface: 100 0 0 0 0 0 0 0 200 0 0 0 0 0 0 0\n",
    );
    let source = ProcSource::for_memory(mem);
    let limits = CollectionLimits {
        max_disk_id_bytes: 8,
        max_disk_name_bytes: 8,
        max_network_id_bytes: 8,
        max_network_name_bytes: 8,
        ..CollectionLimits::gregg_defaults()
    };
    let mut collector =
        LinuxCollector::with_source_and_limits(source, None, limits).expect("collector constructs");
    // Seed cumulative-counter baselines directly in the collector's child test
    // scope so the second sample already has a positive monotonic interval.
    let baseline = std::time::Instant::now()
        .checked_sub(Duration::from_secs(1))
        .expect("baseline instant");
    collector
        .disk_baselines
        .observe("very-long-disk-id", baseline, 0, 0);
    collector
        .network_baselines
        .observe("very-long-interface", baseline, 0, 0);

    let _ = collector.sample().expect_err("first sample warms CPU");
    collector
        .source_mut()
        .memory_source_mut()
        .expect("memory source")
        .add_file(Path::new("/proc/stat"), "cpu  150 0 60 8050 50 6 3 1 0 0\n");
    let sample = collector.sample().expect("second sample publishes rates");
    let disk = sample.disk_io.expect("disk rates");
    assert_eq!(disk.devices.len(), 1);
    assert_eq!(disk.devices[0].id, "very-lon");
    assert_eq!(disk.devices[0].name, "very-lon");
    let network = sample.network.expect("network rates");
    assert_eq!(network.interfaces.len(), 1);
    assert_eq!(network.interfaces[0].id, "very-lon");
    assert_eq!(network.interfaces[0].name, "very-lon");
}

#[test]
fn whitespace_only_display_name_falls_back_to_hostname() {
    let source = source_from(
        &[
            ("ubuntu_x86_64_proc_stat_a.txt", "/proc/stat"),
            ("ubuntu_x86_64_proc_loadavg.txt", "/proc/loadavg"),
            ("ubuntu_x86_64_proc_meminfo.txt", "/proc/meminfo"),
        ],
        8,
        Some("ubuntu_x86_64_os_release.txt"),
    );
    let identity = collect_identity(&source, Some("   \t")).expect("identity");
    assert_eq!(identity.name, identity.hostname);
}

#[test]
fn identity_uses_pretty_name_when_present() {
    let source = source_from(
        &[
            ("ubuntu_x86_64_proc_stat_a.txt", "/proc/stat"),
            ("ubuntu_x86_64_proc_loadavg.txt", "/proc/loadavg"),
            ("ubuntu_x86_64_proc_meminfo.txt", "/proc/meminfo"),
        ],
        8,
        Some("ubuntu_x86_64_os_release.txt"),
    );
    let identity = collect_identity(&source, None).expect("identity");
    assert_eq!(identity.os_name, "Ubuntu 24.04 LTS");
}

#[test]
fn collector_steady_cpufreq_reuses_structure() {
    use super::source::MemorySource;
    use super::source::ProcSource;
    // Pre-populate three stat snapshots and switch `stat_path` between
    // samples so no post-`drive_refresh` fixture mutation is required.
    let mut mem = MemorySource::new().with_logical_cores(4);
    mem.add_file(
        Path::new("/proc/stat_a"),
        "cpu  100 0 50 8000 30 5 2 1 0 0\n",
    );
    mem.add_file(
        Path::new("/proc/stat_b"),
        "cpu  150 0 60 8050 50 6 3 1 0 0\n",
    );
    mem.add_file(
        Path::new("/proc/stat_c"),
        "cpu  200 0 70 8100 70 7 4 1 0 0\n",
    );
    mem.add_file(Path::new("/proc/loadavg"), "0.10 0.20 0.30 1/50 1\n");
    mem.add_file(
        Path::new("/proc/meminfo"),
        "MemTotal:        8000000 kB\nMemAvailable:     4000000 kB\nSwapTotal:              0 kB\nSwapFree:               0 kB\n",
    );
    mem.add_file(Path::new("/proc/sys/kernel/hostname"), "cache-host\n");
    mem.add_file(Path::new("/sys/devices/system/cpu/online"), "0-3\n");
    mem.add_file(
        Path::new("/sys/devices/system/cpu/cpufreq/policy0/related_cpus"),
        "0-1\n",
    );
    mem.add_file(
        Path::new("/sys/devices/system/cpu/cpufreq/policy0/cpuinfo_cur_freq"),
        "2000000\n",
    );
    mem.add_file(
        Path::new("/sys/devices/system/cpu/cpufreq/policy1/related_cpus"),
        "2-3\n",
    );
    mem.add_file(
        Path::new("/sys/devices/system/cpu/cpufreq/policy1/cpuinfo_cur_freq"),
        "1000000\n",
    );
    let probe = mem.clone();
    let source = ProcSource::for_memory(mem).with_stat_path("/proc/stat_a");
    let mut collector = LinuxCollector::with_source(source, None).expect("constructs");
    let _ = collector.sample().expect_err("warming");
    collector
        .source_mut()
        .set_stat_path(Path::new("/proc/stat_b").to_path_buf());
    let first = collector.sample().expect("steady sample");
    assert_eq!(first.cpu_frequency_hz, Some(1_500_000_000));
    let after_first = probe.call_counts();
    let related_first = after_first.reads_containing("related_cpus");
    collector
        .source_mut()
        .set_stat_path(Path::new("/proc/stat_c").to_path_buf());
    let second = collector.sample().expect("second steady sample");
    assert_eq!(second.cpu_frequency_hz, first.cpu_frequency_hz);
    let after_second = probe.call_counts();
    assert_eq!(
        after_second.reads_containing("related_cpus"),
        related_first,
        "collector steady state must reuse CPUFreq structure"
    );
}
