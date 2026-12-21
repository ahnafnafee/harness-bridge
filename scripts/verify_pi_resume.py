"""Resume a compacted migration with Pi and verify the request and native append.

Use the pinned Node package as in .github/workflows/ci.yml. No sign-in required.
--capture creates a fresh standalone native fixture instead of migrating.
"""

import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class Stub(BaseHTTPRequestHandler):
    def do_POST(self):
        if self.path != "/v1/chat/completions":
            self.send_error(404)
            return
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.requests.append(request["messages"])
        chunks = []
        for delta, finish in [({"role": "assistant", "content": "probe-reply-01"}, None), ({}, "stop")]:
            chunk = {"id": "probe", "object": "chat.completion.chunk", "model": "probe",
                     "created": 1700000000,
                     "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}
            chunks.append("data: " + json.dumps(chunk))
        body = ("\n\n".join(chunks) + "\n\ndata: [DONE]\n\n").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def migrate(bridge, root, agent, env):
    source = root / "claude"
    directory = source / "projects" / "probe"
    directory.mkdir(parents=True)
    sid = "48e0c49c-c28c-48f3-b250-e306f04b28c3"
    records = [
        {"type": "user", "message": {"role": "user", "content": "archive-only-01"}},
        {"type": "system", "subtype": "compact_boundary"},
        {"type": "user", "isCompactSummary": True,
         "message": {"role": "user", "content": "summary-01"}},
        {"type": "assistant", "message": {"role": "assistant", "content": "retained-01"}},
    ]
    with (directory / f"{sid}.jsonl").open("w", encoding="utf8") as file:
        for i, record in enumerate(records):
            record.update(sessionId=sid, cwd=str(root), timestamp=f"2026-01-01T00:00:0{i}Z")
            print(json.dumps(record), file=file)
    subprocess.run([bridge, "migrate", sid, "--from", "claude", "--to", "pi",
                    "--claude-home", source, "--pi-home", agent, "--codex-home", root / "codex"],
                   env=env, cwd=root, check=True, timeout=30)
    session, = (agent / "sessions").rglob("*.jsonl")
    return session


def check_request(requests, capture):
    messages, = requests
    if "archive-only-01" in json.dumps(messages):
        raise ValueError("Pre-compaction history leaked into the request")
    expected = [] if capture else [("user", "summary-01"), ("assistant", "retained-01")]
    expected.append(("user", "probe-user-01"))
    dialogue = [m for m in messages if m["role"] not in ("system", "developer")]
    if len(dialogue) != len(expected):
        raise ValueError("Unexpected message count")
    for message, (role, marker) in zip(dialogue, expected):
        if message["role"] != role or json.dumps(message["content"]).count(marker) != 1:
            raise ValueError(f"Expected {role} message with {marker}")


def probe(args, root, server):
    agent = root / "agent"
    agent.mkdir()
    config = {"providers": {"loopback": {
        "api": "openai-completions", "apiKey": "dummy", "models": [{"id": "probe"}],
        "baseUrl": f"http://127.0.0.1:{server.server_port}/v1",
    }}}
    (agent / "models.json").write_text(json.dumps(config), encoding="utf8")
    env = {k: os.environ[k] for k in ("PATH", "SYSTEMROOT", "COMSPEC", "PATHEXT") if k in os.environ}
    env.update(HOME=str(root), USERPROFILE=str(root), PI_CODING_AGENT_DIR=str(agent),
               PI_OFFLINE="1", TMP=str(root), TEMP=str(root), TMPDIR=str(root))
    cli = ["node", args.pi.resolve()]
    version = subprocess.check_output(cli + ["--version"], cwd=root, env=env, text=True, stderr=subprocess.STDOUT, timeout=30).strip()
    if version != "0.73.1":
        raise ValueError(f"Unexpected Pi version {version}")
    previous = b""
    if not args.capture:
        session = migrate(args.bridge.resolve(), root, agent, env)
        previous = session.read_bytes()
        cli.extend(["--session", session])
    subprocess.run(cli + ["--offline", "--no-tools", "--no-skills", "--no-context-files",
                          "--no-extensions", "--no-themes", "--no-prompt-templates",
                          "--provider", "loopback", "--model", "probe", "--print", "probe-user-01"],
                   cwd=root, env=env, stdin=subprocess.DEVNULL, check=True, timeout=60)
    check_request(server.requests, args.capture)
    if args.capture:
        session, = (agent / "sessions").rglob("*.jsonl")
    data = session.read_bytes()
    if not data.startswith(previous):
        raise ValueError("Pi changed existing session records")
    rows = [json.loads(line) for line in data[len(previous):].splitlines() if line.strip()]
    user, reply = [row["message"] for row in rows if row["type"] == "message"]
    if (user["role"] != "user" or "probe-user-01" not in json.dumps(user["content"])
            or reply["role"] != "assistant" or reply["stopReason"] != "stop"
            or reply["content"][0]["text"] != "probe-reply-01"):
        raise ValueError("Native turn did not append successfully")
    if args.capture:
        rows[0]["cwd"] = "/project"
        with args.capture.open("x", encoding="utf8", newline="\n") as file:
            for row in rows:
                print(json.dumps(row, separators=(",", ":")), file=file)
    print(f"Pi {version} request and native turn verified")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pi", required=True, type=Path, help="Path to dist/cli.js")
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--bridge", type=Path)
    action.add_argument("--capture", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp, ThreadingHTTPServer(("127.0.0.1", 0), Stub) as server:
        server.requests = []
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            probe(args, Path(temp), server)
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    main()
