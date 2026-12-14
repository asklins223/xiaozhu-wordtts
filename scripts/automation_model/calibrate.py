"""Audit confidence thresholds on a verified validation split without changing production."""
import argparse
import json
from collections import defaultdict
from pathlib import Path

from compare import read_order, validate
from prepare import digest, jsonl
from train import MIN_CONFIDENCE


def metrics(records, threshold):
    correct = wrong = missed = abstained = unsafe = disagreements = 0
    for expected, first, second in records:
        (a, p), (b, q) = first, second
        disagreements += a != b
        choice = a if a == b and min(p, q) >= threshold else None
        if choice is None:
            abstained += expected is None
            missed += expected is not None
        elif choice == expected:
            correct += 1
        else:
            wrong += 1
            unsafe += expected is None
    return dict(threshold=threshold, samples=len(records), correct_fill=correct, wrong_fill=wrong,
                missed_fill=missed, correct_abstention=abstained, filled_when_unclear=unsafe,
                order_disagreements=disagreements, coverage=(correct+wrong)/len(records),
                fill_precision=correct/(correct+wrong) if correct+wrong else None)


def verify_examples(raw, report):
    """Bind both the evidence digest and the decoded predictions to the source rows."""
    rows = jsonl(raw)
    examples = [dict(id=r["id"], task=r["task"], evidence=r["evidence"],
                     options=[dict(id=c["id"], label=c["label"]) for c in r["options"]],
                     expected=r["expected"]) for r in rows]
    checksum = digest(json.dumps(examples, ensure_ascii=False, separators=(",", ":")).encode())
    labels = {r["id"]: (r["task"], [c["id"] for c in r["options"]], r["expected"]) for r in rows}
    if (checksum != report["cases_sha256"] or len(labels) != len(rows)
            or labels != validate(report)):
        raise ValueError("Report does not match the validation set or replay inputs")
    return rows


def audit(folder, report):
    manifest = json.loads((folder / "manifest.json").read_bytes())
    raw = (folder / "valid.jsonl").read_bytes()
    if (digest(raw) != manifest["splits"]["valid"]["sha256"]
            or report["contract"] != manifest["decision_contract"]):
        raise ValueError("Invalid validation split or decision contract")
    rows = verify_examples(raw, report)
    groups = defaultdict(set)
    tasks = defaultdict(list)
    for row in rows:
        groups[row["task"]].add(manifest.get("families", {}).get(row["group"], row["group"]))
    for case in report["cases"]:
        options = case["options"]
        expected = None if case["expected"] is None else options.index(case["expected"])
        tasks[case["task"]].append((expected, *(read_order(o, options) for o in case["orders"])))
    results = {}
    for task, records in tasks.items():
        curve = [metrics(records, n / 100) for n in range(50, 101, 5)]
        current = metrics(records, MIN_CONFIDENCE)
        eligible = [m for m in curve if m["wrong_fill"] <= current["wrong_fill"]
                    and m["correct_fill"] >= current["correct_fill"]
                    and m["filled_when_unclear"] <= current["filled_when_unclear"]]
        best = max(eligible, key=lambda m: (-m["wrong_fill"], m["correct_fill"],
                                            -abs(m["threshold"] - MIN_CONFIDENCE)))
        results[task] = dict(families=len(groups[task]), current=current, exploratory=best, curve=curve)
    return dict(model_sha256=report["model_sha256"], cases_sha256=report["cases_sha256"], tasks=results)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("data", type=Path)
    parser.add_argument("validation_report", type=Path)
    args = parser.parse_args()
    print(json.dumps(audit(args.data, json.loads(args.validation_report.read_bytes())), indent=2))
