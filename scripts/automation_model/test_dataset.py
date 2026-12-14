import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from compare import compare
from prepare import prepare
from train import no_regression


class DataTests(unittest.TestCase):
    @patch("prepare.load_export")
    def test_holdout_only_uses_reviewed_rows_and_never_moves(self, export):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            manual = [{"group": g, "task": "voice", "id": g, "expected": None} for g in "abcdef"]
            export.return_value = ("contract", {"job": [
                dict(row, id="weak" + row["id"], expected="a") for row in manual
            ]}, {})
            reviewed = root / "reviewed.jsonl"

            def dataset(name, frozen=None, aliases=None):
                reviewed.write_text("\n".join(map(json.dumps, manual)))
                mapping = root / "families.json"
                mapping.write_text(json.dumps(aliases or {"a": "b"}))
                return prepare(root / name, ["package"], [reviewed], mapping, frozen)

            first = dataset("first")
            self.assertEqual(first["families"]["a"], first["families"]["b"])
            frozen = root / "first" / "manifest.json"
            test_id = first["splits"]["test"]["ids"][0]
            manual.append(dict(manual[0], group="new", id="new"))
            manual.append(dict(manual[0], group=test_id, id="edited"))
            second = dataset("second", frozen)
            self.assertIn("new", second["splits"]["train"]["ids"])
            for name in ("test", "valid"):
                part = first["splits"][name]
                self.assertEqual(part["rows"], part["independent"])
                self.assertEqual(part, second["splits"][name])
            with self.assertRaisesRegex(ValueError, "cannot be moved"):
                dataset("moved", frozen, {"a": "c"})
            next(row for row in manual if row["id"] == test_id)["expected"] = "b"
            with self.assertRaisesRegex(ValueError, "Frozen"):
                dataset("changed", frozen)
            self.assertFalse((root / "changed").exists())

    @staticmethod
    def report(selected=0, *, disagree=False):
        def order(index):
            return {"selected": index, "confidence": 0.8,
                    "probabilities": [0.8 if choice == index else 0.1 for choice in (0, 1, None)]}
        filled = selected is not None and not disagree
        correct = int(filled and selected == 0)
        counts = {"total": 1, "exact": correct, "correct_fill": correct,
                  "wrong_fill": int(filled and selected != 0), "missed_fill": int(not filled),
                  "correct_abstention": 0, "inference_errors": 0,
                  "comparable_orders": 1, "same_result": int(not disagree)}
        return {"contract": "v", "cases_sha256": "x", "model_sha256": "a",
                "errors": {}, "total": counts.copy(), "tasks": {"voice": counts},
                "cases": [{"id": "item", "task": "voice", "expected": "a", "options": ["a", "b"],
                           "orders": [order(selected), order(1 if disagree else selected)]}]}

    def test_regression_in_one_field_blocks_release(self):
        base, candidate = self.report(), self.report(1)
        self.assertFalse(no_regression(candidate, base))
        compare(base, [base])
        with self.assertRaisesRegex(ValueError, "Field regression"):
            compare(candidate, [base])
        with self.assertRaisesRegex(ValueError, "cases_sha256"):
            compare(dict(base, cases_sha256="y"), [base])

    def test_comparison_recomputes_metrics_and_checks_both_orders(self):
        base = self.report()
        for broken in ("total", "probabilities", "missing", "duplicate", "identity"):
            candidate = self.report()
            case = candidate["cases"][0]
            if broken == "total":
                candidate["total"]["correct_fill"] = 10
            elif broken == "probabilities":
                case["orders"][1]["probabilities"][0] = 0.5
            elif broken == "missing":
                case["orders"][0] = None
            elif broken == "duplicate":
                candidate["cases"].append(case)
            else:
                case["id"] = "different"
            with self.subTest(broken=broken), self.assertRaises(ValueError):
                compare(candidate, [base])

    def test_less_consistent_predictions_cannot_hide_behind_abstentions(self):
        with self.assertRaisesRegex(ValueError, "consistent"):
            compare(self.report(disagree=True), [self.report(None)])

    def test_only_repeated_synthetic_inputs_are_excluded(self):
        from train import audit_rows
        original = dict(id="a", task="voice", evidence="speaker", expected="m",
                        options=[dict(id="m", label="男声"), dict(id="f", label="女声")],
                        source="synthetic_contrast")
        other = dict(original, id="b", expected="2",
                     options=[dict(id="1", label="女声"), dict(id="2", label="男声")])
        real = dict(original, id="c", source="manual_choice")
        rows, removed = audit_rows([original, other, real], [])
        self.assertEqual(rows, [original, real])
        self.assertEqual(removed, {"b": "a"})
        with self.assertRaisesRegex(ValueError, "Conflicting"):
            audit_rows([original, dict(other, expected=None)], [])
        with self.assertRaisesRegex(ValueError, "validation"):
            audit_rows([original], [other])
