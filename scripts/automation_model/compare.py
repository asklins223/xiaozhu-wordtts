"""Compare a candidate GGUF with baseline reports over the same frozen examples."""

import argparse
import json
from collections import Counter, defaultdict
from math import isclose
from pathlib import Path

from train import MIN_CONFIDENCE, no_regression


def read_order(order, options):
    if not isinstance(order, dict):
        raise ValueError("Missing model output")
    scores = order["probabilities"]
    if (len(scores) != len(options) + 1
            or any(type(p) not in (int, float) or not 0 <= p <= 1 for p in scores)
            or abs(sum(scores) - 1) >= 1e-4):
        raise ValueError("Invalid candidate probabilities")
    selected = order["selected"]
    if selected is not None and (type(selected) is not int or not 0 <= selected < len(options)):
        raise ValueError("Invalid selected candidate")
    confidence = scores[-1 if selected is None else selected]
    if confidence != max(scores) or not isclose(confidence, order["confidence"]):
        raise ValueError("Prediction does not match the candidate scores")
    return selected, confidence


def check_counts(reported, calculated):
    for key in ("total", "exact", "correct_fill", "wrong_fill", "missed_fill",
                "correct_abstention", "inference_errors", "comparable_orders", "same_result"):
        if type(reported.get(key)) is not int or reported[key] != calculated[key]:
            raise ValueError(f"Inconsistent or missing metric {key}")


def validate(report):
    """Recompute production decisions before trusting field-level totals."""
    if (not report["cases"] or report["errors"] or not report["model_sha256"]
            or not report["contract"] or not report["cases_sha256"]):
        raise ValueError("Incomplete report or failed inference")
    counts = defaultdict(Counter)
    examples = {}
    for case in report["cases"]:
        name, task, options = case["id"], case["task"], case["options"]
        expected = case["expected"]
        if (not name.strip() or name in examples or len(options) < 2 or len(set(options)) != len(options)
                or (expected is not None and expected not in options) or len(case["orders"]) != 2):
            raise ValueError(f"Invalid or duplicate case {name}")
        examples[name] = (task, options, expected)
        (a, p), (b, q) = (read_order(order, options) for order in case["orders"])
        found = options[a] if a is not None and a == b and min(p, q) >= MIN_CONFIDENCE else None
        count = counts[task]
        count["total"] += 1
        count["comparable_orders"] += 1
        count["same_result"] += int(a == b)
        if found == expected:
            count["exact"] += 1
            count["correct_abstention" if found is None else "correct_fill"] += 1
        else:
            count["missed_fill" if found is None else "wrong_fill"] += 1
    if counts.keys() != report["tasks"].keys():
        raise ValueError("Incomplete field list")
    total = Counter()
    for task, count in counts.items():
        check_counts(report["tasks"][task], count)
        total.update(count)
    check_counts(report["total"], total)
    return examples


def compare(candidate, references):
    if not references:
        raise ValueError("Missing baseline")
    cases = validate(candidate)
    for baseline in references:
        for field in ("contract", "cases_sha256"):
            if candidate[field] != baseline[field]:
                raise ValueError(f"Reports differ on {field}")
        if cases != validate(baseline):
            raise ValueError("Reports differ on example IDs, fields, options or labels")
        for task, old in baseline["tasks"].items():
            if candidate["tasks"][task]["same_result"] < old["same_result"]:
                raise ValueError(f"Less consistent candidate ordering for {task}")
        if not no_regression(candidate, baseline):
            raise ValueError(f"Field regression against {baseline['model_sha256']}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("references", type=Path, nargs="+")
    args = parser.parse_args()
    try:
        compare(json.loads(args.candidate.read_bytes()), [json.loads(p.read_bytes()) for p in args.references])
    except (KeyError, ValueError, TypeError, AttributeError, OSError) as error:
        parser.exit(1, f"{error}\n")
    print("All field comparisons passed")
