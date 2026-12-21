"""Measure first-page and full-scan API latency on a synthetic local library.

Run against a web-ui build. Optionally pass --baseline pointing at an older
unpaged build for a same-fixture comparison. This measures localhost request
latency, including JSON decoding and polling, not browser rendering time.
"""

import argparse
import json
import os
from pathlib import Path
import tempfile
import time

from verify_workbench import catalog_after_scan, isolated_homes, workbench


def write_claude(folder, project, n):
    sid = f"quick-{n:04}"
    record = {"type": "user", "uuid": "prompt", "parentUuid": None,
              "sessionId": sid, "timestamp": "2026-11-08T10:00:00Z", "cwd": str(project),
              "message": {"role": "user", "content": f"Early sample {n:04}"}}
    (folder / f"{sid}.jsonl").write_text(json.dumps(record) + "\n", encoding="utf-8")


def populate(root, homes, count):
    early = homes["claude"] / "projects/demo"
    late = homes["pi"] / "sessions/demo"
    early.mkdir(parents=True)
    late.mkdir(parents=True)
    for n in range(125):
        write_claude(early, root / "primary", n)
    # Separate sessions, multiple projects, deterministic ordering, realistic
    # transcript bodies. The body must not appear in any catalog response.
    for n in range(count):
        date = f"2025-06-{n % 28 + 1:02}T01:00:00Z"
        header = {"type": "session", "version": 3, "id": f"bulk-{n:06}", "timestamp": date,
                  "cwd": str(root / f"project-{n % 4}")}
        user = {"type": "message", "id": "a", "parentId": None, "timestamp": date,
                "message": {"role": "user", "content": f"Late sample {n:06}"}}
        reply = {"type": "message", "id": "b", "parentId": "a", "timestamp": date,
                 "message": {"role": "assistant", "content": [{"type": "text",
                              "text": "transcript-only " * 512}]}}
        (late / f"{n}.jsonl").write_text(
            "".join(json.dumps(row) + "\n" for row in (header, user, reply)), encoding="utf-8")


def benchmark(bridge, homes, root, count):
    with workbench(bridge, homes) as (_, api):
        start = time.perf_counter()
        deadline = start + 120
        first = None
        filters = {}
        while True:
            response = api("/api/catalog", filters)
            rows = response["catalog"]["sessions"]
            assert len(rows) == min(50, response["total"])
            assert "transcript-only" not in json.dumps(response)
            now = time.perf_counter()
            if first is None and len(rows) == 50:
                first = now - start
                assert response["scanning"], "scan finished before first page; increase --count"
                # Interact with already available records while another source scans.
                partial = api("/api/catalog", {"source": rows[0]["provider"], "query": rows[0]["id"]})
                assert partial["scanning"], "filter blocked on full scan; try a larger fixture"
                assert partial["catalog"]["sessions"][0]["id"] == rows[0]["id"]
                interaction = time.perf_counter() - now
                # Keep a search active while the remaining transcript files arrive.
                filters = {"query": "Late sample", "source": "pi"}
            if not response["scanning"]:
                total = now - start
                break
            if now >= deadline:
                raise TimeoutError("library discovery did not complete")
            time.sleep(.01)
        assert first is not None and first < total
        assert response["total"] == count
        assert response["completed"] == response["provider_count"]
        print(f"{count + 125} sessions: first 50 in {first:.3f}s, early filter {interaction:.3f}s, "
              f"full scan {total:.3f}s (10 ms polling)")

        def query(**options):
            result = api("/api/catalog", options)
            assert not result["scanning"] and result["revision"] == response["revision"]
            assert result["page_size"] == 50
            return result

        assert query()["total"] == count + 125
        seen = []
        for page in range(3):
            part = query(source="claude", page=page, sort="Title A–Z")
            assert part["page"] == page and part["total"] == 125
            assert part["folders"] == [str(root / "primary")]
            seen.extend(s["id"] for s in part["catalog"]["sessions"])
        assert seen == [f"quick-{i:04}" for i in range(125)]
        oldest = query(source="pi", sort="Oldest first")
        assert oldest["total"] == count
        stamps = [s["updated_ms"] for s in oldest["catalog"]["sessions"]]
        assert stamps == sorted(stamps)
        assert query(source="pi", folder=str(root / "project-0"))["total"] == (count + 3) // 4
        late = query(query=f"LATE {count - 1:06}")
        assert late["total"] == 1 and late["catalog"]["sessions"][0]["id"] == f"bulk-{count - 1:06}"

        # A new file remains invisible until refresh. Repeated searches must
        # reuse the same scan, including when their result sets are empty.
        write_claude(homes["claude"] / "projects/demo", root / "primary", 125)
        assert query(query="quick-0125")["total"] == 0
        assert query(source="claude")["total"] == 125
        api("/api/catalog", {"refresh": True})
        assert catalog_after_scan(api, query="quick-0125")["total"] == 1
        print("PASS: progressive discovery, paging, filtering, sorting and explicit refresh")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bridge", type=Path, default=Path("target/debug/harness-bridge.exe"
                                                            if os.name == "nt" else "target/debug/harness-bridge"))
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--count", type=int, default=5000, help="Pi sessions in addition to 125 Claude sessions")
    args = parser.parse_args()
    if args.count < 50:
        parser.error("--count must be at least 50")
    with tempfile.TemporaryDirectory(prefix="bridge-lazy-") as temporary:
        root = Path(temporary)
        homes = isolated_homes(root)
        populate(root, homes, args.count)
        if args.baseline:
            with workbench(args.baseline.resolve(), homes) as (_, api):
                start = time.perf_counter()
                result = api("/api/catalog")
                elapsed = time.perf_counter() - start
                assert len(result["catalog"]["sessions"]) == args.count + 125
                print(f"Unpaged baseline: {elapsed:.3f}s for all {args.count + 125} sessions")
        benchmark(args.bridge.resolve(), homes, root, args.count)


if __name__ == "__main__":
    main()
