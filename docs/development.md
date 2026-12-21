# Development

`harness-bridge` is a Rust CLI with provider-specific native readers and writers. Keep format details inside the relevant provider and use the shared session model for data that crosses provider boundaries.

## Code layout

| Module | Responsibility |
| :-- | :-- |
| `src/main.rs` | Entry point and error reporting. |
| `src/lib.rs`, `src/app.rs` | Shared application operations, provider catalog, session inspection and immutable preview/confirmation plans. |
| `src/tui.rs` | Optional terminal workbench, Unicode text entry, background operations and terminal restoration. |
| `src/web_ui.rs`, `src/web/` | Optional loopback browser server and embedded interface. |
| `src/web_ui/catalog.rs` | Background discovery, in-memory session index and paginated browser queries. |
| `ui/` | Rune layout and motion code compiled separately to WebAssembly. |
| `src/cli.rs` | Command parsing, query resolution, and migration orchestration. |
| `src/family.rs` | Family discovery, translated parent ids, whole-family conversion preflight and writes. |
| `src/portable.rs` | Versioned portable JSON, checksums, family validation, and a file-backed import source. |
| `src/portable/tests.rs` | Portable fidelity, corrupt-file handling, context preflight, pruning, and receiver placement checks. |
| `src/resume.rs` | Shared context-size preflight and explicit output pruning. |
| `src/ir.rs` | Sessions, events, discovery references, and write options/results. |
| `src/util.rs` | Shared paths, ids, timestamps, compression, and format helpers. |
| `src/providers/mod.rs` | Provider interface, construction, import ledger, and git metadata. |
| `src/providers/dsh.rs` | DSH discovery, native writes, and preset copies. |
| `src/providers/dsh/context.rs` | DSH archive decoding and ordered model-context replay. |
| `src/providers/codex.rs` | Codex discovery, reading, and rollout/turn assembly. |
| `src/providers/codex/response.rs` | Native response-item encoding shared by the transcript and resume checkpoint. |
| `src/providers/{claude,codex,zcode}/context.rs` | Source-native checkpoint reconstruction. |
| `src/providers/codex/registry.rs` | Desktop sidebar, SQLite thread registration, and ledger updates. |
| `src/providers/codex/tests.rs` | DSH-to-Codex conversion regression coverage. |
| `src/providers/{claude,zcode,agy}.rs` | Other providers' native formats and registration. |
| `src/providers/qoder.rs`, `src/providers/qoder/` | Qoder CLI branch/context handling, native writer, IDE transcript reader and read-only desktop history. |
| `src/providers/pi.rs` | Pi and Oh My Pi session trees. |
| `src/providers/qwen.rs` | Qwen Code project transcripts. |
| `src/providers/opencode.rs` | OpenCode SQLite store. |
| `src/providers/web/mod.rs` | Web export detection, the read-only web provider, attachment references and copies, and the event builder that keeps tool calls and results paired. |
| `src/providers/web/export.rs` | Zip, folder and single-file access to an export. |
| `src/providers/web/{chatgpt,claude_web,gemini_web}.rs` | Each web app's export records and visible-branch conversion. |
| `src/providers/web/tests/` | Fixture exports for all three apps, read as folders and as zips. |
| `scripts/verify_codex_resume.py` | Isolated end-to-end Codex resume probe. |
| `scripts/verify_portable_transfer.py` | CLI export/move/import/read-back matrix for Codex, Claude Code, DSH and ZCode, with native Codex continuation probes. |

## Context and transcript fidelity

`Session.events` contains the full normalized archive. `Session.resume_events` is optional and contains the source's retained model context after replacement and pruning. Keeping these separate prevents display history from accidentally becoming the entire next model request.

DSH replacement bounds refer to positions in the current context surface. A newer summary can precede an older retained message, so sorting or deleting by numeric sequence range is incorrect. Replay the operations in log order, splice between the referenced positions, and restore tool calls for surviving results. Invalid or unsupported operations fail conversion rather than silently replaying superseded history.

