"""Run the local rule baseline on every sample, without model weights or provider calls."""
import json
import tempfile
from pathlib import Path
from urllib.parse import urlencode

from workflow_journal import ROOT, server


def main():
    documents = ROOT / "examples/documents"
    with tempfile.TemporaryDirectory() as tmp:
        with server(ROOT / "target/debug/wordtts-server", Path(tmp)) as request:
            for path in sorted(documents.rglob("*")):
                if path.suffix.lower() not in {".docx", ".xlsx"} or path.name.startswith("~"):
                    continue
                job = request("/jobs?" + urlencode({"filename": path.name}), path.read_bytes())
                result = request(f"/jobs/{job['id']}/automation")
                facts = {f["key"]: [f["value"], f["confidence"]] for f in result["facts"]
                         if f["key"].startswith("entry.")}
                print(json.dumps(dict(document=str(path.relative_to(documents)), facts=facts),
                                 ensure_ascii=False), flush=True)


if __name__ == "__main__":
    main()
