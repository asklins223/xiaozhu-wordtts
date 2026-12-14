"""Train the answer-token head on WordTTS prompts with all cyclic option orders."""

import argparse
import hashlib
import json
import subprocess
from collections import Counter, defaultdict
from importlib.metadata import version
from pathlib import Path

from prepare import jsonl

PENALTIES = (0.2, 0.05, 0.0125, 0.003125, 0.00078125, 0.0001953125)
CHECKPOINTS = (20, 40, 60, 100, 200)
LEARNING_RATE = 0.025
MIN_CONFIDENCE = 0.60


def file_digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def load_cases(server, data, tokenizer, contract):
    rendered = subprocess.run(
        [str(server), "--automation-model", "render", "--all-orders"],
        input=data, stdout=subprocess.PIPE, check=True,
    )
    cases = defaultdict(list)
    for row in jsonl(rendered.stdout):
        if row["contract"] != contract:
            raise ValueError("The server and data use different decision contracts")
        context = tokenizer.encode(row["prompt"], add_special_tokens=True)
        answer = tokenizer.encode(row["answer"], add_special_tokens=False)
        choices = [tokenizer.encode(label, add_special_tokens=False) for label in row["choice_answers"]]
        if not context or len(answer) != 1 or len(context) + 1 > row["context_tokens"]:
            raise ValueError(f'{row["id"]}: invalid answer token or context length')
        if tokenizer.encode(row["prompt"] + row["answer"], add_special_tokens=True) != context + answer:
            raise ValueError(f'{row["id"]}: answer token does not round-trip with its prompt')
        if any(len(choice) != 1 for choice in choices) or len({choice[0] for choice in choices}) != len(choices):
            raise ValueError(f'{row["id"]}: candidate letters are not distinct single tokens')
        ids = [choice[0] for choice in choices]
        if row["rotation"] != len(cases[row["id"]]):
            raise ValueError(f'{row["id"]}: missing or duplicate candidate order')
        cases[row["id"]].append((context, ids, ids.index(answer[0])))
    for id, orders in cases.items():
        if len(orders) != len(orders[0][1]) - 1:
            raise ValueError(f"{id}: expected all cyclic candidate orders")
    return cases


def audit_rows(training, validation):
    """Match what the renderer can distinguish, ignoring candidate IDs and ordering."""
    seen, synthetic, keep, skipped = {}, {}, [], {}
    ids = set()
    for split, rows in (("train", training), ("valid", validation)):
        for row in rows:
            name = row["id"]
            if not name.strip() or name in ids:
                raise ValueError(f"Invalid or repeated example ID: {name}")
            ids.add(name)
            choices = {item["id"]: item["label"].replace("<", "＜") for item in row["options"]}
            if len(choices) != len(row["options"]) or len(set(choices.values())) != len(choices):
                raise ValueError(f"Indistinguishable candidates: {name}")
            expected = row["expected"]
            if expected is not None and expected not in choices:
                raise ValueError(f"Missing answer: {name}")
            answer = choices.get(expected)
            key = (row["task"], row["evidence"].strip().replace("<", "＜"), tuple(sorted(choices.values())))
            previous, prior, origin = seen.setdefault(key, (name, answer, split))
            if origin != split:
                raise ValueError(f"Training evidence appears in validation: {previous}, {name}")
            if prior != answer:
                raise ValueError(f"Conflicting answers: {previous}, {name}")
            if split != "train":
                continue
            if row.get("source") in {"constructed_structure", "constructed_scope", "synthetic_contrast"}:
                first = synthetic.setdefault(key, name)
                if first != name:
                    skipped[name] = first
                    continue
            keep.append(row)
    return keep, skipped


def sample_weight(row):
    if row["task"] == "paper_category":
        if row["expected"] is None:
            return 1.5
        return 0.2 if row.get("source") == "published_lexue" else 4.0
    if row["task"] == "paper_type":
        return 0.8 if row.get("source") == "author_type_auxiliary" else 3.0
    return 1.0