Claude's latest boundary retains its summary, declared preserved records, and later messages. Codex reads plaintext replacement histories; opaque checkpoints require explicit recovery on import/migration but do not block readable archive export. ZCode respects persisted summaries and provider visibility. Codex writes retained events into a native `compacted.payload.replacement_history`, while the visible rollout still contains the full converted archive. A compaction summary that a source kept as text becomes a `[compacted context]` user message in the rollout and in the replacement history. Other writers use their native checkpoint/visibility mechanisms; agy uses retained text turns plus a separate normalized archive.

The shared size policy checks serialized normalized event characters before writing. Pruning is opt-in, preserves protected text and tool arguments, and never changes the archive. It is not a token estimate. Family tests cover nested parent links, deterministic reimports, native Codex registration, both ZCode parent schemas, and preflight failures leaving the destination unwritten. Temporary Claude homes must never register sessions in the user's real desktop sidebar.

Portable exports serialize that same model into the [portable format](portable-format.md), preserving archive/context separation without applying a destination budget. Files with unavailable context use version 2 and retain a reason plus any readable checkpoint items as a recovery seed. `--rebuild-resume-context` reconstructs from that seed or the readable archive, adds a notice, and preflights the entire family before writes. Unknown/malformed active items remain hard errors. Loading validates the raw payload checksum before deserializing it, then validates the complete family. A read-only in-memory provider exposes those sessions to the existing family pipeline, so the receiving PC never opens source stores. Receiver-generated parent placement metadata takes precedence over historical migration metadata.

## Local validation

Run `cargo test --locked --test route_matrix` for cross-provider conversions in temporary stores. A successful read-back checks the bridge reader and writer together. To check what a client actually sends after resuming, see [native validation](native-validation.md).

```sh
cargo fmt --all -- --check
cargo test --locked
cargo build --locked
```

Check the optional interfaces and the command-only configuration too:

```sh
cargo test --locked --all-features
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo check --locked --no-default-features
cargo check --locked --no-default-features --features web-ui
node --input-type=module --check < src/web/boot.js
node --input-type=module --check < src/web/flows.js
cargo +stable test --locked --manifest-path ui/Cargo.toml
python scripts/build_ui.py --check
```

`tui` is enabled by default. The optional `web-ui` feature embeds a local HTTP server and the browser application. The conversion library requires neither interface.

### Browser architecture

The browser renders native HTML controls. In `src/web/`, `index.html` and `host.css` define the Material 3 Expressive shell, `boot.js` manages the library, and `flows.js` and `flows.css` handle transfer dialogs and forms. The executable serves Google Sans and provider logos locally. See the [asset inventory](../assets/README.md) and [component notices](../assets/licenses/README.md).

The browser requests a page of up to 50 sessions with `POST /api/catalog`. Up to four workers scan providers concurrently and send batches of session metadata to the HTTP thread, which owns the in-memory index. The browser polls for progress and can display and inspect results while discovery continues. The server filters and sorts the available records before selecting the requested page.

Paging and search reuse the index. **Refresh**, a change to source locations or a session write invalidates it. External changes become visible after a rescan. Inspection, previews and portable exports resolve the selected provider and id against the index before reading the session. Inspection responses include structured role and text excerpts alongside the plain excerpt used by the terminal.

The separate Rust crate in `ui/` uses `rune-layout` to size the navigation, library and details panes and `rune-motion` to sample a spring for transitions. The JavaScript bindings and compressed WebAssembly module live in `src/web/rune/`.

The checked-in JavaScript bindings and compressed WebAssembly module allow a stable Rust installation to build the browser feature. `build.json` records source and artifact checksums; the browser-feature Rust tests reject stale bundles. To rebuild after changing frontend Rust code, install the pinned toolchain and matching binding generator, then run:

```sh
rustup toolchain install nightly-2026-10-15 --profile minimal --target wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.127 --locked
python scripts/build_ui.py
```

