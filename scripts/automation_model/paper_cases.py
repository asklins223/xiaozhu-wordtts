"""Append contrastive paper examples to training only. Keep both holdouts byte-identical."""
import argparse
import json
from collections import Counter
from pathlib import Path

from prepare import digest, jsonl


def contrasts():
    for i, heading in enumerate(("校内听说练习", "英语学业测评", "英语听说检测", "学期英语口语卷")):
        unit = i + 5
        for scope, label in (
            (f"U{unit}-2", "3"), (f"Unit {unit} 第三套", "3"),
            (f"Units {unit}–{unit+1}", "1"), (f"Us{unit}-{unit+1} B卷", "1"),
            ("期中听说测试", "1"), ("期末模拟", "2"),
            ("修订稿", None), ("第一套", None),
        ):
            yield i, "paper_type", f"题头：{heading} {scope}", label
        first, second = [("听后选择", "模仿朗读"), ("信息获取", "听后应答"),
                         ("模仿朗读", "信息转述及询问"), ("听后应答", "听后选择")][i]
        for structure, label in (
            (first, "question_practice"), (second, "question_practice"),
            (f"{first}、{second}", "listening_exam"), (f"{second}、{first}", "listening_exam"),
            ("", None),
        ):
            yield i, "paper_category", f"题头：{heading}\n已解析的大题：{structure}", label


def augment(source, output):
    manifest = json.loads((source / "manifest.json").read_bytes())
    if manifest["decision_contract"] != "wordtts-decision-v3":
        raise ValueError("Unexpected decision contract")
    data = {}
    seen, groups, ids = set(), set(), set()
    for name in ("train", "valid", "test"):
        raw = (source / f"{name}.jsonl").read_bytes()
        if digest(raw) != manifest["splits"][name]["sha256"]:
            raise ValueError(f"Changed {name} split")
        data[name] = raw
        rows = jsonl(raw)
        families = {manifest.get("families", {}).get(r["group"], r["group"]) for r in rows}
        if groups & families:
            raise ValueError("Overlapping source families")
        groups.update(families)
        seen.update((r["task"], r["evidence"].strip()) for r in rows)
        ids.update(r["id"] for r in rows)
    rows = jsonl(data["train"])
    options = {r["task"]: r["options"] for r in rows}
    required = {"paper_type": {"1": "阶段测试题", "2": "期末模拟题", "3": "单元测试题"},
                "paper_category": {"listening_exam": "听说考试", "question_practice": "题型专项"}}
    for task, expected in required.items():
        choices = options.get(task, [])
        if len(choices) != len(expected) or {c["id"]: c["label"] for c in choices} != expected:
            raise ValueError(f"Unexpected label mapping for {task}")
    extra = []
    for n, (family, task, evidence, label) in enumerate(contrasts()):
        key = f"paper-contrast-v1-{n}"
        group = f"paper-contrast-v1-family-{family}"
        if key in ids or group in groups or (task, evidence) in seen:
            raise ValueError(f"Duplicate example or family: {key}")
        if label and label not in {c["id"] for c in options[task]}:
            raise ValueError("Missing candidate")
        extra.append(dict(id=key, group=group, task=task, options=options[task],
                          source="synthetic_contrast", evidence=evidence, expected=label))
    rows.extend(extra)
    data["train"] = b"".join((json.dumps(row, ensure_ascii=False)+"\n").encode() for row in rows)
    train = manifest["splits"]["train"]
    added_groups = {r["group"] for r in extra}
    train.update(rows=len(rows), sha256=digest(data["train"]), groups=train["groups"]+len(added_groups),
                 tasks=Counter(r["task"] for r in rows), ids=[r["id"] for r in rows],
                 sources=Counter(r.get("source", "other") for r in rows),
                 abstentions=sum(r["expected"] is None for r in rows))
    for group in added_groups:
        for k, value in [("assignment", "train"), ("families", group)]:
            if k in manifest:
                manifest[k][group] = value
    output.mkdir()
    for name, raw in data.items():
        (output / f"{name}.jsonl").write_bytes(raw)
    (output / "manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    augment(args.source, args.output)
