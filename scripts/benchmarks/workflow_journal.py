"""Measure local workflow latency on isolated data. Run after building wordtts-server."""

import argparse
import hashlib
import http.client
import io
import json
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import tempfile
import time
from contextlib import contextmanager
from urllib.parse import urlencode
import uuid
import zipfile

ROOT = Path(__file__).resolve().parents[2]
DOCUMENT = ROOT / "examples/documents/佛山七上U6（综合）(1).docx"
VOICE = "xunfei:common:10001009"
PAGE_SIZE = 128


@contextmanager
def server(binary, directory):
    endpoint = directory / "endpoint.json"
    endpoint.unlink(missing_ok=True)
    env = dict(os.environ, WORDTTS_DATA_DIR=str(directory))
    with subprocess.Popen([binary], env=env, stdout=subprocess.DEVNULL) as process:
        try:
            for _ in range(2000):
                if endpoint.is_file():
                    break
                if process.poll() is not None:
                    raise RuntimeError("Local server stopped")
                time.sleep(.01)
            info = json.loads(endpoint.read_bytes())
            host, port = info["address"].rsplit(":", 1)
            if host != "127.0.0.1":
                raise ValueError("Expected a loopback endpoint")
            connection = http.client.HTTPConnection(host, int(port), timeout=120)

            def request(path, payload=None):
                headers = {"Authorization": "Bearer " + info["token"]}
                if payload is not None:
                    if isinstance(payload, bytes):
                        headers["Content-Type"] = "application/octet-stream"
                    else:
                        headers["Content-Type"] = "application/json"
                        payload = json.dumps(payload).encode()
                method = "GET" if payload is None else "POST"
                connection.request(method, "/api/v1" + path, payload, headers)
                response = connection.getresponse()
                data = response.read()
                if not 200 <= response.status < 300:
                    raise RuntimeError(f"{path} returned {response.status}: {data[:300]}")
                return data if path.startswith("/collection/exports/") else json.loads(data)

            try:
                request("/health")
                yield request
            finally:
                connection.close()
        finally:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()


def seed(directory, count):
    """Use deterministic configuration events without making thousands of fsync calls."""
    context = hashlib.sha256(b"{}").hexdigest()
    (directory / "automation-context").mkdir()
    (directory / "automation-context" / f"{context}.json").write_bytes(b"{}")
    history = directory / "automation-history"
    history.mkdir()
    pages = []
    tail = []
    for i in range(count):
        tail.append(dict(id=str(uuid.UUID(int=i + 1)), at_ms=i, run_id=None, job_version=1,
                         audio_revision=0, event="configuration", context=context, input_version=i))
        if len(tail) == PAGE_SIZE:
            data = json.dumps(dict(commands={}, results={}, events=tail)).encode()
            digest = hashlib.sha256(data).hexdigest()
            (history / f"{digest}.json").write_bytes(data)
            pages.append(dict(sha256=digest, count=len(tail)))
            tail = []
    state = dict(seq=count, run=None, draft=None, draft_revision=0)
    journal = dict(schema_version=2, state=state, pages=pages, commands={}, results={}, events=tail)
    (directory / "automation.json").write_text(json.dumps(journal), encoding="utf-8")


def measured(action):
    start = time.perf_counter_ns()
    result = action()
    return result, (time.perf_counter_ns() - start) / 1e6


def benchmark(binary, source, directory, count):
    job = source.name
    target = directory / "jobs" / job
    shutil.copytree(source, target)
    shutil.copyfile(source.parents[1] / "xunfei-voices.json", directory / "xunfei-voices.json")
    seed(target, count)
    route = f"/jobs/{job}/workflow"
    writes = []
    ids = []
    with server(binary, directory) as request:
        def poll():
            state = request(route)
            if state["seq"] != count or "plan" not in state["actions"]:
                raise ValueError("Unexpected workflow state")

        _, first = measured(poll)
        polls = sorted(measured(poll)[1] for _ in range(200))
        for _ in range(12):
            command = dict(id=str(uuid.uuid4()), field="voice.默认女声", before=None, after=VOICE)
            ids.append(command["id"])
            _, elapsed = measured(lambda: request(route + "/voice-choice", command))
            writes.append(elapsed)
        first_command = dict(command, id=ids[0])
        request(route + "/voice-choice", first_command)
        request(route + "/voice-choice", command)
        export, elapsed = measured(lambda: request("/collection/export?full=true", {}))
        payload = request("/collection/exports/" + export["id"])
        with zipfile.ZipFile(io.BytesIO(payload)) as archive:
            name = f"jobs/{job}/automation.json"
            data = archive.read(name)
            manifest = json.loads(archive.read("manifest.json"))
            entry = next(f for f in manifest["files"] if f["name"] == name)
            if entry["bytes"] != len(data) or entry["sha256"] != hashlib.sha256(data).hexdigest():
                raise ValueError("Journal does not match the export manifest")
            journal = json.loads(data)
            coverage = json.loads(archive.read("training/coverage.json"))["tasks"][0]["coverage"]
            if journal["pages"] or coverage["events"] != len(journal["events"]):
                raise ValueError("Exported journal and training coverage disagree")
            if (len(journal["events"]) != count + len(ids)
                    or [e["id"] for e in journal["events"][-len(ids):]] != ids):
                raise ValueError("Missing, duplicated or reordered events")
    with server(binary, directory) as request:
        request(route + "/voice-choice", first_command)
        request(route + "/voice-choice", command)
        if request(route)["seq"] != count + len(ids):
            raise ValueError("Repeated request was not idempotent after restart")
    print(f"{count:>5} | {first:8.3f} | {polls[189]:8.3f} | {writes[0]:8.3f} | "
          f"{statistics.median(writes[1:]):8.3f} | {elapsed:8.3f}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--server", type=Path, default=ROOT / "target/debug/wordtts-server")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        voices = [dict(id=VOICE, name="英语-Amanda", locale="en-US", language="english",
                       gender="female", tags=["英语", "女声"])]
        (root / "xunfei-voices.json").write_text(json.dumps(dict(version=4, voices=voices)))
        with server(args.server.resolve(), root) as request:
            job = request("/jobs?" + urlencode({"filename": DOCUMENT.name}), DOCUMENT.read_bytes())
        print("Events | 1st read | read P95 | 1st save | save P50 | export (ms)")
        for count in (10, 127, 1000, 10000):
            benchmark(args.server.resolve(), root / "jobs" / job["id"], root / str(count), count)


if __name__ == "__main__":
    main()
