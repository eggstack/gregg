#!/usr/bin/env python3
"""Deterministic tests for the sustained mixed-fleet runner.

Every test drives a production function or the runner's real main()/workload
path; there are no local reimplementations of runner validation predicates.
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
RUNNER = ROOT / "scripts" / "run-mixed-fleet-sustained.py"

# Import the runner module.
import importlib.util

spec = importlib.util.spec_from_file_location("runner", str(RUNNER))
runner_mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(runner_mod)


class CargoArtifactOutputTests(unittest.TestCase):
    def test_selects_gregg_library_test_harness(self) -> None:
        messages = [
            {
                "reason": "compiler-artifact",
                "target": {"name": "gregg", "kind": ["lib"]},
                "profile": {"test": False},
                "executable": None,
            },
            {
                "reason": "compiler-artifact",
                "target": {"name": "gregg", "kind": ["bin"]},
                "profile": {"test": True},
                "executable": "/tmp/gregg-bin-test",
            },
            {
                "reason": "compiler-artifact",
                "target": {"name": "gregg", "kind": ["lib"]},
                "profile": {"test": True},
                "executable": "/tmp/gregg-lib-test",
            },
        ]
        output = "Compiling gregg\n" + "\n".join(
            json.dumps(message) for message in messages
        )
        self.assertEqual(
            runner_mod._test_binary_from_cargo_output(output),
            Path("/tmp/gregg-lib-test"),
        )

    def test_returns_none_without_a_library_test_harness(self) -> None:
        output = json.dumps(
            {
                "reason": "compiler-artifact",
                "target": {"name": "gregg", "kind": ["bin"]},
                "profile": {"test": True},
                "executable": "/tmp/gregg-bin-test",
            },
        )
        self.assertIsNone(runner_mod._test_binary_from_cargo_output(output))


class ProcessStatusTests(unittest.TestCase):
    """Tests for the production /proc status parser and sampler."""

    def test_returns_none_for_missing_pid(self) -> None:
        result = runner_mod.sample_proc_status(999999)
        self.assertIsNone(result)

    @unittest.skipUnless(
        sys.platform.startswith("linux"), "process sampling uses Linux /proc"
    )
    def test_parses_live_status_fields(self) -> None:
        result = runner_mod.sample_proc_status(os.getpid())
        self.assertIsNotNone(result)
        assert result is not None
        self.assertTrue(result["process_alive"])
        self.assertGreater(result["rss_bytes"], 0)
        self.assertGreater(result["virtual_bytes"], 0)
        self.assertGreaterEqual(result["thread_count"], 1)

    def test_parses_synthetic_status_text(self) -> None:
        status = (
            "Name:\tworkload\n"
            "State:\tS (sleeping)\n"
            "VmSize:\t  204800 kB\n"
            "VmRSS:\t   10240 kB\n"
            "Threads:\t8\n"
        )
        info = runner_mod.parse_proc_status(status)
        self.assertTrue(info["process_alive"])
        self.assertEqual(info["rss_bytes"], 10240 * 1024)
        self.assertEqual(info["virtual_bytes"], 204800 * 1024)
        self.assertEqual(info["thread_count"], 8)

    def test_zombie_status_is_not_a_live_sample(self) -> None:
        # An unreaped zombie has State: Z and no VmRSS/VmSize mappings.
        zombie = "Name:\tworkload\nState:\tZ (zombie)\nThreads:\t1\n"
        info = runner_mod.parse_proc_status(zombie)
        self.assertFalse(info["process_alive"])
        self.assertEqual(info["rss_bytes"], 0)
        self.assertEqual(info["virtual_bytes"], 0)

    def test_status_missing_memory_fields_is_not_live(self) -> None:
        info = runner_mod.parse_proc_status(
            "Name:\tworkload\nState:\tS (sleeping)\nThreads:\t2\n"
        )
        self.assertFalse(info["process_alive"])


class MonotonicNsTests(unittest.TestCase):
    def test_returns_increasing_values(self) -> None:
        t1 = runner_mod.monotonic_ns()
        t2 = runner_mod.monotonic_ns()
        self.assertGreaterEqual(t2, t1)


class SummaryTextTests(unittest.TestCase):
    """The runner's summary parsing helper rejects malformed/empty files."""

    def test_parses_object_text(self) -> None:
        parsed = runner_mod.parse_summary_text('{"a": 1}')
        self.assertEqual(parsed, {"a": 1})

    def test_rejects_malformed_json(self) -> None:
        with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
            runner_mod.parse_summary_text("not-json")
        self.assertIn("cannot parse sustained summary", str(ctx.exception))

    def test_rejects_empty_text(self) -> None:
        with self.assertRaises(runner_mod.SustainedEvidenceError):
            runner_mod.parse_summary_text("")

    def test_rejects_non_object_json(self) -> None:
        with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
            runner_mod.parse_summary_text("[1, 2]")
        self.assertIn("JSON object", str(ctx.exception))


