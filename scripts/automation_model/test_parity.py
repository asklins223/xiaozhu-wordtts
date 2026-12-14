import unittest
from unittest.mock import patch

from parity import decision, diagnose


class ParityTests(unittest.TestCase):
    def test_second_order_below_threshold(self):
        self.assertEqual(decision([(0, .75), (0, .60)]), (0, "fill"))
        self.assertEqual(decision([(0, .75), (0, .59)]), (None, "threshold"))
        self.assertEqual(decision([(0, .75), (1, .65)]), (None, "disagreement"))
        self.assertEqual(decision([(None, .8), (None, .7)]), (None, "abstain"))

    @patch("parity.audit")
    def test_changed_reason_does_not_count_as_changed_fill(self, _):
        order = dict(selected=0, confidence=.58, probabilities=[.58, .22, .20])
        case = dict(id="a", task="voice", expected="first", options=["first", "second"],
                    orders=[order, order])
        report = dict(model_sha256="model", cases_sha256="cases", cases=[case])
        before = {"a": [[.75, .15, .10], [.61, .20, .19]]}
        self.assertEqual(diagnose(None, report, before)["changed_decisions"], 1)
        before["a"][1] = [.2, .1, .7]
        result = diagnose(None, report, before)
        self.assertEqual(len(result["changes"]), 1)
        self.assertEqual(result["changed_decisions"], 0)
        with self.assertRaises(ValueError):
            diagnose(None, report, {})
        before["a"][1] = [.1, .1, .1]
        with self.assertRaises(ValueError):
            diagnose(None, report, before)
