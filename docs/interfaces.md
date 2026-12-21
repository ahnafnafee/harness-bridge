# Interactive interfaces

The default build includes a terminal library with source filters, search, conversation excerpts, migration previews, and portable file import/export. Source reads and conversions run in the background. The terminal uses your existing font and colors.

```sh
harness-bridge
harness-bridge tui --provider qoder
```

| Key | Action |
| :-- | :-- |
| `↑` / `↓`, `j` / `k` | Select a conversation. |
| `Tab`, `←` / `→` | Change the source filter. |
| `/` | Search title, id, provider and folder. |
| `Enter` | Configure and preview a migration. |
| `v`, `e`, `i` | Read an excerpt, export a portable file, or import one. |
| `r`, `?`, `q` | Refresh, show keyboard help, or quit. |

Within a form, Tab changes fields, arrow keys change the destination or text cursor, and Space toggles an option. Enter prepares a preview without writing. Read the destination and conversion notes, then press **w** to write. Esc returns to the form. Text inputs support Unicode, paste, Home/End, Delete, and Ctrl+U to clear.

Pass `--export <path>` to browse a web chat data export. Home override flags work in both interfaces and regular commands. The bare command opens the terminal interface only when both input and output are interactive; otherwise it prints help.

## Local browser interface

Build with the optional feature:

```sh
cargo install --locked --path . --features web-ui
harness-bridge ui --open
```

