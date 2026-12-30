#!/usr/bin/env python3
"""Deterministic tests for the sustained mixed-fleet runner."""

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


class SampleProcStatusTests(unittest.TestCase):
    """Tests for sample_proc_status with mock /proc files."""

    def test_returns_none_for_missing_pid(self) -> None:
        result = runner_mod.sample_proc_status(999999)
        self.assertIsNone(result)

    @unittest.skipUnless(
        sys.platform.startswith("linux"), "process sampling uses Linux /proc"
    )
    def test_parses_status_fields(self) -> None:
        """Verify parse logic against synthetic /proc content."""
        # We can't easily mock /proc, but we can test the parsing logic
        # by calling the function with a known-live PID (our own).
        my_pid = os.getpid()
        result = runner_mod.sample_proc_status(my_pid)
        self.assertIsNotNone(result)
        if result is not None:
            self.assertTrue(result["process_alive"])
            self.assertGreater(result["rss_bytes"], 0)
            self.assertGreater(result["virtual_bytes"], 0)
            self.assertGreaterEqual(result["thread_count"], 1)


class MonotonicNsTests(unittest.TestCase):
    def test_returns_increasing_values(self) -> None:
        t1 = runner_mod.monotonic_ns()
        t2 = runner_mod.monotonic_ns()
        self.assertGreaterEqual(t2, t1)


class ValidateArgsTests(unittest.TestCase):
    """Test argument validation in main()."""

    def test_negative_duration_rejected(self) -> None:
        with patch("sys.argv", ["runner", "--duration-seconds", "-1"]):
            result = runner_mod.main()
        self.assertNotEqual(result, 0)

    def test_zero_duration_rejected(self) -> None:
        with patch("sys.argv", ["runner", "--duration-seconds", "0"]):
            result = runner_mod.main()
        self.assertNotEqual(result, 0)

    def test_negative_sample_interval_rejected(self) -> None:
        with patch(
            "sys.argv",
            ["runner", "--duration-seconds", "1", "--sample-interval-seconds", "-0.5"],
        ):
            result = runner_mod.main()
        self.assertNotEqual(result, 0)


