"""Check a fixed GGUF on validation, then held-out inputs and optional historical replays."""
import argparse
import json
import subprocess
from pathlib import Path

from calibrate import verify_examples
from compare import compare
from prepare import digest
from train import file_digest


def evaluate(server, runtime, model, raw):
    process = subprocess.run([str(server.resolve()), "--automation-model", "evaluate",
                              str(runtime.resolve()), str(model.resolve())],
                             input=raw, stdout=subprocess.PIPE, check=True)
    return json.loads(process.stdout)


def run(server, runtime, model, data, output, valid, test, replays=(), validation_report=None):
    manifest = json.loads((data / "manifest.json").read_bytes())
    candidate = file_digest(model)
    reference = None
    output.mkdir()
    summary = dict(candidate=candidate, stages=[], accepted=False)
    stages = [("valid", data / "valid.jsonl", valid), ("test", data / "test.jsonl", test)]
    stages.extend((f"replay-{i}", source, baseline) for i, (source, baseline) in enumerate(replays))
    try:
        for name, source, baseline in stages:
            raw = source.read_bytes()
            if name in ("valid", "test") and digest(raw) != manifest["splits"][name]["sha256"]:
                raise ValueError(f"Changed {name} split")
            old = json.loads(baseline.read_bytes())
            verify_examples(raw, old)
            if reference is None:
                reference = old["model_sha256"]
                summary["reference"] = reference
            if old["contract"] != manifest["decision_contract"] or old["model_sha256"] != reference:
                raise ValueError(f"Baseline model or contract changed at {name}")
            if name == "valid" and validation_report is not None:
                report = json.loads(validation_report.read_bytes())
            else:
                report = evaluate(server, runtime, model, raw)
            (output / f"{name}.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
            if report["model_sha256"] != candidate:
                raise ValueError(f"Candidate changed at {name}")
            verify_examples(raw, report)
            stage = dict(name=name, cases=old["cases_sha256"], baseline=old["total"],
                         candidate=report["total"], passed=False)
            summary["stages"].append(stage)
            compare(report, [old])
            if name == "test" and not any(
                report["total"][metric] * sign > old["total"][metric] * sign
                for metric, sign in (("correct_fill", 1), ("wrong_fill", -1), ("correct_abstention", 1))
            ):
                raise ValueError("No held-out improvement")
            stage["passed"] = True
        summary["accepted"] = True
    except (ValueError, KeyError, TypeError, OSError, subprocess.CalledProcessError) as exc:
        summary["failure"] = str(exc)
        raise
    finally:
        (output / "summary.json").write_text(json.dumps(summary, indent=2), encoding="utf-8")
    return summary


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("server", "runtime", "model", "data", "output", "valid", "test"):
        parser.add_argument(arg, type=Path)
    parser.add_argument("--validation-report", type=Path,
                        help="Reuse a checked validation report for the same candidate SHA-256")
    parser.add_argument("--replay", dest="replays", nargs=2, type=Path, action="append", default=[],
                        metavar=("JSONL", "REFERENCE"))
    args = parser.parse_args()
    try:
        print(json.dumps(run(**vars(args)), indent=2))
    except (ValueError, KeyError, TypeError, OSError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"{error}\n")