def extract_features(model, cases):
    import mlx.core as mx
    import numpy as np

    @mx.compile
    def infer(tokens, positions, candidates):
        decoder = model.language_model.model
        hidden = decoder(tokens)[mx.arange(tokens.shape[0]), positions]
        logits = mx.take_along_axis(decoder.embed_tokens.as_linear(hidden), candidates, axis=1)
        return hidden.astype(mx.float32), logits.astype(mx.float32)

    max_length = max(len(context) for orders in cases.values() for context, _, _ in orders)
    features = defaultdict(list)
    for count, (case_id, orders) in enumerate(cases.items(), 1):
        lengths = [len(context) for context, _, _ in orders]
        width = min(max_length, ((max(lengths) + 31) // 32) * 32)
        tokens = np.zeros((len(orders), width), dtype=np.int32)
        for row, (context, _, _) in enumerate(orders):
            tokens[row, :len(context)] = context
        candidates = np.array([ids for _, ids, _ in orders], dtype=np.int32)
        expected = np.array([choice for _, _, choice in orders], dtype=np.int32)
        hidden, logits = infer(mx.array(tokens), mx.array(lengths, dtype=mx.int32) - 1, mx.array(candidates))
        mx.eval(hidden, logits)
        features[len(orders)].append((case_id, np.array(hidden), np.array(logits), candidates, expected))
        if count % 50 == 0 or count == len(cases):
            print(f"Encoded {count}/{len(cases)} cases", flush=True)
    return features


def feature_blocks(features, rows, token_indices, training):
    import mlx.core as mx
    import numpy as np

    blocks = []
    for _, records in sorted(features.items()):
        ids, hidden, logits, tokens, expected = zip(*records, strict=True)
        scale = np.sqrt(hidden[0].shape[-1])
        indices = np.vectorize(token_indices.__getitem__)(np.stack(tokens)).astype(np.int32)
        weights = [sample_weight(rows[id]) if training else 1.0 for id in ids]
        blocks.append((
            mx.array(np.stack(hidden) / scale, dtype=mx.float32), mx.array(np.stack(logits)),
            mx.array(indices), mx.array(np.stack(expected)), mx.array(weights, dtype=mx.float32), ids,
        ))
    return blocks


def log_probs(weight, hidden, logits, indices):
    import mlx.core as mx

    scores = logits + mx.take_along_axis(hidden @ weight.T, indices, axis=-1)
    return scores - mx.logsumexp(scores, axis=-1, keepdims=True)


def objective(weight, blocks, penalty, margin=0.0):
    import mlx.core as mx

    total = 0.0
    views = 0.0
    for hidden, logits, indices, expected, importance, _ in blocks:
        log_probabilities = log_probs(weight, hidden, logits, indices)
        target = mx.take_along_axis(log_probabilities, expected[..., None], axis=-1)
        if margin:
            # Lower the target logit during training only. The abstain token
            # receives the same margin as any other independently labelled answer.
            mask = mx.arange(log_probabilities.shape[-1]) == expected[..., None]
            shifted = log_probabilities - mask.astype(mx.float32) * margin
            target = target - margin - mx.logsumexp(shifted, axis=-1, keepdims=True)
        nll = -target.sum(axis=(1, 2))
        probabilities = mx.exp(log_probabilities)
        mean_log = mx.log(mx.maximum(probabilities.mean(axis=1, keepdims=True), 1e-9))
        disagreement = (probabilities * (log_probabilities - mean_log)).sum(axis=(1, 2))
        total += ((nll + 0.5 * disagreement) * importance).sum()
        views += importance.sum() * expected.shape[1]
    return total / views + penalty * mx.square(weight).sum(axis=1).mean()


def validation_metrics(weight, blocks, rows):
    import mlx.core as mx
    import numpy as np

    tasks = defaultdict(Counter)
    total = Counter()
    for hidden, logits, indices, expected, _, ids in blocks:
        probabilities = np.array(mx.exp(log_probs(weight, hidden, logits, indices)))
        labels = np.array(expected)
        for id, scores, choices in zip(ids, probabilities, labels, strict=True):
            first, second = scores[:2]
            a, b = int(first.argmax()), int(second.argmax())
            expected = int(choices[0])
            abstain = len(first) - 1
            decision = a if a == b and a != abstain and min(first[a], second[b]) >= MIN_CONFIDENCE else abstain
            count = tasks[rows[id]["task"]]
            count["total"] += 1
            count["same_result"] += a == b
            count["raw_right_both"] += a == b == expected
            if decision == expected:
                count["correct_abstention" if decision == abstain else "correct_fill"] += 1
            else:
                count["missed_fill" if decision == abstain else "wrong_fill"] += 1
    for count in tasks.values():
        total.update(count)
    priority = [total, tasks.get("paper_category", Counter()), tasks.get("paper_type", Counter())]
    score = sum(count["correct_fill"] - 4 * count["wrong_fill"] for count in priority)
    return {"total": total, "tasks": tasks, "score": score}


def no_regression(metrics, baseline):
    for name, old in baseline["tasks"].items():
        new = metrics["tasks"].get(name)
        if (not new or new["total"] != old["total"]
                or new.get("correct_fill", 0) < old.get("correct_fill", 0)
                or new.get("wrong_fill", 0) > old.get("wrong_fill", 0)
                or new.get("correct_abstention", 0) < old.get("correct_abstention", 0)
                or new.get("inference_errors", 0)):
            return False
    return True


def fit(training, validation, valid_rows, token_count, hidden_size, steps, margin=0.0):
    import mlx.core as mx
    import mlx.optimizers as optim

    start = mx.zeros((token_count, hidden_size))
    reports = {"base": validation_metrics(start, validation, valid_rows)}
    reports["base"]["validation_objective"] = float(objective(start, validation, 0.0))
    best = (reports["base"]["score"], -reports["base"]["validation_objective"])
    winner = ("base", start)
    checkpoints = set(CHECKPOINTS) | set(range(400, steps, 400)) | {steps}
    for penalty in PENALTIES:
        weight = start
        optimizer = optim.Adam(learning_rate=LEARNING_RATE)
        optimizer.init({"weight": weight})

        @mx.compile
        def gradient(value):
            return mx.value_and_grad(lambda w: objective(w, training, penalty, margin))(value)

        for step in range(1, steps + 1):
            loss, derivative = gradient(weight)
            weight = optimizer.apply_gradients({"weight": derivative}, {"weight": weight})["weight"]
            mx.eval(weight, optimizer.state, loss)
            if step not in checkpoints:
                continue
            key = f"{penalty}:{step}"
            metrics = validation_metrics(weight, validation, valid_rows)
            metrics["train_objective"] = float(loss)
            metrics["validation_objective"] = float(objective(weight, validation, 0.0))
            reports[key] = metrics
            rating = (metrics["score"], -metrics["validation_objective"])
            if rating > best and no_regression(metrics, reports["base"]):
                best, winner = rating, (key, weight)
            print(key, dict(metrics["total"]), flush=True)
    key, weight = winner
    return weight, {"selected": key, "checkpoints": reports}


def extend_head(ids, weights, previous):
    import mlx.core as mx

    if previous is None:
        return mx.array(ids), weights
    head = mx.load(str(previous))
    frozen_ids = head["ids"].tolist()
    frozen_weights = head["weights"]
    if (len(set(frozen_ids)) != len(frozen_ids) or set(ids).intersection(frozen_ids)
            or frozen_weights.shape != (len(frozen_ids), weights.shape[1])):
        raise ValueError("Frozen answer tokens must be disjoint and from the same base model")
    return mx.array(frozen_ids + ids), mx.concatenate((frozen_weights, weights), axis=0)


def train(args):
    import mlx.core as mx
    import numpy as np
    from mlx_lm import load

    if args.output.exists():
        raise FileExistsError(args.output)
    base_files = sorted(path for path in args.base.iterdir() if path.suffix in {".safetensors", ".json", ".jinja"})
    if not any(file.suffix == ".safetensors" for file in base_files):
        raise ValueError(f"No base weights in {args.base}")
    manifest = json.loads((args.data / "manifest.json").read_bytes())
    dataset = {}
    for split in ("train", "valid", "test"):
        path = args.data / f"{split}.jsonl"
        if file_digest(path) != manifest["splits"][split]["sha256"]:
            raise ValueError(f"{path.name} does not match its manifest")
        if split != "test":
            dataset[split] = path.read_bytes()
    training_rows, skipped = audit_rows(jsonl(dataset["train"]), jsonl(dataset["valid"]))
    if skipped:
        print(f"Excluded {len(skipped)} duplicate synthetic examples", flush=True)
        dataset["train"] = b"".join((json.dumps(row, ensure_ascii=False) + "\n").encode()
                                    for row in training_rows)
    mx.set_default_device(mx.gpu)
    mx.set_cache_limit(512 * 1024 * 1024)
    model, tokenizer = load(str(args.base), trust_remote_code=False)
    if model.model_type != "qwen3_5" or not model.language_model.args.tie_word_embeddings:
        raise ValueError("The answer head expects a tied Qwen3.5 base model")
    model.eval()
    features = {}
    rows = {}
    token_ids = set()
    for split, data in dataset.items():
        samples = jsonl(data)
        rows[split] = {row["id"]: row for row in samples}
        cases = load_cases(args.server.resolve(), data, tokenizer, manifest["decision_contract"])
        if rows[split].keys() != cases.keys() or len(rows[split]) != len(samples):
            raise ValueError(f"Invalid or duplicate {split} case IDs")
        print(f"Encoding {split} prompts", flush=True)
        features[split] = extract_features(model, cases)
        token_ids.update(token for orders in cases.values() for _, candidates, _ in orders for token in candidates)
    hidden_size = model.language_model.args.hidden_size
    del model
    mx.clear_cache()
    ids = sorted(token_ids)
    indices = {id: index for index, id in enumerate(ids)}
    training = feature_blocks(features["train"], rows["train"], indices, training=True)
    validation = feature_blocks(features["valid"], rows["valid"], indices, training=False)
    weight, validation_report = fit(training, validation, rows["valid"], len(ids), hidden_size, args.steps, args.margin)
    ids, weights = extend_head(ids, weight / np.sqrt(hidden_size), args.frozen_head)
    args.output.mkdir()
    mx.save_safetensors(str(args.output / "answer-head.safetensors"), {
        "ids": ids, "weights": weights,
    })
    (args.output / "validation.json").write_text(json.dumps(validation_report, indent=2) + "\n", encoding="utf-8")
    provenance = {
        "dataset": manifest,
        "base": {path.name: file_digest(path) for path in base_files},
        "renderer": file_digest(args.server.resolve()),
        "trainer": file_digest(Path(__file__)),
        "packages": {name: version(name) for name in ("mlx", "mlx-lm", "numpy", "transformers")},
        "steps": args.steps,
        "margin": args.margin,
        "excluded_synthetic_duplicates": skipped,
        "effective_training_rows": len(training_rows),
        "frozen_head": file_digest(args.frozen_head) if args.frozen_head else None,
        "learning_rate": LEARNING_RATE,
        "l2_penalties": PENALTIES,
        "selection": "include base and reject per-task regressions, maximize correct fill minus four times wrong fill, with double weight for paper category and type",
        "selected": validation_report["selected"],
    }
    (args.output / "provenance.json").write_text(json.dumps(provenance, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("data", type=Path)
    parser.add_argument("base", type=Path, help="Local Qwen3.5 MLX base model directory")
    parser.add_argument("output", type=Path, help="New directory for the answer head and training provenance")
    parser.add_argument("--frozen-head", type=Path, help="Existing output rows for tasks with disjoint answer tokens")
    parser.add_argument("--steps", type=int, default=400)
    parser.add_argument("--margin", type=float, default=0.0,
                        help="Training-only target logit penalty, including the abstain class")
    args = parser.parse_args()
    if not 0 <= args.margin <= 5:
        parser.error("margin must be between 0 and 5")
    if args.steps <= 0:
        parser.error("steps must be positive")
    try:
        train(args)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"{error}\n")