class ExitCodeTests(unittest.TestCase):
    """The runner's production exit-code gate rejects nonzero exits."""

    def test_zero_exit_passes(self) -> None:
        runner_mod.validate_exit_code(0)

    def test_nonzero_exit_raises(self) -> None:
        for code in (-1, 1, 101):
            with self.subTest(code=code):
                with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
                    runner_mod.validate_exit_code(code)
                self.assertIn(str(code), str(ctx.exception))


class ChildTimeoutTests(unittest.TestCase):
    """Bounded cleanup deadline enforcement in the production waiter."""

    def test_fast_child_returns_its_exit_code(self) -> None:
        import subprocess

        proc = subprocess.Popen([sys.executable, "-c", "raise SystemExit(3)"])
        self.assertEqual(runner_mod.wait_for_process_exit(proc, 5.0), 3)

    def test_slow_child_is_killed_after_deadline(self) -> None:
        import subprocess

        proc = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(300)"])
        try:
            with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
                runner_mod.wait_for_process_exit(proc, 0.1)
            self.assertIn("cleanup deadline", str(ctx.exception))
            self.assertIsNotNone(proc.poll())
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()


class SummaryValidationTests(unittest.TestCase):
    """Drive the production summary validator with synthetic summaries."""

    REQUIRED_FIELDS = [
        "requested_duration_secs",
        "observed_duration_secs",
        "endpoint_count",
        "completed_generations",
        "first_generation",
        "last_generation",
        "configured_max_concurrent_polls",
        "observed_max_concurrent_polls",
        "online_results",
        "offline_results",
        "observed_transitions",
        "clean_shutdown",
        "panic_or_join_failure",
    ]

    def valid_summary(self) -> dict[str, object]:
        return {
            "requested_duration_secs": 30,
            "observed_duration_secs": 32.5,
            "endpoint_count": 10,
            "completed_generations": 14,
            "first_generation": 1,
            "last_generation": 14,
            "configured_max_concurrent_polls": 4,
            "observed_max_concurrent_polls": 2,
            "online_results": 80,
            "offline_results": 60,
            "observed_transitions": ["ep-3:offline->online"],
            "clean_shutdown": True,
            "panic_or_join_failure": None,
        }

    def validate(self, summary: object, **overrides: object) -> dict:
        kwargs: dict[str, object] = {
            "requested_secs": 30.0,
            "configured_endpoint_count": 10,
            "configured_max_concurrent_polls": 4,
            "externally_observed_secs": 30.0,
        }
        kwargs.update(overrides)
        return runner_mod.validate_sustained_summary(summary, **kwargs)

    def test_valid_summary_passes_and_preserves_metadata(self) -> None:
        result = self.validate(self.valid_summary())
        self.assertEqual(result["endpoint_count"], 10)
        self.assertEqual(result["requested_duration_secs"], 30)
        self.assertEqual(result["observed_duration_secs"], 32.5)
        self.assertEqual(result["completed_generations"], 14)

    def test_every_required_field_is_enforced(self) -> None:
        for field in self.REQUIRED_FIELDS:
            with self.subTest(field=field):
                summary = self.valid_summary()
                del summary[field]
                with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
                    self.validate(summary)
                self.assertIn(field, str(ctx.exception))

    def test_empty_summary_all_fields_missing(self) -> None:
        with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
            self.validate({})
        message = str(ctx.exception)
        for field in self.REQUIRED_FIELDS:
            self.assertIn(field, message)

    def test_rejects_numeric_strings_and_bool_integers(self) -> None:
        for field, value in (("online_results", "80"), ("completed_generations", True)):
            with self.subTest(field=field):
                summary = self.valid_summary()
                summary[field] = value
                with self.assertRaises(runner_mod.SustainedEvidenceError):
                    self.validate(summary)

    def test_rejects_duration_mismatches(self) -> None:
        summary = self.valid_summary()
        summary["requested_duration_secs"] = 20
        with self.assertRaises(runner_mod.SustainedEvidenceError):
            self.validate(summary)
        summary = self.valid_summary()
        summary["observed_duration_secs"] = 25
        with self.assertRaises(runner_mod.SustainedEvidenceError):
            self.validate(summary)
        with self.assertRaises(runner_mod.SustainedEvidenceError):
            self.validate(self.valid_summary(), externally_observed_secs=25.0)

    def test_rejects_endpoint_and_concurrency_mismatch(self) -> None:
        cases = [
            ("endpoint_count", 9, "endpoint_count"),
            ("endpoint_count", 9, "configured workload"),
            ("configured_max_concurrent_polls", 8, "configured concurrency"),
            ("observed_max_concurrent_polls", 0, "observed concurrency"),
            ("observed_max_concurrent_polls", 5, "observed concurrency"),
        ]
        for field, value, expected in cases:
            with self.subTest(field=field, value=value):
                summary = self.valid_summary()
                summary[field] = value
                with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
                    self.validate(summary)
                self.assertIn(expected, str(ctx.exception))

    def test_rejects_insufficient_or_incomplete_generations(self) -> None:
        cases = [
            {"completed_generations": 0, "first_generation": 0, "last_generation": 0},
            {"completed_generations": 1, "first_generation": 1, "last_generation": 1},
            {"completed_generations": 14, "first_generation": 1, "last_generation": 12},
        ]
        for overrides in cases:
            with self.subTest(overrides=overrides):
                summary = self.valid_summary()
                summary.update(overrides)
                with self.assertRaises(runner_mod.SustainedEvidenceError):
                    self.validate(summary)

    def test_rejects_missing_transitions_or_results(self) -> None:
        for field, value in (
            ("observed_transitions", []),
            ("observed_transitions", ""),
            ("online_results", 0),
            ("offline_results", 0),
        ):
            with self.subTest(field=field):
                summary = self.valid_summary()
                summary[field] = value
                with self.assertRaises(runner_mod.SustainedEvidenceError):
                    self.validate(summary)

    def test_panic_or_join_failure_and_unclean_shutdown_are_rejected(self) -> None:
        cases = [
            ("panic_or_join_failure", "worker panicked", "panic_or_join_failure"),
            ("panic_or_join_failure", {"task": "cron"}, "panic_or_join_failure"),
            ("clean_shutdown", False, "clean_shutdown"),
        ]
        for field, value, expected in cases:
            with self.subTest(field=field, value=value):
                summary = self.valid_summary()
                summary[field] = value
                with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
                    self.validate(summary)
                self.assertIn(expected, str(ctx.exception))


