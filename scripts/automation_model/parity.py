"""Replay one saved MLX head and diagnose changes in GGUF validation decisions."""
import argparse
import json
from pathlib import Path

from calibrate import audit
from compare import read_order
from prepare import jsonl
from train import MIN_CONFIDENCE, extract_features, feature_blocks, file_digest, load_cases, log_probs


def replay(server, data, base, run):
    import mlx.core as mx
    import numpy as np
    from mlx_lm import load

    provenance = json.loads((run / "provenance.json").read_bytes())
    if any(file_digest(base / name) != value for name, value in provenance["base"].items()):
        raise ValueError("Base model does not match training")
    split = data / "valid.jsonl"
    if file_digest(split) != provenance["dataset"]["splits"]["valid"]["sha256"]:
        raise ValueError("Validation split changed after training")
    raw = split.read_bytes()
    rows = {row["id"]: row for row in jsonl(raw)}
    model, tokenizer = load(str(base), trust_remote_code=False)
    model.eval()
    cases = load_cases(server.resolve(), raw, tokenizer, provenance["dataset"]["decision_contract"])
    features = extract_features(model, cases)
    head = mx.load(str(run / "answer-head.safetensors"))
    indices = {token: i for i, token in enumerate(head["ids"].tolist())}
    records = {}
    for hidden, logits, index, _, _, names in feature_blocks(features, rows, indices, False):
        weight = head["weights"] * np.sqrt(hidden.shape[-1])
        probs = mx.exp(log_probs(weight, hidden, logits, index))
        for name, scores in zip(names, probs.tolist(), strict=True):
            records[name] = scores[:2]
    return records


def decision(orders):
    (a, p), (b, q) = orders
    if a != b:
        return None, "disagreement"
    if a is None:
        return None, "abstain"
    if min(p, q) < MIN_CONFIDENCE:
        return None, "threshold"
    return a, "fill"


def diagnose(data, report, records):
    audit(data, report)
    if set(records) != {c["id"] for c in report["cases"]}:
        raise ValueError("Mismatched MLX examples")
    changes = []
    for case in report["cases"]:
        options = case["options"]
        if len(records[case["id"]]) != 2:
            raise ValueError("Expected two MLX orders")
        reference = []
        for scores in records[case["id"]]:
            best = scores.index(max(scores))
            reference.append(read_order(dict(probabilities=scores, confidence=scores[best],
                                             selected=None if best == len(options) else best), options))
        actual = [read_order(order, options) for order in case["orders"]]
        before, after = decision(reference), decision(actual)
        if before != after:
            changes.append(dict(id=case["id"], task=case["task"], expected=case["expected"],
                                decision_changed=before[0] != after[0],
                                options=options, mlx=before, gguf=after,
                                mlx_orders=reference, gguf_orders=actual))
    return dict(model_sha256=report["model_sha256"], cases_sha256=report["cases_sha256"],
                samples=len(records), changed_decisions=sum(c["decision_changed"] for c in changes),
                changes=changes)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("server", "data", "base", "run", "output"):
        parser.add_argument(name, type=Path)
    parser.add_argument("reports", type=Path, nargs="+")
    args = parser.parse_args()
    probabilities = replay(args.server, args.data, args.base, args.run)
    result = dict(head_sha256=file_digest(args.run / "answer-head.safetensors"),
                  threshold=MIN_CONFIDENCE, mlx=probabilities,
                  comparisons=[diagnose(args.data, json.loads(p.read_bytes()), probabilities)
                               for p in args.reports])
    with args.output.open("x", encoding="utf-8") as output:
        json.dump(result, output, indent=2, ensure_ascii=False)
