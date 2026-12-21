# Pi session v3

Captured on Windows with Node 24.19.0 and
`@mariozechner/pi-coding-agent@0.73.1`. The prompt and response are synthetic.
The native client created every record using the loopback server in
`scripts/verify_pi_resume.py`. The capture replaces the temporary working
directory with `/project` and serializes each JSON object on one line.
IDs and timestamps change between runs.

To capture another session, run these commands at the repository root with
a fresh temporary directory in place of `<tmp>`.

```sh
npm install --prefix <tmp> --ignore-scripts --no-audit --no-fund @mariozechner/pi-coding-agent@0.73.1
python scripts/verify_pi_resume.py --pi <tmp>/node_modules/@mariozechner/pi-coding-agent/dist/cli.js --capture <tmp>/session.jsonl
```

For the independent resume test, replace `--capture <tmp>/session.jsonl`
with `--bridge target/debug/harness-bridge` (add `.exe` on Windows).
The test migrates a compacted Claude Code session into a temporary Pi home,
checks which messages Pi sends to the local server, and verifies that Pi
appended the prompt and response while leaving existing records intact.