The browser interface is written in Rust using [GPUI Kit](https://gpui-kit.com/) and rendered through WebAssembly. It opens a full-width session library with source and project filters, search, and date/title sorting. Selecting a session opens its transfer inspector; the Conversation tab shows role-labeled excerpts and recorded context counts. The inspector becomes a full-screen panel on narrow windows. History keeps the last 50 completed transfers and exports for the current browser tab, including paths available to copy, and survives refreshes when session storage is available. Source-location settings and portable file operations remain available from the header.

The interface listens only on `127.0.0.1` and chooses an available port by default. Its compressed WebAssembly module, icon, fonts and component icons are bundled locally; normal installation does not require a separate frontend toolchain. The browser needs graphics support through WebGPU or WebGL2. Keep the process running while using it; Ctrl+C stops it. Omit `--open` to copy the printed local URL into a browser yourself. `--port` selects a fixed port.

GPUI Kit describes its browser target as a [component showcase](https://gpui-kit.com/docs/webassembly/). This application exercises it as a local interface, with Windows Chrome as the validated browser. Screen-reader integration, real phone keyboard/IME behavior and native desktop packaging have not been validated. The terminal and command interfaces remain available independently.

Open the complete printed URL: it contains the per-run access key. Every conversation endpoint requires that key. Source locations entered in the interface apply only while that process is running; blank fields use default locations. Portable-file forms accept paths on the computer running the tool.

## Preview and confirmation

Migration previews hold an immutable source snapshot, so writing uses the conversation that was reviewed. Both interfaces require a separate write action and reject destination artifacts that changed after preview. Browser previews expire after ten minutes and are usable once; changing source locations invalidates pending previews.

Reimporting still uses deterministic ids and can replace later destination turns. Preserve those turns before approving an update, and close the destination conversation while replacing it. A family preflight validates every member before writes, but the native stores are separate files or databases rather than one cross-provider transaction: an I/O failure during writing can leave a partial family.

Context shortening and recovery are explicit options. Character budgets are not model token limits, and recovery cannot restore hidden model state. Review the imported task and decisions before continuing a recovered conversation.

## Commands and diagnostics

```sh
harness-bridge list --query "project name" --limit 20 --json
harness-bridge providers
harness-bridge doctor
```

`doctor` reports source discovery and provider requirements. It does not authenticate with a model service or guarantee that a destination app can resume a conversion. JSON listings contain `providers` and `sessions`; unavailable sources appear in the provider report instead of corrupting the JSON output. Other data commands also accept `--json`; progress messages use standard error.

A command-only build remains available with `cargo install --locked --path . --no-default-features`. To build just the browser interface and commands, add `--no-default-features --features web-ui`.

## Session search and handoffs

```sh
harness-bridge list --source qwen --here -n 10 --jsonl
harness-bridge inspect --from qwen --here --recent 2 --preset minimal
harness-bridge inspect "<id-prefix>" --from qwen --json
harness-bridge handoff "<id-prefix>" --from qwen --write-md handoff.md
```

On `list`, `--source` is an alias for `--provider`, and `-n` is short for `--limit`. Use `--jsonl` for one session object per line, or `--json` for the combined provider report and session list. The two formats are mutually exclusive.

`inspect` and `handoff` are the same command. Pick a provider with `--from` or `--source`, then supply either an id, id prefix or title query, or use `--recent N`. The rank starts at 1 for the newest session in the selected provider after filtering. On both `list` and `inspect`, `--here` matches the current directory exactly, excluding subdirectories. Windows matches ignore letter case and slash direction.

The handoff draws from retained context. If that context is unavailable, inspection stops. Otherwise it includes the latest retained summary when available and limits recent user and assistant messages and tool calls according to `--preset`.

| Preset | Messages | Tool calls | Characters per message or summary |
| :-- | --: | --: | --: |
| `minimal` | 3 | 0 | 1,000 |
| `standard` (default) | 10 | 5 | 2,000 |
| `verbose` | 20 | 10 | 4,000 |
| `full` | 50 | 50 | 8,000 |

By default the command prints Markdown. Use `--json` for structured output, including the counts of older messages and calls excluded by the preset in `omitted.messages` and `omitted.tools`. In either case, `--write-md PATH` also saves Markdown and refuses to overwrite an existing file.

Even `full` omits raw tool arguments, tool results and reasoning events. Tool entries include a name and an optional path. Review the excerpt before sharing because messages, summaries and file paths can contain secrets or private information.

For an importable archive with the original retained context, use [portable export](portable-format.md). A Markdown handoff cannot be imported as a session.

## Pi, Oh My Pi, Qwen Code and OpenCode

Use the native store directory to select a library and `--cwd` to choose the project that should own the new session. For example, to preview a Qwen Code session in a separate Pi library, run

```sh
harness-bridge list --provider qwen
harness-bridge migrate "<id-prefix>" --from qwen --to pi --pi-home "./test-agent" --cwd "/path/to/project" --dry-run
```

Remove `--dry-run` to write into `./test-agent/sessions`. Verify the reported native id with `harness-bridge list --provider pi --pi-home "./test-agent"`. Pi's default library will still be unchanged.

| Provider | Directory override | What to select |
| :-- | :-- | :-- |
| Pi (`pi`) | `--pi-home` | Agent directory containing `sessions/`. Defaults to `PI_CODING_AGENT_DIR` or `~/.pi/agent`. |
| Oh My Pi (`omp`) | `--omp-home` | Separate agent directory containing `sessions/`. Defaults to `~/.omp/agent`. For a custom directory, pass it explicitly so the two Pi libraries stay separate. |
| Qwen Code (`qwen`, alias `qwen-code`) | `--qwen-home` | Qwen configuration directory, normally `~/.qwen`. |
| OpenCode (`opencode`) | `--opencode-home` | Directory containing `opencode.db`. Defaults to `$XDG_DATA_HOME/opencode` or `~/.local/share/opencode`. |

**Pi and Oh My Pi** use version 3 JSONL journals. The reader follows the last entry's ancestors, so sibling branches stay in the source. After compaction, the summary, retained entries and later turns supply the resume context. Writes require a project folder and a result for each tool call. The journal holds the normalized archive in a custom entry. For native replay, the writer labels developer instructions and summaries as user messages and readable reasoning as assistant text.

**Qwen Code** reads `projects/<project>/chats/`, follows the active parent chain and uses the compressed history when present. Native thought records stay in the archive. Writes require a destination folder and completed tool calls. As with Pi, the writer labels foreign reasoning as assistant text and developer instructions and summaries as user text. Keep the `.hbridge.json` file beside an imported transcript. It holds the normalized archive and identifies the imported portion of the transcript so later native turns can be read separately.

**OpenCode** requires an initialized v2 SQLite store. Open the destination project in OpenCode once to register its worktree, then use that folder or a subdirectory as `--cwd`. Wait for any active turn or compaction to finish before reading a session. Forked or reverted histories are unsupported.

The reader accepts inline messages and reassembles streamed content from `session_part` rows in their recorded order. It rejects gaps, conflicting content and parts with no parent message. The [OpenCode 2.4.5 resume probe](native-validation.md) verified message order in a localhost model request and confirmed both turns in the native export after continuation.

OpenCode imports store the normalized archive in session metadata. The writer pairs a tool call with its later result when the arguments form a JSON object. Other tool events become labeled assistant text. Check `extra.tool_pairs` and `extra.tool_events_as_text` in the preview. To resume from the project folder, use `opencode --session <native-id>`.

For an isolated migration, point `--opencode-home` at a consistent database copy in a separate directory. Close the client before copying and include any outstanding SQLite write-ahead log. The bridge does not launch the client to initialize a store.

See [native validation](native-validation.md) for client versions and the distinction between a bridge read-back and a native continuation.

## Qoder

Use `qoder` (also accepted as `qoder-cli`) for native CLI reads and writes, and `qoder-ide` for IDE reads:

```sh
harness-bridge list --provider qoder
harness-bridge migrate "<id-prefix>" --from qoder --to claude --dry-run
harness-bridge migrate "<id-prefix>" --from claude --to qoder --cwd "/path/to/project"
harness-bridge list --provider qoder-ide
```

Qoder CLI discovery reads `projects/<project>/<id>.jsonl` under `QODER_CONFIG_DIR` or `~/.qoder`. The reader follows the committed `active-leaf` parent chain instead of replaying discarded branches. Native writes include a resume checkpoint when needed and a separate `migration-archive.json` retaining the complete normalized archive. Resume the resulting id with `qoder --resume <id>` from its project folder. The CLI writer does not register conversations in the IDE sidebar.

The IDE reader accepts [hook transcripts](https://docs.qoder.com/extensions/hooks#transcript-file-format) under `projects/<project>/transcript/` and recent desktop `main.sqlite` history. When an exact desktop session also has a local CLI transcript, that transcript supplies its retained context and the desktop database supplies its title. Visible desktop history alone requires explicit `--rebuild-resume-context`; it cannot establish the original model checkpoint. Unsupported content replacements or compression decisions also require recovery, while malformed content and incomplete checkpoints fail explicitly. Qoder attachment references become readable notices; binary attachment files are not transferred.

Use `--qoder-home` and `--qoder-ide-db` for custom locations. An explicit Qoder home disables automatic discovery of the real desktop database unless a database override is also supplied. The verified Windows desktop location is `%APPDATA%/com.qoder.app.stable/main.sqlite`. IDE writes are unavailable because its native registration contract has not been verified.

Native Qoder 1.1.85 discovery was checked with isolated generated sessions. Authenticated continuation and remote model acceptance are outside that check. See [development](development.md) for the repeatable probe.
