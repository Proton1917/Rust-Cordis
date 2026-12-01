import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import system_witnesses as witnesses


class SystemWitnessTests(unittest.TestCase):
    def test_parse_rust_test_results_rejects_duplicates_and_tracks_outcomes(self):
        out = "test a ... ok\ntest b ... ignored\n"
        self.assertEqual(witnesses.parse_rust_test_results(out), {"a": "ok", "b": "ignored"})
        with self.assertRaisesRegex(witnesses.WitnessError, "duplicate test result"):
            witnesses.parse_rust_test_results("test a ... ok\ntest a ... ok\n")

    def test_run_rust_tests_rejects_missing_zero_selected_and_ignored(self):
        with tempfile.TemporaryDirectory() as tmp:
            fake_src = Path(tmp) / "fake.rs"
            fake_src.write_text("// fake", encoding="utf-8")
            with mock.patch.object(witnesses, "_locate_rust_binary", return_value=(Path("/bin/true"), str(fake_src))):
                with mock.patch("subprocess.check_output", return_value="other_test: test\n"):
                    with self.assertRaisesRegex(witnesses.WitnessError, "missing compiled tests"):
                        witnesses.run_rust_tests("pkg", "test", "t", ["expected_test"])

                with mock.patch("subprocess.check_output", return_value="expected_test: test\n"):
                    zero = mock.Mock(returncode=0, stdout="running 0 tests\n")
                    with mock.patch("subprocess.run", return_value=zero):
                        with self.assertRaisesRegex(witnesses.WitnessError, "failed"):
                            witnesses.run_rust_tests("pkg", "test", "t", ["expected_test"])

                    ignored = mock.Mock(returncode=0, stdout="test expected_test ... ignored\n")
                    with mock.patch("subprocess.run", return_value=ignored):
                        with self.assertRaisesRegex(witnesses.WitnessError, "failed"):
                            witnesses.run_rust_tests("pkg", "test", "t", ["expected_test"])

    def test_extract_observations_parses_valid_and_rejects_malformed_json(self):
        obs = witnesses.extract_observations('noise\nCORDIS_WITNESS\t{"witness":"llm_streaming","chunks":3}\n')
        self.assertEqual(obs, [{"witness": "llm_streaming", "chunks": 3}])
        with self.assertRaisesRegex(witnesses.WitnessError, "invalid CORDIS_WITNESS JSON"):
            witnesses.extract_observations("CORDIS_WITNESS\t{bad json\n")

    def test_mid_run_source_tampering_fails_and_overwrites_stale_passed_receipt(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "receipt.json"
            out.write_text(json.dumps({"schema": witnesses.SCHEMA, "status": "passed"}), encoding="utf-8")
            with mock.patch.object(witnesses, "_digest_files", side_effect=[{"Cargo.toml": "aaa"}, {"Cargo.toml": "bbb"}]), \
                 mock.patch.object(witnesses, "run_rust_tests", return_value=({"cordis-runtime/public_surfaces_e2e::public_surfaces_cli_sdks_and_abi_match_declarations": {"status": "ok"}}, [])), \
                 mock.patch.object(sys, "argv", ["system_witnesses.py", "--group", "public_surfaces", "--output", str(out)]):
                self.assertEqual(witnesses.main(), 1)
            saved = json.loads(out.read_text(encoding="utf-8"))
            self.assertEqual(saved["status"], "failed")
            self.assertIn("source files changed", saved["error"])


if __name__ == "__main__":
    unittest.main()
