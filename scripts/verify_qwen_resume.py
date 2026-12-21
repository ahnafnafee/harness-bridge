"""Resume an isolated Codex migration with Qwen Code and a localhost model.

Supply the actual Node executable and @qwen-code/qwen-code/cli-entry.js.
No user settings, authentication environment or project files are required.
"""

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading

from verify_portable_transfer import message, record, rows

VERSION = "0.21.13"
PROMPT = "hb-next-prompt"
REPLY = "hb-local-reply"


class Stub(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        if self.path != "/v1/chat/completions":
            self.send_error(404)
            return
        payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.requests.append(payload["messages"])
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for delta, finish in [({"role": "assistant", "content": REPLY}, None), ({}, "stop")]:
            chunk = {"id": "chatcmpl-local", "object": "chat.completion.chunk",
                     "model": "local-test", "created": 1780000000,
                     "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}
            self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
        self.wfile.write(b"data: [DONE]\n\n")


def verify(args, root, server):
    home = root / ".qwen"
    home.mkdir()
    work = root / "work"
    work.mkdir()
    url = f"http://127.0.0.1:{server.server_port}/v1"
    settings = {
        "general": {"disableAutoUpdate": True, "disableUpdateNag": True},
        "security": {"auth": {"selectedType": "openai"}},
        "modelProviders": {"openai": [{"id": "local-test", "envKey": "HB_LOCAL_KEY", "baseUrl": url}]},
        "model": {"name": "local-test"},
        "telemetry": {"enabled": False},
    }
    (home / "settings.json").write_text(json.dumps(settings), encoding="utf-8")
    env = {k: os.environ[k] for k in ("PATH", "SYSTEMROOT", "COMSPEC", "PATHEXT") if k in os.environ}
    for key in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP", "TMPDIR",
                "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME"):
        env[key] = str(root)
    env.update(HB_LOCAL_KEY="local", OPENAI_BASE_URL=url, NO_PROXY="127.0.0.1,localhost",
               HTTP_PROXY="http://127.0.0.1:1", HTTPS_PROXY="http://127.0.0.1:1", CI="true")

    def run(*cmd):
        result = subprocess.run(cmd, cwd=work, env=env, stdin=subprocess.DEVNULL, capture_output=True,
                                text=True, encoding="utf-8", errors="replace", timeout=45)
        if result.returncode:
            raise RuntimeError(result.stderr or result.stdout)
        return result.stdout

    client = (args.node.resolve(), args.entry.resolve())
    version = run(*client, "--version").strip()
    if version != VERSION:
        raise RuntimeError(f"Expected Qwen Code {VERSION}, found {version}")

    source = root / "codex"
    session = "00000000-0000-7000-8000-000000000001"
    rows(source / f"sessions/rollout-2026-10-09T00-00-00-{session}.jsonl", [
        record({"id": session, "timestamp": "2026-10-09T00:00:00Z", "cwd": str(work),
                "originator": "Codex Desktop"}, "session_meta"),
        record(message("hb-superseded")),
        record({"message": "", "replacement_history": [message("hb-retained")]}, "compacted"),
        record(message("hb-answer", "assistant")),
    ])
    outcome = json.loads(run(args.bridge.resolve(), "migrate", session, "--from", "codex",
                             "--codex-home", source, "--to", "qwen", "--qwen-home", home))
    transcript = Path(outcome["location"])
    before = transcript.read_bytes()
    run(*client, "--resume", outcome["native_id"], "-p", PROMPT)
    matching = [messages for messages in server.requests if PROMPT in json.dumps(messages)]
    if not matching:
        raise RuntimeError("No resumed model request")
    messages = matching[0]
    evidence = [(m["role"], marker) for m in messages
                for marker in ("hb-retained", "hb-answer", PROMPT, "hb-superseded")
                if marker in json.dumps(m["content"])]
    if evidence != [("user", "hb-retained"), ("assistant", "hb-answer"), ("user", PROMPT)]:
        raise RuntimeError(f"Unexpected model history: {evidence}")
    after = transcript.read_bytes()
    if not after.startswith(before):
        raise RuntimeError("Original history changed")
    appended = [json.loads(line) for line in after[len(before):].splitlines() if line.strip()]
    turns = [(row["type"], part.get("text")) for row in appended
             if row.get("sessionId") == outcome["native_id"] and row["type"] in ("user", "assistant")
             for part in row["message"]["parts"] if part.get("text")]
    if turns != [("user", PROMPT), ("assistant", REPLY)]:
        raise RuntimeError("Expected a new prompt and assistant reply in the migrated transcript")
    print(f"Qwen Code {version} resumed retained context and appended the localhost reply")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--node", required=True, type=Path)
    parser.add_argument("--entry", required=True, type=Path)
    parser.add_argument("--bridge", required=True, type=Path)
    with tempfile.TemporaryDirectory() as folder, ThreadingHTTPServer(("127.0.0.1", 0), Stub) as server:
        server.requests = []
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            verify(parser.parse_args(), Path(folder), server)
        finally:
            server.shutdown()