class SamplingScheduleValidationTests(unittest.TestCase):
    """Bounds for the sustained resource-sampling schedule."""

    def _sample(self, index: int, seconds: float) -> dict:
        return {
            "sample_index": index,
            "monotonic_ns": int(seconds * 1e9),
            "pid": 42,
            "rss_bytes": 10_000_000,
            "virtual_bytes": 100_000_000,
            "thread_count": 7,
            "process_alive": True,
        }

    def test_minimum_samples_follow_the_achievable_schedule(self) -> None:
        self.assertEqual(runner_mod.minimum_resource_samples(30.0, 5.0), 5)
        self.assertEqual(runner_mod.minimum_resource_samples(10.0, 4.0), 2)
        self.assertEqual(runner_mod.minimum_resource_samples(10.0, 5.0), 1)
        self.assertEqual(runner_mod.minimum_resource_samples(10.0, 10.0), 1)
        self.assertEqual(runner_mod.minimum_resource_samples(0.4, 5.0), 1)

    def test_schedule_validation_accepts_covering_pairs(self) -> None:
        runner_mod.validate_sampling_schedule(30.0, 5.0)
        runner_mod.validate_sampling_schedule(10.0, 4.0)
        runner_mod.validate_sampling_schedule(10.0, 2.5)

    def test_schedule_validation_rejects_impossible_pairs(self) -> None:
        for requested, interval in ((10.0, 10.0), (10.0, 5.0), (3.0, 1.5)):
            with self.subTest(requested=requested, interval=interval):
                with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
                    runner_mod.validate_sampling_schedule(requested, interval)
                self.assertIn("sample interval", str(ctx.exception))

    def test_schedule_validation_rejects_non_finite_values(self) -> None:
        cases = (
            (float("nan"), 5.0, "requested duration must be finite"),
            (float("inf"), 5.0, "requested duration must be finite"),
            (float("-inf"), 5.0, "requested duration must be finite"),
            (30.0, float("nan"), "sample interval must be finite"),
            (30.0, float("inf"), "sample interval must be finite"),
            (30.0, float("-inf"), "sample interval must be finite"),
        )
        for requested, interval, expected in cases:
            with self.subTest(requested=requested, interval=interval):
                with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
                    runner_mod.validate_sampling_schedule(requested, interval)
                self.assertIn(expected, str(ctx.exception))

    def test_main_rejects_incompatible_duration_interval_before_running(self) -> None:
        import io
        from contextlib import redirect_stderr

        stderr = io.StringIO()
        with patch(
            "sys.argv",
            ["runner", "--duration-seconds", "10", "--sample-interval-seconds", "10"],
        ):
            with patch.object(runner_mod, "run_sustained", side_effect=AssertionError("should not run")) as run:
                with redirect_stderr(stderr):
                    result = runner_mod.main()
        self.assertEqual(result, 1)
        self.assertIn("sample interval", stderr.getvalue())
        run.assert_not_called()

    def test_main_rejects_non_finite_sample_interval_before_running(self) -> None:
        import io
        from contextlib import redirect_stderr

        for value in ("nan", "inf"):
            with self.subTest(value=value):
                stderr = io.StringIO()
                with patch(
                    "sys.argv",
                    [
                        "runner",
                        "--duration-seconds",
                        "30",
                        "--sample-interval-seconds",
                        value,
                    ],
                ):
                    with patch.object(
                        runner_mod,
                        "run_sustained",
                        side_effect=AssertionError("should not run"),
                    ) as run:
                        with redirect_stderr(stderr):
                            result = runner_mod.main()
                self.assertEqual(result, 1)
                self.assertIn("FATAL: sample interval must be finite", stderr.getvalue())
                self.assertNotIn("Traceback", stderr.getvalue())
                run.assert_not_called()

    def test_validate_resource_samples_accepts_achievable_ten_second_run(self) -> None:
        samples = [self._sample(0, 0.5), self._sample(1, 4.5), self._sample(2, 8.5)]
        self.assertEqual(
            len(
                runner_mod.validate_resource_samples(
                    samples,
                    pid=42,
                    workload_started_ns=0,
                    workload_completed_ns=10_000_000_000,
                    requested_secs=10.0,
                    sample_interval_secs=4.0,
                )
            ),
            3,
        )

    def test_validate_resource_samples_rejects_missing_sampler(self) -> None:
        with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
            runner_mod.validate_resource_samples(
                [],
                pid=42,
                workload_started_ns=0,
                workload_completed_ns=10_000_000_000,
                requested_secs=10.0,
                sample_interval_secs=10.0,
            )
        self.assertIn("need at least 1", str(ctx.exception))

    def test_validate_resource_samples_catches_one_missed_wakeup(self) -> None:
        missed = [self._sample(0, 0.5), self._sample(1, 5.5), self._sample(2, 10.5)]
        with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
            runner_mod.validate_resource_samples(
                missed,
                pid=42,
                workload_started_ns=0,
                workload_completed_ns=30_000_000_000,
                requested_secs=30.0,
                sample_interval_secs=5.0,
            )
        self.assertIn("only 3 resource samples, need at least 5", str(ctx.exception))
        tolerated = [
            self._sample(0, 0.5),
            self._sample(1, 5.5),
            self._sample(2, 10.5),
            self._sample(3, 15.5),
            self._sample(4, 25.5),
        ]
        self.assertEqual(
            len(
                runner_mod.validate_resource_samples(
                    tolerated,
                    pid=42,
                    workload_started_ns=0,
                    workload_completed_ns=30_000_000_000,
                    requested_secs=30.0,
                    sample_interval_secs=5.0,
                )
            ),
            5,
        )

    def test_ten_second_ten_second_single_sample_fails_coverage(self) -> None:
        with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
            runner_mod.validate_resource_samples(
                [self._sample(0, 0.5)],
                pid=42,
                workload_started_ns=0,
                workload_completed_ns=10_000_000_000,
                requested_secs=10.0,
                sample_interval_secs=10.0,
            )
        self.assertIn("80%", str(ctx.exception))