The script also accepts `--wasm-bindgen <executable>`. The server sends the module with `application/wasm` and gzip encoding. Its content policy permits WebAssembly compilation and limits scripts and connections to the same origin. See [browser requirements](interfaces.md#local-browser-interface).

`app::TransferPlan` captures a portable source snapshot, preflights the whole family, records destination artifact stamps, and writes that snapshot only after confirmation. Browser plans are single-use and expire; source-location changes invalidate them. The server enforces loopback Host/Origin checks, per-run access keys on reads and writes, bounded JSON bodies, and restrictive asset policies. It does not expose a general file server.

Exercise real CLI/UI operations against temporary stores, including access checks, preview immutability, single-use confirmation, portable export/import and settings invalidation:

```sh
cargo build --locked --all-features
python scripts/verify_workbench.py --bridge target/debug/harness-bridge
```

Use `target/debug/harness-bridge.exe` on Windows. Optionally pass `--qoder <executable-or-qodercli.js>` to check that Qoder's own `--list-sessions` recognizes the generated transcript. The verified official npm Qoder CLI 1.1.85 listed it successfully; an unauthenticated resume probe stopped at Qoder's sign-in requirement. This is a native discovery check, not authenticated continuation or model generation. No source credentials are copied and no model requests are made. IDE hook-transcript fixtures follow the [documented format](https://docs.qoder.com/extensions/hooks#transcript-file-format); desktop database tests use an isolated schema fixture. Windows desktop data was also inspected read-only. Other platforms' desktop layouts and versions need explicit fixtures before widening compatibility claims.

Use throwaway destination stores while investigating malformed conversions. Source stores must remain untouched. A dry run performs conversion but cannot verify whether the target app will load or resume the result.

For a real isolated Codex write:

1. Create a test home with a `sessions` directory.
2. Copy a top-level Codex Desktop rollout there as a template. It must contain Desktop session metadata and a turn context.
3. Run the migration with `--codex-home` pointing at that test home.
4. Probe the generated rollout with the actual Codex executable.

For example, after preparing the template:

```powershell
harness-bridge migrate "<id-prefix>" --from dsh --to codex --codex-home "C:\Temp\hb-test"
python scripts/verify_codex_resume.py "C:\Temp\hb-test\sessions\YYYY\MM\DD\rollout-....jsonl" --codex "C:\path\to\codex.exe"
```

The Python probe uses only the standard library. It copies the rollout into a separate temporary home, initializes the real app-server, resumes the thread, pages displayed turns, and starts a turn against a local Responses API stub. It checks the actual next request size and successful turn completion without credentials or remote model calls.

Current app-server builds enforce a saved chat's provider identity. The probe retags only the disposable copy's session metadata to its loopback provider; transcript and retained-context items, and the original rollout, remain unchanged. This tests replay and continuation through a local stub rather than switching a live chat between remote providers.

`--max-input-chars` sets the stub's input limit; the default is 1,000,000 characters. `--timeout` bounds the probe, and `--codex` selects the executable. Pass the real `codex.exe` on Windows and not a `.cmd` wrapper, because the wrapper leaves the app-server running when the probe stops it, and that process then holds the temporary folder. `--resume-first <parent rollout>` loads a parent thread before the probed child. This is a replay and request-shape check, not a tokenizer estimate or a guarantee that every remote model configuration accepts the context.

The app-server resumes a child thread by itself only when the rollout holds a native checkpoint. The Codex writer adds that checkpoint when the source has a compaction summary or reasoning. Without it, the app-server answers `cannot resume an unloaded multi-agent v2 sub-agent through its parent`, also for a child rollout that Codex wrote.

Exercise encrypted-checkpoint export, transfer to a separate receiving home, import and native read-back through all 16 pairs of Codex, Claude Code, DSH and ZCode:

```powershell
python scripts/verify_portable_transfer.py --bridge "target\debug\harness-bridge.exe" --codex "C:\path\to\codex.exe"
```

The script checks nested saved children, archive preservation, unavailable-context guards, context budgets, explicit recovery/pruning, dry runs and native Codex tool continuations. `--source-rollout <path>` additionally copies an actual encrypted Codex session read-only into an isolated source home, then exports, imports and probes that copy. No remote models are called, and agy is outside this end-to-end matrix.

## Release packaging

The release workflow builds Windows x64, Linux x64 and macOS Apple Silicon with both interfaces. Each runner tests the Rust library, then verifies the packaged archive's checksum, contents, executable architecture and version. The extracted executable also runs the workbench API probe against temporary stores; its served icon and fonts must match the packaged files.

The App version workflow checks pushes and merges to `main` for changes to the application, its dependencies, or bundled assets. It applies the highest Conventional Commit bump since the last version commit. A breaking change bumps the major version, a feature bumps the minor version, and other app changes bump the patch version. Documentation and workflow changes alone leave the version unchanged. Each bump updates the app entries in `Cargo.toml` and `Cargo.lock` together.

Every push to `main`, including a merge, also checks whether the resulting package version needs a release. App version creates the annotated tag and explicitly dispatches Release for that tag because pushes made with the workflow token do not trigger tag workflows. A later push can pick up an untagged version. Handwritten notes in `docs/releases/v<version>.md` are optional. Without them, the archive links to the GitHub release.

Release publishes the tag after all three platform builds pass, the checksums verify and the draft contains exactly the expected downloads. A rerun skips an already public release. A later push to main retries a failed tag build using the current workflow and the original tagged source. For manual recovery on main, supply the existing tag as `publish_tag`. Leave that field empty on a branch for verification only. Its optional version input must match the checked-out package.

To verify a downloaded archive locally, use Python 3.12 or newer:

```sh
python scripts/verify_release.py harness-bridge-v0.5.2-x86_64-pc-windows-msvc.zip --version 0.5.2 --checksums sha256sums.txt --smoke
```

Select the archive for your platform when using `--smoke`. Omit that flag to check another platform's archive without executing it. The binary itself does not require Python.

## Provider changes

Implement `Provider::discover`, `read`, and `write`, then add construction in `provider_named`. Preserve native timestamps, message roles, and tool pair ids where supported. Document records the target cannot represent instead of claiming universal losslessness.

Keep serialization and registration concerns local to each provider. Extract a helper when it removes duplicated format logic or makes an independently complex operation easier to inspect; avoid creating a new abstraction for every record type.

Web exports are read-only sources; their formats live in `src/providers/web`. Exports change without notice, so when an app ships a new layout or record type, add a fixture for that shape to the format's test file before changing the parser. Every conversion must keep a tool result directly behind its call, because every writer rejects unpaired results.

For agy's protobuf fallback reader, the [community format notes](https://gist.github.com/ArcticWinterSturm/718637afb3094814a94dc77261e0b5e0) describe the step map used by the implementation.

The agy reader takes turns from the full transcript under `brain/<id>/.system_generated/logs/` and uses the protobuf decode only when the transcripts are missing. The full transcript keeps the `thinking` text of each response, which becomes a reasoning event. Each tool result is paired with the call that the conversation db names for that step. A checkpoint record is completed from the `session_summary` of its step, a checkpoint without a summary adds no event, and the events from the last checkpoint with a summary form the retained context. The first `workspace_uris` entry of the index becomes the session folder (`file:///e%3A/Projects/App` is `E:\Projects\App` on Windows). Children come from the `parent_conversation_id` column of the index, and the reader lists both stores the same way. The writer follows the schemas that `agy.exe` embeds (`gemini_coder.Step` with the `exa.cortex_pb.CortexStep*` bodies): one user step and one planner step for each turn, an imported tool call as a generic `call_mcp_tool` step with its result, and `pragma user_version = 1` on every conversation db, which Antigravity requires before it opens the file.
