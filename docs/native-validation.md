# Native migration validation

A successful migration can still replay stale context. Use the route matrix to check
conversion and the client probes to check what reaches a model request. This
distinction matters for cross-tool handoffs like those in
[cli-continues](https://github.com/yigitkonur/cli-continues). The approach follows
[session-migrate's native corpus methodology](https://github.com/xhluca/session-migrate/blob/main/docs/native-corpus-validation.md).

## Check a client version

Run the optional helper with Python 3.9 or later. Supply a known version to compare
without starting any program, or give the absolute path of a trusted installation.
The latter runs only the selected executable with `--version` in a temporary home.
Use a version string for project dependencies, Windows command wrappers and
installations that depend on a shell profile. This helper never runs during discovery
or migration.

```sh
python scripts/check_native_versions.py --pi 0.73.1 --omp 18.0.5 --qwen 0.21.13
python scripts/check_native_versions.py --opencode /usr/local/bin/opencode --strict
python -m unittest discover -s scripts -p test_check_native_versions.py
```

| Provider | Baseline | What a match establishes |
| --- | --- | --- |
| Pi | 0.73.1 | Same version as the native resume job. The 0.80.6 format reference still triggers a warning. |
| Oh My Pi | 18.0.5 | Same version as the Windows x64 HTML export check. Model replay remains unverified. |
| Qwen Code | 0.21.13 | Same version as the native resume probe. The 0.22.1 format reference still triggers a warning. |
| OpenCode | 2.4.5 | Same version as the standalone native resume probe. |

The [format references](https://github.com/xhluca/session-migrate/blob/main/docs/format-compatibility.md)
describe another project's checks. Matching a baseline cannot establish that a
particular transcript will resume. Differences print warnings and return success
unless `--strict` is set, in which case the exit code is 1. A failed probe or
unrecognized version returns 2.

## Exercise conversions

```sh
cargo test --locked --all-features --test route_matrix -- --nocapture
cargo test --locked --all-features
```

The matrix uses [synthetic fixtures](../tests/corpus/v1/) and temporary stores.
It exercises the bridge's own readers and writers. A separate
[Pi capture](../tests/native/pi/) records a real client's output.
Preserve the old corpus when adding an incompatible fixture revision.
The main CI workflow runs Rust tests on Windows, Linux and macOS. Windows also tests the session index, Rune layout and motion. Linux checks the embedded browser bundle and exercises the local workbench API.

## Inspect a resumed request

The Linux Pi and Qwen Code jobs use Node 24. To reproduce each one, install the client in
a separate temporary directory and run the probe from the repository root.

```sh
cargo build --locked
PI_TEST=$(mktemp -d)
npm install --prefix "$PI_TEST" --ignore-scripts --no-audit --no-fund @mariozechner/pi-coding-agent@0.73.1
python scripts/verify_pi_resume.py --bridge target/debug/harness-bridge \
  --pi "$PI_TEST/node_modules/@mariozechner/pi-coding-agent/dist/cli.js"
```

The probe uses a loopback model endpoint, checks retained context and verifies
that the native client appends its reply. Dependency installation requires
network access. No paid model call is part of the test.

To capture a fresh Pi fixture with a synthetic conversation, replace
`--bridge target/debug/harness-bridge` with `--capture /tmp/new-pi.jsonl`.
The destination must be a new file. Inspect the sanitized records before
adding them to the corpus.

For Qwen Code, provide the Node executable and the package entry point.
The probe migrates an isolated Codex session, inspects the local request
and checks that the native prompt and reply append to the original file.

```sh
QWEN_TEST=$(mktemp -d)
npm install --prefix "$QWEN_TEST" --ignore-scripts --no-audit --no-fund @qwen-code/qwen-code@0.21.13
python scripts/verify_qwen_resume.py --bridge target/debug/harness-bridge \
  --node "$(command -v node)" --entry "$QWEN_TEST/node_modules/@qwen-code/qwen-code/cli-entry.js"
```

The standalone OpenCode probe creates a native session, migrates it through a
Claude Code transcript, then resumes the new OpenCode session. It checks the
order of the messages sent to a loopback endpoint and exports the continued
session to check that both turns survived.

```sh
python scripts/verify_opencode_resume.py --bridge target/debug/harness-bridge \
  --opencode /absolute/path/to/opencode
```

For Codex, supply a converted plain JSONL rollout and the real executable. The
probe copies the rollout to an isolated home. Add `--resume-first parent.jsonl`
when a child requires its parent. On Windows use `codex.exe` directly so the
server can be stopped cleanly.

```sh
python scripts/verify_codex_resume.py rollout.jsonl --codex /absolute/path/to/codex
```

These checks cover local request construction and persistence. Hosted model
behavior and desktop sidebar registration require separate checks.

## Inspect an Oh My Pi HTML export

The Windows x64 check used Oh My Pi 18.0.5 with a compacted Claude Code fixture
like the one in [the Pi probe](../scripts/verify_pi_resume.py). After migrating
with `--to omp --omp-home <temporary-agent-directory>`, use the reported
transcript path and a fresh HTML destination in an isolated test environment.

```sh
omp --export migrated.jsonl result.html
```

The embedded session data contained the two native messages `summary-01` and
`retained-01` and a separate custom entry. The superseded text `archive-only-01`
was absent from the message entries. This checks what the exporter reads.
No resumed request or new reply was tested for Oh My Pi.