class ResourceSampleValidationTests(unittest.TestCase):
    """Drive the production resource-sample validator with malformed data."""

    def _valid_sample(self, index: int = 0, pid: int = 42) -> dict:
        return {
            "sample_index": index,
            "monotonic_ns": 500_000_000 + 1_000_000_000 * index,
            "pid": pid,
            "rss_bytes": 10_000_000,
            "virtual_bytes": 100_000_000,
            "thread_count": 7,
            "process_alive": True,
        }

    def validate(self, samples: object, **overrides: object) -> list[dict]:
        kwargs: dict[str, object] = {
            "pid": 42,
            "workload_started_ns": 0,
            "workload_completed_ns": 10_000_000_000,
            "requested_secs": 3.0,
            "sample_interval_secs": 4.0,
        }
        kwargs.update(overrides)
        return runner_mod.validate_resource_samples(samples, **kwargs)

    def test_valid_samples_pass_all_checks(self) -> None:
        samples = [self._valid_sample(i) for i in range(3)]
        self.assertEqual(len(self.validate(samples)), 3)

    def test_empty_samples_fail_min_count(self) -> None:
        with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
            self.validate([])
        self.assertIn("need at least", str(ctx.exception))

    def test_single_sample_for_30s_fails_min_count(self) -> None:
        with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
            self.validate(
                [self._valid_sample(0)],
                workload_completed_ns=30_000_000_000,
                requested_secs=30.0,
                sample_interval_secs=5.0,
            )
        self.assertIn("need at least 5", str(ctx.exception))

    def test_zero_rss_rejected(self) -> None:
        samples = [self._valid_sample(i) for i in range(3)]
        samples[1]["rss_bytes"] = 0
        with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
            self.validate(samples)
        self.assertIn("non-positive metric", str(ctx.exception))

    def test_dead_process_rejected(self) -> None:
        samples = [self._valid_sample(i) for i in range(3)]
        samples[2]["process_alive"] = False
        with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
            self.validate(samples)
        self.assertIn("process_alive", str(ctx.exception))

    def test_nonmonotonic_timestamps_rejected(self) -> None:
        samples = [self._valid_sample(i) for i in range(3)]
        samples[2]["monotonic_ns"] = samples[0]["monotonic_ns"]
        with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
            self.validate(samples)
        self.assertIn("strictly increasing", str(ctx.exception))

    def test_multiple_pids_rejected(self) -> None:
        samples = [self._valid_sample(i) for i in range(3)]
        samples[2]["pid"] = 99
        with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
            self.validate(samples)
        self.assertIn("more than one PID", str(ctx.exception))

    def test_last_sample_too_early_rejected(self) -> None:
        # Five samples satisfy the count minimum but end at 20.5s (<80% of 30s).
        samples = [
            self._valid_sample(0),
            {**self._valid_sample(1), "monotonic_ns": 5_500_000_000},
            {**self._valid_sample(2), "monotonic_ns": 10_500_000_000},
            {**self._valid_sample(3), "monotonic_ns": 15_500_000_000},
            {**self._valid_sample(4), "monotonic_ns": 20_500_000_000},
        ]
        with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
            self.validate(
                samples,
                workload_started_ns=0,
                workload_completed_ns=30_000_000_000,
                requested_secs=30.0,
                sample_interval_secs=5.0,
            )
        self.assertIn("80%", str(ctx.exception))

    def test_last_sample_after_80_percent_passes(self) -> None:
        # Five spaced samples ending at 25.5s cover >80% of a 30s run.
        samples = [
            self._valid_sample(0),
            {**self._valid_sample(1), "monotonic_ns": 5_500_000_000},
            {**self._valid_sample(2), "monotonic_ns": 10_500_000_000},
            {**self._valid_sample(3), "monotonic_ns": 15_500_000_000},
            {**self._valid_sample(4), "monotonic_ns": 25_500_000_000},
        ]
        self.assertEqual(
            len(
                self.validate(
                    samples,
                    workload_started_ns=0,
                    workload_completed_ns=30_000_000_000,
                    requested_secs=30.0,
                    sample_interval_secs=5.0,
                )
            ),
            5,
        )

    def test_malformed_records_rejected(self) -> None:
        with self.assertRaises(runner_mod.SustainedEvidenceError):
            self.validate([{"sample_index": 0, "pid": 42, "monotonic_ns": 1}])
        samples = [self._valid_sample(i) for i in range(3)]
        samples[1]["sample_index"] = 7
        with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
            self.validate(samples)
        self.assertIn("sample_index", str(ctx.exception))
        samples = [self._valid_sample(i) for i in range(3)]
        samples[0]["monotonic_ns"] = 0
        with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
            self.validate(samples)
        self.assertIn("outside workload lifetime", str(ctx.exception))


