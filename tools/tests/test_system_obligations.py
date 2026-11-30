import copy
from pathlib import Path
import sys
import tomllib
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import system_obligations as obligations


class ObligationTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.policy = tomllib.loads(obligations.POLICY.read_text(encoding="utf-8"))
        files = obligations.implementation_files(obligations.repository_files(obligations.ROOT))
        cls.surface = obligations.read_surface(files)

    def test_omitting_the_existing_job_status_contract_exposes_the_unregistered_operation(self):
        reduced = copy.deepcopy(self.policy)
        del reduced["wit_services"]["cordis.jobs@1.0"]["status"]
        with self.assertRaisesRegex(ValueError, "unregistered=.*cordis.jobs@1.0/status"):
            obligations.check_surface(reduced, self.surface)

    def test_native_call_shape_and_business_result_require_different_evidence(self):
        key = "service:cordis.jobs@1.0/status"
        business = {"requires": "provider_behavior", "accept": self.policy["wit_services"]["cordis.jobs@1.0"]["status"]}
        with self.assertRaisesRegex(ValueError, "unmatched evidence"):
            obligations.reconcile({key: business}, {key: "declaration_agreement"})

    def test_retiring_an_obligation_is_separate_from_discharging_it(self):
        service = "cordis.jobs@1.0"
        requirements = self.policy["wit_services"][service]
        previous = {"schema": 1, "inventory_status": "consistent", "revision": None,
                    "obligations": requirements, "open_obligations": list(requirements)}
        current = {**previous, "obligations": {k: v for k, v in requirements.items() if k != "status"},
                   "open_obligations": [k for k in requirements if k not in {"status", "submit"}]}
        delta = obligations.compare(previous, current)
        self.assertEqual(delta["newly_discharged"], ["submit"])
        self.assertEqual(delta["removed"], ["status"])
