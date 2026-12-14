import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import test_dataset
from acceptance import run
from prepare import digest


class AcceptanceTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.model = self.root / "candidate.gguf"
        self.model.write_bytes(b"model")
        self.reference = self.root / "old.json"
        self.reference.write_text(json.dumps(test_dataset.DataTests.report(None)))
        self.output = self.root / "reports"
        splits = {}
        for split in ("valid", "test"):
            raw = split.encode()
            (self.root / (split + ".jsonl")).write_bytes(raw)
            splits[split] = {"sha256": digest(raw)}
        (self.root / "manifest.json").write_text(json.dumps(dict(decision_contract="v", splits=splits)))

    def evaluate(self, results):
        with patch("acceptance.verify_examples"), patch("acceptance.evaluate", side_effect=[
            dict(test_dataset.DataTests.report(choice), model_sha256=digest(b"model"))
            for choice in results
        ]) as evaluate:
            self.evaluate_mock = evaluate
            return run(None, None, self.model, self.root, self.output, self.reference, self.reference)

    def test_rejected_validation_cannot_reach_test(self):
        with self.assertRaisesRegex(ValueError, "regression"):
            self.evaluate([1])
        self.assertEqual(self.evaluate_mock.call_count, 1)
        self.assertFalse((self.output / "test.json").exists())
        self.assertFalse(json.loads((self.output / "summary.json").read_bytes())["accepted"])

    def test_tie_is_not_improvement(self):
        with self.assertRaisesRegex(ValueError, "No held-out improvement"):
            self.evaluate([0, None])

    def test_improvement_reaches_summary(self):
        self.assertTrue(self.evaluate([0, 0])["accepted"])

    def test_bad_validation_hash_blocks_inference(self):
        (self.root / "valid.jsonl").write_bytes(b"edited")
        with self.assertRaisesRegex(ValueError, "Changed valid"):
            self.evaluate([])
        self.evaluate_mock.assert_not_called()


class MarginTests(unittest.TestCase):
    def test_target_margin_includes_abstentions(self):
        import math
        from train import objective
        try:
            import mlx.core as mx
        except ImportError:
            self.skipTest("MLX training environment required")
        for target in (0, 1, 2):
            block = (mx.ones((1, 2, 1)), mx.zeros((1, 2, 3)),
                     mx.array([[[0, 1, 2], [0, 1, 2]]]), mx.array([[target, target]]),
                     mx.ones((1,)), ["sample"])
            for margin in (0.0, 0.8):
                loss, gradient = mx.value_and_grad(
                    lambda weight: objective(weight, [block], 0.0, margin)
                )(mx.zeros((3, 1)))
                self.assertAlmostEqual(float(loss), math.log(1 + 2 * math.exp(margin)), places=5)
                self.assertLess(gradient.tolist()[target][0], 0)