class EarlyExitDetectionTests(unittest.TestCase):
    """External-duration validation and the real runner smoke path."""

    def test_external_duration_too_short_rejected(self) -> None:
        summary = {
            "requested_duration_secs": 30,
            "observed_duration_secs": 32.5,
            "endpoint_count": 10,
            "completed_generations": 14,
            "first_generation": 1,
            "last_generation": 14,
            "configured_max_concurrent_polls": 4,
            "observed_max_concurrent_polls": 2,
            "online_results": 80,
            "offline_results": 60,
            "observed_transitions": ["ep-3:offline->online"],
            "clean_shutdown": True,
            "panic_or_join_failure": None,
        }
        with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
            runner_mod.validate_sustained_summary(
                summary,
                requested_secs=30.0,
                configured_endpoint_count=10,
                configured_max_concurrent_polls=4,
                externally_observed_secs=15.0,
            )
        self.assertIn("externally observed duration", str(ctx.exception))

    @unittest.skipUnless(
        sys.platform.startswith("linux"), "runner samples Linux /proc"
    )
    def test_real_runner_smoke_reaches_success_path(self) -> None:
        import subprocess

        # The runner locates its workload by running `cargo test --no-run`, so
        # this budget covers a Cargo build the test does not control. On a warm
        # cache it finishes in a few seconds; on a cold one it has to compile the
        # whole test profile. A timeout here reports a build problem as a
        # workload failure, so it is scaled to the build rather than to the
        # 2-second workload.
        build_timeout = int(
            os.environ.get("GREGG_TEST_BUILD_TIMEOUT_SECONDS", "1800"),
        )
        with tempfile.TemporaryDirectory() as raw:
            result = subprocess.run(
                ["python3", str(RUNNER), "--duration-seconds", "2",
                 "--sample-interval-seconds", "0.25", "--evidence-dir", raw],
                cwd=ROOT, capture_output=True, text=True, timeout=build_timeout,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            summary = json.loads((Path(raw) / "sustained-summary.json").read_text())
            self.assertTrue(summary["clean_shutdown"])


class RunnerMainIntegrationTests(unittest.TestCase):
    """Integration tests that invoke the runner's main() with various args."""

    def test_main_rejects_negative_duration(self) -> None:
        with patch("sys.argv", ["runner", "--duration-seconds", "-5"]):
            self.assertEqual(runner_mod.main(), 1)

    def test_main_rejects_zero_duration(self) -> None:
        with patch("sys.argv", ["runner", "--duration-seconds", "0"]):
            self.assertEqual(runner_mod.main(), 1)

    def test_main_rejects_negative_interval(self) -> None:
        with patch(
            "sys.argv",
            ["runner", "--duration-seconds", "1", "--sample-interval-seconds", "-1"],
        ):
            self.assertEqual(runner_mod.main(), 1)

    def test_main_rejects_zero_interval(self) -> None:
        with patch(
            "sys.argv",
            ["runner", "--duration-seconds", "1", "--sample-interval-seconds", "0"],
        ):
            self.assertEqual(runner_mod.main(), 1)

    def test_main_rejects_invalid_profile(self) -> None:
        with patch(
            "sys.argv",
            ["runner", "--duration-seconds", "1", "--profile", "invalid"],
        ):
            with self.assertRaises(SystemExit):
                runner_mod.main()


if __name__ == "__main__":
    unittest.main()
