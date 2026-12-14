import json
import tempfile
import unittest
from pathlib import Path

from calibrate import audit, metrics
from paper_cases import augment
from prepare import digest, jsonl


class PaperTests(unittest.TestCase):
    def fixture(self, folder):
        manifest = dict(decision_contract="wordtts-decision-v3", splits={})
        for name in ("train", "valid", "test"):
            rows = []
            for task, choices in (
                ("paper_type", [("1", "阶段测试题"), ("2", "期末模拟题"), ("3", "单元测试题")]),
                ("paper_category", [("question_practice", "题型专项"), ("listening_exam", "听说考试")]),
            ):
                rows.append(dict(id=name+task, task=task, group=name, expected=None, evidence=name,
                                 options=[dict(id=k, label=v) for k, v in choices]))
            raw = "\n".join(map(json.dumps, rows)).encode()
            (folder / (name+".jsonl")).write_bytes(raw)
            manifest["splits"][name] = dict(groups=1, sha256=digest(raw))
        (folder / "manifest.json").write_text(json.dumps(manifest))
        return manifest

    def test_contrasts_only_enter_training(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            self.fixture(folder)
            out = folder / "augmented"
            augment(folder, out)
            rows = jsonl((out / "train.jsonl").read_bytes())
            self.assertEqual(len(rows), 54)
            self.assertEqual(len({r["id"] for r in rows}), len(rows))
            for split in ("valid.jsonl", "test.jsonl"):
                self.assertEqual((folder / split).read_bytes(), (out / split).read_bytes())

    def test_rejects_leakage_and_test_report(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            manifest = self.fixture(folder)
            with self.assertRaisesRegex(ValueError, "validation set"):
                audit(folder, dict(contract=manifest["decision_contract"], cases_sha256="other"))
            manifest["families"] = {"test": "valid"}
            (folder / "manifest.json").write_text(json.dumps(manifest))
            with self.assertRaisesRegex(ValueError, "Overlapping"):
                augment(folder, folder / "invalid")

    def test_threshold_cannot_override_order_disagreement(self):
        cases = [(0, (0, .99), (1, .98)), (None, (0, .51), (0, .55)),
                 (1, (1, .60), (1, .61)), (None, (None, .98), (None, .90))]
        baseline = metrics(cases, .60)
        self.assertEqual(baseline["correct_fill"], 1)
        self.assertEqual(baseline["missed_fill"], 1)
        self.assertEqual(baseline["correct_abstention"], 2)
        self.assertEqual(metrics(cases, .50)["filled_when_unclear"], 1)
        self.assertEqual(metrics(cases, .50)["order_disagreements"], 1)