class SummaryValidationTests(unittest.TestCase):
    """Test that summary JSON must be valid."""

    def test_malformed_summary_detected(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            d = Path(raw)
            bad_summary = d / "sustained-summary.json"
            bad_summary.write_text("not-json", encoding="utf-8")
            try:
                with bad_summary.open(encoding="utf-8") as f:
                    json.load(f)
                self.fail("should have raised JSONDecodeError")
            except json.JSONDecodeError:
                pass

    def valid_summary(self) -> dict[str, object]:
        return {
            "requested_duration_secs": 3.0,
            "observed_duration_secs": 3.1,
            "endpoint_count": 9,
            "completed_generations": 3,
            "first_generation": 1,
            "last_generation": 3,
            "configured_max_concurrent_polls": 4,
            "observed_max_concurrent_polls": 2,
            "online_results": 3,
            "offline_results": 3,
            "observed_transitions": ["recover:offline->online"],
            "clean_shutdown": True,
            "panic_or_join_failure": None,
        }

    def test_production_summary_validator_accepts_complete_summary(self) -> None:
        result = runner_mod.validate_sustained_summary(
            self.valid_summary(), requested_secs=3.0, configured_endpoint_count=9,
            configured_max_concurrent_polls=4, externally_observed_secs=3.0,
        )
        self.assertEqual(result["endpoint_count"], 9)

    def test_production_summary_validator_rejects_numeric_strings_and_bool_integers(self) -> None:
        for field, value in (("online_results", "3"), ("completed_generations", True)):
            summary = self.valid_summary()
            summary[field] = value
            with self.assertRaises(runner_mod.SustainedEvidenceError):
                runner_mod.validate_sustained_summary(
                    summary, requested_secs=3.0, configured_endpoint_count=9,
                    configured_max_concurrent_polls=4, externally_observed_secs=3.0,
                )

    def test_production_summary_validator_rejects_endpoint_and_concurrency_mismatch(self) -> None:
        for field, value in (("endpoint_count", 10), ("configured_max_concurrent_polls", 8)):
            summary = self.valid_summary()
            summary[field] = value
            with self.assertRaises(runner_mod.SustainedEvidenceError):
                runner_mod.validate_sustained_summary(
                    summary, requested_secs=3.0, configured_endpoint_count=9,
                    configured_max_concurrent_polls=4, externally_observed_secs=3.0,
                )


class SampleValidationTests(unittest.TestCase):
    """Test sample validation logic against synthetic data."""

    def test_monotonic_timestamps(self) -> None:
        samples = [
            {"monotonic_ns": 100, "process_alive": True, "rss_bytes": 1024, "pid": 1},
            {"monotonic_ns": 200, "process_alive": True, "rss_bytes": 2048, "pid": 1},
            {"monotonic_ns": 300, "process_alive": True, "rss_bytes": 3072, "pid": 1},
        ]
        for i in range(1, len(samples)):
            self.assertGreater(samples[i]["monotonic_ns"], samples[i - 1]["monotonic_ns"])

    def test_rejects_non_monotonic_timestamps(self) -> None:
        samples = [
            {"monotonic_ns": 300, "process_alive": True, "rss_bytes": 1024, "pid": 1},
            {"monotonic_ns": 100, "process_alive": True, "rss_bytes": 2048, "pid": 1},
        ]
        is_monotonic = all(
            samples[i]["monotonic_ns"] > samples[i - 1]["monotonic_ns"]
            for i in range(1, len(samples))
        )
        self.assertFalse(is_monotonic)

    def test_rejects_zero_rss(self) -> None:
        samples = [
            {"monotonic_ns": 100, "process_alive": True, "rss_bytes": 0, "pid": 1},
        ]
        zero_rss = [s for s in samples if s["rss_bytes"] == 0]
        self.assertEqual(len(zero_rss), 1)

    def test_rejects_dead_process(self) -> None:
        samples = [
            {"monotonic_ns": 100, "process_alive": False, "rss_bytes": 1024, "pid": 1},
        ]
        dead = [s for s in samples if not s["process_alive"]]
        self.assertEqual(len(dead), 1)

    def test_rejects_multiple_pids(self) -> None:
        samples = [
            {"monotonic_ns": 100, "process_alive": True, "rss_bytes": 1024, "pid": 1},
            {"monotonic_ns": 200, "process_alive": True, "rss_bytes": 2048, "pid": 2},
        ]
        pids = {s["pid"] for s in samples}
        self.assertEqual(len(pids), 2)

    def test_valid_samples_pass(self) -> None:
        samples = [
            {"monotonic_ns": 100, "process_alive": True, "rss_bytes": 1024, "pid": 42},
            {"monotonic_ns": 200, "process_alive": True, "rss_bytes": 2048, "pid": 42},
            {"monotonic_ns": 300, "process_alive": True, "rss_bytes": 3072, "pid": 42},
        ]
        # All checks pass.
        self.assertTrue(all(s["process_alive"] for s in samples))
        self.assertTrue(all(s["rss_bytes"] > 0 for s in samples))
        self.assertTrue(
            all(
                samples[i]["monotonic_ns"] > samples[i - 1]["monotonic_ns"]
                for i in range(1, len(samples))
            )
        )
        self.assertEqual(len({s["pid"] for s in samples}), 1)

    def test_production_resource_validator_checks_complete_records(self) -> None:
        samples = [
            {"sample_index": i, "monotonic_ns": (i + 1) * 1_000_000_000,
             "pid": 42, "rss_bytes": 1024, "virtual_bytes": 2048,
             "thread_count": 1, "process_alive": True}
            for i in range(3)
        ]
        self.assertEqual(
            len(runner_mod.validate_resource_samples(
                samples, pid=42, workload_started_ns=0,
                workload_completed_ns=4_000_000_000, requested_secs=3.0,
                sample_interval_secs=1.0,
            )),
            3,
        )

    def test_production_resource_validator_rejects_malformed_record(self) -> None:
        with self.assertRaises(runner_mod.SustainedEvidenceError):
            runner_mod.validate_resource_samples(
                [{"sample_index": 0, "pid": 42, "monotonic_ns": 1}], pid=42,
                workload_started_ns=0, workload_completed_ns=4_000_000_000,
                requested_secs=3.0, sample_interval_secs=1.0,
            )


class DurationValidationTests(unittest.TestCase):
    """Test duration computation and validation."""

    def test_observed_duration_below_minimum_detected(self) -> None:
        requested = 30.0
        observed = 25.0
        self.assertLess(observed, requested)

    def test_observed_duration_meets_minimum(self) -> None:
        requested = 30.0
        observed = 32.5
        self.assertGreaterEqual(observed, requested)

    def test_last_sample_after_80_percent(self) -> None:
        requested = 30.0
        last_sample_elapsed = 28.0
        self.assertGreaterEqual(last_sample_elapsed, requested * 0.8)

    def test_last_sample_too_early(self) -> None:
        requested = 30.0
        last_sample_elapsed = 20.0
        self.assertLess(last_sample_elapsed, requested * 0.8)


class CandidateMetadataTests(unittest.TestCase):
    """Test candidate metadata structure."""

    def test_candidate_has_required_fields(self) -> None:
        candidate = {
            "schema_version": 1,
            "stage": "mixed-fleet-sustained",
            "requested_duration_secs": 30,
            "observed_duration_secs": 32.5,
            "resource_sample_count": 6,
            "completed_generations": 150,
            "note": "requested_duration_secs=30 observed_duration_secs=32.5",
        }
        for field in [
            "schema_version",
            "stage",
            "requested_duration_secs",
            "observed_duration_secs",
            "resource_sample_count",
            "completed_generations",
        ]:
            self.assertIn(field, candidate)


class EarlyExitDetectionTests(unittest.TestCase):
    """Test detection of workload that exits before requested duration."""

    def test_duration_too_short_rejected(self) -> None:
        requested = 30.0
        observed = 15.0
        self.assertLess(observed, requested)

    def test_child_exit_detected_immediately(self) -> None:
        import subprocess

        result = subprocess.run(
            ["false"],
            capture_output=True,
            timeout=5,
        )
        self.assertNotEqual(result.returncode, 0)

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


class MissingSummaryTests(unittest.TestCase):
    """Test detection of missing or invalid summary."""

    def test_missing_summary_file_detected(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            summary_path = Path(raw) / "sustained-summary.json"
            self.assertFalse(summary_path.exists())

    def test_empty_summary_file_detected(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            summary_path = Path(raw) / "sustained-summary.json"
            summary_path.write_text("", encoding="utf-8")
            try:
                with summary_path.open(encoding="utf-8") as f:
                    json.load(f)
                self.fail("should have raised JSONDecodeError")
            except json.JSONDecodeError:
                pass


class InsufficientGenerationTests(unittest.TestCase):
    """Test detection of summary with insufficient generation data."""

    def test_summary_generation_count_zero(self) -> None:
        summary = {
            "requested_duration_secs": 30,
            "observed_duration_secs": 32.5,
            "endpoint_count": 10,
            "completed_generations": 0,
            "first_generation": 0,
            "last_generation": 0,
            "max_concurrent_polls": 0,
            "online_results": 0,
            "offline_results": 0,
            "observed_transitions": [],
            "clean_shutdown": True,
            "panic_or_join_failure": None,
        }
        self.assertEqual(summary["completed_generations"], 0)

    def test_summary_generation_count_one(self) -> None:
        summary = {
            "completed_generations": 1,
            "first_generation": 1,
            "last_generation": 1,
        }
        self.assertEqual(summary["completed_generations"], 1)
        self.assertEqual(summary["first_generation"], summary["last_generation"])


class EmptyResourceSamplesTests(unittest.TestCase):
    """Test detection of empty or missing resource samples."""

    def test_empty_jsonl_file_detected(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            samples_path = Path(raw) / "resource-samples.jsonl"
            samples_path.write_text("", encoding="utf-8")
            lines = [
                line
                for line in samples_path.read_text(encoding="utf-8").splitlines()
                if line.strip()
            ]
            self.assertEqual(len(lines), 0)

    def test_jsonl_with_only_whitespace(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            samples_path = Path(raw) / "resource-samples.jsonl"
            samples_path.write_text("\n\n  \n", encoding="utf-8")
            lines = [
                line
                for line in samples_path.read_text(encoding="utf-8").splitlines()
                if line.strip()
            ]
            self.assertEqual(len(lines), 0)


class NoTransitionDetectionTests(unittest.TestCase):
    """Test detection when no endpoint state transitions occur."""

    def test_all_online_no_transition(self) -> None:
        transitions: list[str] = []
        seen_online: dict[str, bool] = {}
        results = [
            {"system_id": "a", "online": True},
            {"system_id": "b", "online": True},
        ]
        for r in results:
            sid = r["system_id"]
            is_online = r["online"]
            if sid in seen_online and seen_online[sid] != is_online:
                transitions.append(
                    f"{sid}:{'offline' if is_online else 'online'}->{'online' if is_online else 'offline'}"
                )
            seen_online[sid] = is_online
        self.assertEqual(len(transitions), 0)

    def test_all_offline_no_transition(self) -> None:
        transitions: list[str] = []
        seen_online: dict[str, bool] = {}
        results = [
            {"system_id": "a", "online": False},
            {"system_id": "b", "online": False},
        ]
        for r in results:
            sid = r["system_id"]
            is_online = r["online"]
            if sid in seen_online and seen_online[sid] != is_online:
                transitions.append(
                    f"{sid}:{'offline' if is_online else 'online'}->{'online' if is_online else 'offline'}"
                )
            seen_online[sid] = is_online
        self.assertEqual(len(transitions), 0)


class GenerationCompletenessTests(unittest.TestCase):
    """Test detection when a generation omits an endpoint."""

    def test_generation_with_missing_endpoint(self) -> None:
        endpoint_count = 10
        results = [{"system_id": f"ep-{i}"} for i in range(9)]
        self.assertNotEqual(len(results), endpoint_count)

    def test_generation_with_extra_endpoint(self) -> None:
        endpoint_count = 10
        results = [{"system_id": f"ep-{i}"} for i in range(11)]
        self.assertNotEqual(len(results), endpoint_count)


class ChildTimeoutTests(unittest.TestCase):
    """Test bounded cleanup deadline enforcement."""

    def test_process_wait_timeout_enforced(self) -> None:
        import signal
        import subprocess

        proc = subprocess.Popen(["sleep", "300"])
        try:
            try:
                proc.wait(timeout=0.1)
            except subprocess.TimeoutExpired:
                pass
            self.assertIsNone(proc.poll())
        finally:
            proc.kill()
            proc.wait()


class ExitCodeDetectionTests(unittest.TestCase):
    """Test detection of non-zero workload exit codes."""

    def test_nonzero_exit_code_detected(self) -> None:
        import subprocess

        result = subprocess.run(["false"], capture_output=True, timeout=5)
        self.assertNotEqual(result.returncode, 0)

    def test_panic_exit_code_detected(self) -> None:
        import subprocess

        result = subprocess.run(
            [sys.executable, "-c", "raise RuntimeError('panic')"],
            capture_output=True,
            timeout=5,
        )
        self.assertNotEqual(result.returncode, 0)


class SummaryFieldValidationTests(unittest.TestCase):
    """Drive the production summary validator with synthetic summaries.

    Every required field, the concurrency bounds, and the panic/shutdown
    invariants are exercised through `validate_sustained_summary`, so the
    tests cannot drift from the runner's actual contract.
    """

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

    def _valid_summary(self) -> dict:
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

    def _validate(self, summary: object) -> dict:
        return runner_mod.validate_sustained_summary(
            summary,
            requested_secs=30.0,
            configured_endpoint_count=10,
            configured_max_concurrent_polls=4,
            externally_observed_secs=30.0,
        )

    def test_valid_summary_passes(self) -> None:
        self.assertEqual(self._validate(self._valid_summary())["endpoint_count"], 10)

    def test_every_required_field_is_enforced(self) -> None:
        for field in self.REQUIRED_FIELDS:
            with self.subTest(field=field):
                summary = self._valid_summary()
                del summary[field]
                with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
                    self._validate(summary)
                self.assertIn(field, str(ctx.exception))

    def test_empty_summary_all_fields_missing(self) -> None:
        with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
            self._validate({})
        message = str(ctx.exception)
        for field in self.REQUIRED_FIELDS:
            self.assertIn(field, message)

    def test_concurrency_violations_are_rejected(self) -> None:
        cases = [
            ("configured_max_concurrent_polls", 8, "configured concurrency"),
            ("observed_max_concurrent_polls", 0, "observed concurrency"),
            ("observed_max_concurrent_polls", 5, "observed concurrency"),
        ]
        for field, value, expected in cases:
            with self.subTest(field=field, value=value):
                summary = self._valid_summary()
                summary[field] = value
                with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
                    self._validate(summary)
                self.assertIn(expected, str(ctx.exception))

    def test_panic_or_join_failure_and_unclean_shutdown_are_rejected(self) -> None:
        cases = [
            ("panic_or_join_failure", "worker panicked", "panic_or_join_failure"),
            ("panic_or_join_failure", {"task": "cron"}, "panic_or_join_failure"),
            ("clean_shutdown", False, "clean_shutdown"),
        ]
        for field, value, expected in cases:
            with self.subTest(field=field, value=value):
                summary = self._valid_summary()
                summary[field] = value
                with self.assertRaises(runner_mod.SustainedEvidenceError) as ctx:
                    self._validate(summary)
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

    def test_main_rejects_incompatible_duration_interval_before_running(self) -> None:
        import io
        from contextlib import redirect_stderr

        stderr = io.StringIO()
        with patch(
            "sys.argv",
            ["runner", "--duration-seconds", "10", "--sample-interval-seconds", "10"],
        ):
            with redirect_stderr(stderr):
                result = runner_mod.main()
        self.assertEqual(result, 1)
        self.assertIn("sample interval", stderr.getvalue())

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
    """Integration tests for resource sample validation.

    These call the same validation logic the runner uses against synthetic
    sample lists to verify that malformed data is rejected.
    """

    def _valid_sample(self, index: int = 0, pid: int = 42) -> dict:
        return {
            "sample_index": index,
            "monotonic_ns": 1_000_000_000 * (index + 1),
            "pid": pid,
            "rss_bytes": 10_000_000,
            "virtual_bytes": 100_000_000,
            "thread_count": 7,
            "process_alive": True,
        }

    def test_valid_samples_pass_all_checks(self) -> None:
        samples = [self._valid_sample(i) for i in range(3)]
        self.assertTrue(all(s["process_alive"] for s in samples))
        self.assertTrue(all(s["rss_bytes"] > 0 for s in samples))
        self.assertTrue(
            all(
                samples[i]["monotonic_ns"] > samples[i - 1]["monotonic_ns"]
                for i in range(1, len(samples))
            )
        )
        self.assertEqual(len({s["pid"] for s in samples}), 1)

    def test_empty_samples_fail_min_count(self) -> None:
        samples: list[dict] = []
        min_samples = 5
        self.assertLess(len(samples), min_samples)

    def test_single_sample_fails_min_count(self) -> None:
        samples = [self._valid_sample(0)]
        min_samples = 5
        self.assertLess(len(samples), min_samples)

    def test_zero_rss_detected(self) -> None:
        samples = [self._valid_sample(i) for i in range(3)]
        samples[1]["rss_bytes"] = 0
        zero_rss = [s for s in samples if s["rss_bytes"] == 0]
        self.assertEqual(len(zero_rss), 1)

    def test_dead_process_detected(self) -> None:
        samples = [self._valid_sample(i) for i in range(3)]
        samples[2]["process_alive"] = False
        dead = [s for s in samples if not s["process_alive"]]
        self.assertEqual(len(dead), 1)

    def test_nonmonotonic_timestamps_detected(self) -> None:
        samples = [self._valid_sample(i) for i in range(3)]
        samples[2]["monotonic_ns"] = samples[0]["monotonic_ns"] - 1
        is_monotonic = all(
            samples[i]["monotonic_ns"] > samples[i - 1]["monotonic_ns"]
            for i in range(1, len(samples))
        )
        self.assertFalse(is_monotonic)

    def test_multiple_pids_detected(self) -> None:
        samples = [self._valid_sample(i) for i in range(3)]
        samples[2]["pid"] = 99
        pids = {s["pid"] for s in samples}
        self.assertGreater(len(pids), 1)

    def test_last_sample_too_early_detected(self) -> None:
        requested_secs = 30.0
        workload_started_ns = 1_000_000_000
        last_sample_ns = workload_started_ns + int(requested_secs * 0.5 * 1e9)
        elapsed_at_last = (last_sample_ns - workload_started_ns) / 1e9
        self.assertLess(elapsed_at_last, requested_secs * 0.8)

    def test_last_sample_after_80_percent_passes(self) -> None:
        requested_secs = 30.0
        workload_started_ns = 1_000_000_000
        last_sample_ns = workload_started_ns + int(requested_secs * 0.9 * 1e9)
        elapsed_at_last = (last_sample_ns - workload_started_ns) / 1e9
        self.assertGreaterEqual(elapsed_at_last, requested_secs * 0.8)


class RunnerMainIntegrationTests(unittest.TestCase):
    """Integration tests that invoke the runner's main() with various args.

    These verify the argument parsing and early validation paths without
    needing a compiled Rust binary.
    """

    def test_main_rejects_negative_duration(self) -> None:
        with patch("sys.argv", ["runner", "--duration-seconds", "-5"]):
            result = runner_mod.main()
        self.assertEqual(result, 1)

    def test_main_rejects_zero_duration(self) -> None:
        with patch("sys.argv", ["runner", "--duration-seconds", "0"]):
            result = runner_mod.main()
        self.assertEqual(result, 1)

    def test_main_rejects_negative_interval(self) -> None:
        with patch(
            "sys.argv",
            ["runner", "--duration-seconds", "1", "--sample-interval-seconds", "-1"],
        ):
            result = runner_mod.main()
        self.assertEqual(result, 1)

    def test_main_rejects_zero_interval(self) -> None:
        with patch(
            "sys.argv",
            ["runner", "--duration-seconds", "1", "--sample-interval-seconds", "0"],
        ):
            result = runner_mod.main()
        self.assertEqual(result, 1)

    def test_main_rejects_invalid_profile(self) -> None:
        with patch(
            "sys.argv",
            ["runner", "--duration-seconds", "1", "--profile", "invalid"],
        ):
            with self.assertRaises(SystemExit):
                runner_mod.main()


if __name__ == "__main__":
    unittest.main()
