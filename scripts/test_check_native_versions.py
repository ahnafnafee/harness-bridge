import contextlib
import io
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

import check_native_versions as versions


class VersionChecks(unittest.TestCase):
    def run_check(self, *args):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            status = versions.main(args)
        return status, out.getvalue()

    @patch("subprocess.run")
    def test_explicit_versions_do_not_launch_clients(self, run):
        status, output = self.run_check("--pi", "v0.73.1", "--qwen", "9.9.9")
        self.assertEqual(status, 0)
        self.assertIn("MATCH pi", output)
        self.assertIn("WARNING qwen", output)
        self.assertEqual(self.run_check("--strict", "--pi", "0.73.1-rc.1")[0], 1)
        run.assert_not_called()

    def test_format_reference_is_distinct_from_native_gate(self):
        status, output = self.run_check("--strict", "--pi", "0.80.6", "--omp", "18.0.5")
        self.assertEqual(status, 1)
        self.assertIn("format reference only", output)
        self.assertIn("MATCH omp 18.0.5 (native HTML export only)", output)

    def test_resume_baselines(self):
        status, output = self.run_check("--strict", "--pi", "0.73.1",
                                        "--qwen", "0.21.13", "--opencode", "2.4.5")
        self.assertEqual(status, 0)
        self.assertEqual(output.count("(native resume probe)"), 3)

    @patch("subprocess.run")
    def test_reject_relative_paths_and_checkout_files(self, run):
        for value in ("pi", "./pi", str(versions.ROOT / "Cargo.toml")):
            self.assertEqual(self.run_check("--pi", value)[0], 2)
        run.assert_not_called()

    @patch("subprocess.run")
    def test_probe_uses_disposable_home(self, run):
        run.return_value.stdout = "opencode v2.4.5\n"
        self.assertEqual(versions.detect("opencode", sys.executable), "2.4.5")
        kwargs = run.call_args.kwargs
        self.assertEqual(kwargs["env"]["HOME"], kwargs["cwd"])
        self.assertFalse(Path(kwargs["cwd"]).exists())
        self.assertEqual(run.call_args.args[0][-1], "--version")
        run.return_value.stdout = "omp/18.0.5\n"
        self.assertEqual(versions.detect("omp", sys.executable), "18.0.5")

    @patch("subprocess.run")
    def test_unrecognized_output_and_timeout(self, run):
        run.return_value.stdout = "warning: detected node 22.0.0\n"
        self.assertEqual(self.run_check("--qwen", sys.executable)[0], 2)
        run.side_effect = subprocess.TimeoutExpired("qwen", 15)
        self.assertEqual(self.run_check("--qwen", sys.executable)[0], 2)
