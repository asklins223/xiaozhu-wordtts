"""Verify local collection exports and split labelled inputs by source document."""

import argparse
import hashlib
import json
from collections import Counter
from pathlib import Path
from zipfile import ZipFile


def digest(data):
    return hashlib.sha256(data).hexdigest()


def jsonl(data):
    return [json.loads(line) for line in data.splitlines() if line.strip()]


def load_export(path):
    with ZipFile(path) as archive:
        manifest = json.loads(archive.read("manifest.json"))
        files = {entry["name"]: entry for entry in manifest["files"]}

        def read_verified(name):
            payload = archive.read(name)
            entry = files[name]
            if entry["bytes"] != len(payload) or entry["sha256"] != digest(payload):
                raise ValueError(f"{path}: {name} does not match the manifest")
            return payload

        coverage = json.loads(read_verified("training/coverage.json"))
        if coverage["version"] != 2:
            raise ValueError(f"{path}: re-export with the current WordTTS server")
        rows = jsonl(read_verified("training/decisions.jsonl"))
    tasks = {task["job"]: task for task in coverage["tasks"]}
    jobs = {job: [] for job in tasks}
    for row in rows:
        task = tasks[row["job"]]
        if row["group"] != task["source_text_sha256"] or row["expected"] is None:
            raise ValueError(f"{path}: invalid exported label {row['id']}")
        jobs[row["job"]].append(row)
    for job, task in tasks.items():
        if task["decision_examples"] != len(jobs[job]):
            raise ValueError(f"{path}: inconsistent coverage for {job}")
        if task["grade"] == "quarantine":
            jobs[job] = []
    provenance = {name: files[name]["sha256"] for name in (
        "training/coverage.json", "training/decisions.jsonl",
    )}
    return coverage["decision_contract"], jobs, provenance


def prepare(output, exports, reviewed, families=None, frozen=None):
    jobs = {}
    contracts = set()
    sources = []
    for path in exports:
        contract, current, provenance = load_export(path)
        contracts.add(contract)
        jobs.update(current)
        sources.append(provenance)
    if len(contracts) != 1:
        raise ValueError("Exports must use the same decision contract")

    rows = {row["id"]: row for cases in jobs.values() for row in cases}
    independent = set()
    for path in reviewed:
        data = path.read_bytes()
        for row in jsonl(data):
            if row["id"] in independent and rows[row["id"]] != row:
                raise ValueError("Conflicting independent labels")
            if row["id"] in rows and row["group"] != rows[row["id"]]["group"]:
                raise ValueError("Changing the source group of a label is not allowed")
            independent.add(row["id"])
            rows[row["id"]] = row
        sources.append({"reviewed_jsonl": digest(data)})
    if not rows:
        raise ValueError("The supplied exports have no confirmed decision examples")

    groups = {row["group"] for row in rows.values()}
    if any(not isinstance(group, str) or not group.strip() for group in groups):
        raise ValueError("Every row needs a source document group")
    mappings = json.loads(families.read_bytes()) if families else {}
    if not isinstance(mappings, dict) or any(not isinstance(v, str) or not v.strip() for v in mappings.values()):
        raise ValueError("Families must map source hashes to nonempty family names")
    previous = json.loads(frozen.read_bytes()) if frozen else None
    contract = contracts.pop()
    if previous and previous["decision_contract"] != contract:
        raise ValueError("Frozen decision contract changed")
    source_families = dict(previous["families"]) if previous else {}
    for group in groups | set(mappings):
        family = mappings.get(group, source_families.get(group, group))
        if source_families.setdefault(group, family) != family:
            raise ValueError("A frozen source cannot be moved to another family")
    families_present = {source_families[group] for group in groups}
    if previous:
        assignment = dict(previous["assignment"])
        for family in families_present:
            assignment.setdefault(family, "train")
    else:
        candidates = {source_families[rows[key]["group"]] for key in independent}
        if len(candidates) < 2 or len(families_present) < 3:
            raise ValueError("Need three disjoint families, with independent reviews in at least two")
        ordered = sorted(candidates, key=lambda group: (digest(group.encode()), group))
        held_out = max(1, len(ordered) // 10)
        assignment = dict.fromkeys(families_present, "train")
        assignment.update(dict.fromkeys(ordered[:held_out], "test"))
        assignment.update(dict.fromkeys(ordered[held_out:2 * held_out], "valid"))

    manifest = {"decision_contract": contract, "sources": sources, "splits": {},
                "assignment": assignment, "families": source_families, "excluded": 0}
    if previous:
        manifest["frozen_manifest"] = digest(frozen.read_bytes())
    datasets = {}
    for name in ("train", "valid", "test"):
        selected = []
        frozen_ids = set(previous["splits"][name]["ids"]) if previous else set()
        for key, row in sorted(rows.items()):
            if assignment[source_families[row["group"]]] != name:
                continue
            if name != "train" and (key not in independent or (previous and key not in frozen_ids)):
                manifest["excluded"] += 1
                continue
            selected.append(row)
        if not selected:
            raise ValueError(f"Empty {name} set")
        dataset = "".join(json.dumps(row, ensure_ascii=False, sort_keys=True) + "\n" for row in selected).encode()
        if previous and name != "train" and digest(dataset) != previous["splits"][name]["sha256"]:
            raise ValueError(f"Frozen {name} labels changed or disappeared")
        datasets[name] = dataset
        manifest["splits"][name] = {
            "sha256": digest(dataset),
            "groups": len({source_families[row["group"]] for row in selected}),
            "ids": [row["id"] for row in selected],
            "independent": sum(row["id"] in independent for row in selected),
            "rows": len(selected),
            "abstentions": sum(row["expected"] is None for row in selected),
            "tasks": dict(Counter(row["task"] for row in selected)),
        }
    output.mkdir()
    for name, data in datasets.items():
        (output / f"{name}.jsonl").write_bytes(data)
    (output / "manifest.json").write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return manifest


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("exports", type=Path, nargs="+", help="Collection ZIPs, oldest first")
    parser.add_argument("--reviewed", type=Path, action="append", default=[],
                        help="Additional reviewed JSONL examples with the same source grouping")
    parser.add_argument("--families", type=Path, help="JSON mapping source text hashes to shared document families")
    parser.add_argument("--frozen", type=Path, help="Previous manifest.json to preserve held-out examples")
    args = parser.parse_args()
    try:
        print(json.dumps(prepare(args.output, args.exports, args.reviewed, args.families, args.frozen), indent=2))
    except (OSError, ValueError, KeyError) as error:
        parser.exit(1, f"{error}\n")
