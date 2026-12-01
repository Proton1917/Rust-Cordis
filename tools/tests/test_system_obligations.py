import copy
import hashlib
import json
from pathlib import Path
import sys
import tempfile
import tomllib
import unittest
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import system_obligations as obligations


class ObligationTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.policy = tomllib.loads(obligations.POLICY.read_text(encoding="utf-8"))
        cls.files = obligations.implementation_files(obligations.repository_files(obligations.ROOT))
        cls.surface = obligations.read_surface(cls.files)

    def test_omitting_the_existing_job_status_contract_exposes_the_unregistered_operation(self):
        reduced = copy.deepcopy(self.policy)
        del reduced["wit_services"]["cordis.jobs@1.0"]["status"]
        with self.assertRaisesRegex(ValueError, "unregistered=.*cordis.jobs@1.0/status"):
            obligations.check_surface(reduced, self.surface)

    def test_wit_and_rust_parameter_shape_mismatch_is_rejected(self):
        mutated = copy.deepcopy(self.surface)
        mutated["native"]["cordis.jobs@1.0/status"]["param_shapes"] = ["u64"]
        with self.assertRaisesRegex(ValueError, "cordis.jobs@1.0/status: param_shapes"):
            obligations.check_surface(self.policy, mutated)

    def test_wit_and_rust_return_shape_mismatch_is_rejected(self):
        mutated = copy.deepcopy(self.surface)
        mutated["native"]["cordis.jobs@1.0/status"]["return_shape"] = "unit"
        with self.assertRaisesRegex(ValueError, "cordis.jobs@1.0/status: return_shape"):
            obligations.check_surface(self.policy, mutated)

    def test_wit_and_rust_parameter_name_mismatch_is_rejected(self):
        mutated = copy.deepcopy(self.surface)
        mutated["native"]["cordis.jobs@1.0/status"]["param_names"] = ["job_key"]
        with self.assertRaisesRegex(ValueError, "cordis.jobs@1.0/status: param_names"):
            obligations.check_surface(self.policy, mutated)

    def test_unregistered_public_event_and_kind_drift_are_rejected(self):
        reduced = copy.deepcopy(self.policy)
        del reduced["events"]["cordis.log@1.0"]
        with self.assertRaisesRegex(ValueError, "public events:.*unregistered=.*cordis.log@1.0"):
            obligations.check_surface(reduced, self.surface)

        wrong_kind = copy.deepcopy(self.policy)
        wrong_kind["events"]["window.closed@1.0"]["kind"] = "sync"
        with self.assertRaisesRegex(ValueError, "event window.closed@1.0: kind"):
            obligations.check_surface(wrong_kind, self.surface)

        mutated = copy.deepcopy(self.surface)
        mutated["wit_events"]["kv.changed@1.0"]["payload"] = "WrongPayload"
        with self.assertRaisesRegex(ValueError, "event kv.changed@1.0: payload"):
            obligations.check_surface(self.policy, mutated)

    def test_runtime_builtin_drift_is_rejected(self):
        reduced = copy.deepcopy(self.policy)
        del reduced["runtime_builtins"]["cordis.manage@1.1"]
        with self.assertRaisesRegex(ValueError, "runtime builtins:.*unregistered=.*cordis.manage@1.1"):
            obligations.check_surface(reduced, self.surface)

        no_note = copy.deepcopy(self.policy)
        del no_note["runtime_builtins"]["cordis.runtime@1.5"]["compat_note"]
        with self.assertRaisesRegex(ValueError, "minor version drift.*requires compat_note"):
            obligations.check_surface(no_note, self.surface)

        wrong_methods = copy.deepcopy(self.surface)
        wrong_methods["builtins"]["cordis.manage@1.1"]["methods"] = ["install"]
        with self.assertRaisesRegex(ValueError, "builtin cordis.manage@1.1: methods"):
            obligations.check_surface(self.policy, wrong_methods)

    def test_unclassified_top_level_directory_is_rejected(self):
        with self.assertRaisesRegex(ValueError, "unclassified implementation directories:.*mystery/src/lib.rs"):
            obligations.implementation_files(["mystery/src/lib.rs"])

    def test_blanket_or_empty_property_scopes_are_rejected(self):
        with self.assertRaisesRegex(ValueError, "invalid scope"):
            obligations.expand_property_scopes("test", ["crates/"], self.files)
        with self.assertRaisesRegex(ValueError, "invalid scope"):
            obligations.expand_property_scopes("test", ["../outside/"], self.files)
        with self.assertRaisesRegex(ValueError, "scope matches no implementation file"):
            obligations.expand_property_scopes("test", ["crates/nonexistent/"], self.files)

    def test_receipt_rejects_missing_tampered_or_escaping_source_sha256(self):
        sample_rel = "Cargo.toml"
        sample_sha = hashlib.sha256((obligations.ROOT / sample_rel).read_bytes()).hexdigest()
        with tempfile.TemporaryDirectory() as tmp:
            receipt = Path(tmp) / "receipt.json"
            receipt.write_text(json.dumps({
                "verified_revision": "abc123",
                "status": "passed",
                "source_sha256": {sample_rel: sample_sha},
            }), encoding="utf-8")
            loaded = obligations.read_receipt(receipt, "abc123")
            self.assertEqual(loaded["status"], "passed")

            receipt.write_text(json.dumps({
                "verified_revision": "abc123",
                "status": "passed",
                "source_sha256": {sample_rel: "0" * 64},
            }), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "source_sha256 mismatch"):
                obligations.read_receipt(receipt, "abc123")

            receipt.write_text(json.dumps({
                "verified_revision": "abc123",
                "status": "passed",
            }), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "missing source_sha256"):
                obligations.read_receipt(receipt, "abc123")

            receipt.write_text(json.dumps({
                "verified_revision": "abc123",
                "status": "passed",
                "source_sha256": {"../outside.txt": "0" * 64},
            }), encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "escapes repository"):
                obligations.read_receipt(receipt, "abc123")

    def test_native_call_shape_and_business_result_require_different_evidence(self):
        key = "service:cordis.jobs@1.0/status"
        business = {"requires": "provider_behavior", "accept": self.policy["wit_services"]["cordis.jobs@1.0"]["status"]}
        with self.assertRaisesRegex(ValueError, "unmatched evidence"):
            obligations.reconcile({key: business}, {key: "declaration_agreement"})

    def test_retiring_rewriting_and_reopening_obligations_are_tracked_separately(self):
        service = "cordis.jobs@1.0"
        requirements = copy.deepcopy(self.policy["wit_services"][service])
        previous = {"schema": 1, "inventory_status": "consistent", "revision": "rev1",
                    "obligations": requirements, "open_obligations": ["submit", "status", "list"]}
        updated = copy.deepcopy(requirements)
        del updated["status"]
        updated["list"] = "改写后的验收标准"
        current = {"schema": 1, "inventory_status": "consistent", "revision": "rev2",
                   "obligations": updated, "open_obligations": ["cancel"]}
        delta = obligations.compare(previous, current)
        self.assertEqual(delta["newly_discharged"], ["submit"])
        self.assertEqual(delta["removed"], ["status"])
        self.assertEqual(delta["changed"], ["list"])
        self.assertEqual(delta["reopened"], ["cancel"])

    def test_verified_witnesses_rejects_incomplete_observations_and_accepts_full_ones(self):
        bad_report = {
            "schema": "cordis-system-witnesses/v1",
            "executed_tests": {
                "cordis-runtime/kv_events_freeze_e2e::kv_changed_event_and_freeze_rejection_follow_realm_and_lifecycle": {"status": "ok"},
            },
            "observations": {
                "kv_events_freeze": [{
                    "witness": "kv_events_freeze",
                    "cross_realm_received": ["alpha"],
                    "freeze_error_code": 4,
                    "freeze_emitted_event": False,
                    "disposable_received": ["alpha"],
                    "same_realm_received": ["alpha", "after-thaw"],
                }],
            },
        }
        self.assertNotIn("event:kv.changed@1.0", obligations.verified_witnesses([bad_report], {}))

        good_report = copy.deepcopy(bad_report)
        good_report["observations"]["kv_events_freeze"][0]["cross_realm_received"] = []
        self.assertEqual(
            obligations.verified_witnesses([good_report], {}).get("event:kv.changed@1.0"),
            "event_delivery",
        )

    def test_require_assigned_exits_nonzero_when_unassigned_paths_exist(self):
        fake = {
            "inventory_status": "consistent",
            "system_status": "open",
            "open_obligations": ["implementation:crates/new/src/lib.rs"],
            "unassigned_paths": ["crates/new/src/lib.rs"],
        }
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "out.json"
            with mock.patch.object(obligations, "inventory", return_value=fake), \
                 mock.patch.object(sys, "argv", ["system_obligations.py", "--require-assigned", "--output", str(out)]):
                self.assertEqual(obligations.main(), 2)


if __name__ == "__main__":
    unittest.main()
