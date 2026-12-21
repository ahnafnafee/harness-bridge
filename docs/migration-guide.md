# Session migration guide

This guide covers export formats, conversion options, retained context and saved child sessions. For installation and the usual workflow, start with the [README](../README.md).

For moving a session between computers, see the [portable format guide](portable-format.md). For terminal and browser controls and provider-specific behavior, see [interactive interfaces](interfaces.md).

## Continue a web chat

ChatGPT, claude.ai and Gemini have no import, but each offers a data export. harness-bridge reads that export as a read-only source, so a web chat becomes a native session you can continue in Claude Code or another harness. Chats only move out of the web apps; claude.ai web and the mobile apps cannot receive them.

| App | Request the export | Provider |
| :-- | :-- | :-- |
| ChatGPT | Settings > Data controls > Export data | `chatgpt` |
| claude.ai | Settings > Privacy > Export data | `claude-web` |
| Gemini | Google Takeout > My Activity > Gemini Apps, with Activity records set to JSON under Multiple formats | `gemini-web` |

Each app emails a download link. harness-bridge reads the zip as it is, an extracted folder, or the conversations file; extract a `.tgz` first. For Gemini, the top-level "Gemini" Takeout item holds only Gems, and HTML activity cannot be read.

List the chats in an export. The app is detected from its contents:

```sh
harness-bridge list --export chatgpt-export.zip
```

Preview, then write one chat. `--cwd` is required because web chats have no working directory, and the files a chat refers to are copied there:

```powershell
harness-bridge migrate "Fridge energy math" --from chatgpt --to claude --export chatgpt-export.zip --cwd "D:\chats\fridge" --dry-run
harness-bridge migrate "Fridge energy math" --from chatgpt --to claude --export chatgpt-export.zip --cwd "D:\chats\fridge"
```

Resume it from that folder with `claude --resume <native id>`, or open it in the Claude Desktop app, which lists the session through its registry (see [Opening in the Claude Desktop app](#opening-in-the-claude-desktop-app)).

What carries over:

- The visible branch of each chat. ChatGPT and claude.ai keep every edit and regeneration; the branch you last saw is the one migrated.
- Code runs, web results, image generation and other tool use, as tool calls with their output. A call with no recorded output gets an explicit empty result, and output with no call stays as text.
- Reasoning summaries, as reasoning. Hidden model state is not in the exports.
- Text that claude.ai extracted from uploaded documents, inline in the prompt.
- Uploaded files and generated images that the export contains, copied to `<cwd>/<provider>-attachments/<chat id>/` and referenced by that path so the destination can open them. Files the export left out are named as missing.

Gemini's Takeout is an activity log of single prompts and answers. Records are grouped into chats by the chat id in their link, and records without one are grouped while less than 30 minutes apart.

Web chats can also be written to a portable file and imported on another machine running 0.4.0 or later. The file keeps the attachment references but not the files.

## Options

| Option | Purpose |
| :-- | :-- |
| `--from`, `--to` | Use `dsh`, `codex`, `claude`, `zcode`, `agy`, `agy-ide`, `qoder`, `pi`, `omp`, `qwen` or `opencode` in either direction. Only `--from` accepts `qoder-ide`, `chatgpt`, `claude-web` and `gemini-web`. |
| `--json` | Structured output for commands, including listings and provider diagnostics. |
| `list --query`, `--limit` | Filter title, id, provider or folder and limit the newest-first results. |
| `--export` | Web chat export for the web sources: the zip, its extracted folder, or the conversations file. `list --export` detects the app. |
| `--cwd` | Set the destination's base directory; defaults to the source directory. Required for web sources, whose attachments are copied there. Paths inside messages are left as recorded. |
| `--name` | Override the destination's display title. |
| `--dry-run` | Read and convert without writing. Required target templates are still read. |
| `--resume-max-chars` | Retained-context character budget; defaults to 750,000. This is a preflight limit, not a token count. |
| `--prune-resume-context` | Explicitly allow shortening reasoning and tool outputs to fit the budget. Preserve the complete normalized archive, prompts, assistant text, tool arguments and call ids. |
| `--rebuild-resume-context` | Import/migrate only: explicitly reconstruct unavailable context from readable checkpoint items or the transcript. Encrypted state is omitted with a recovery notice; budgets still apply. |
| `--include-subagents` | Import saved children recursively, preflight the entire family, and remap parent links. |
| `--preset` | Copy a DSH session to an installed directory preset; valid only with `--from dsh --to dsh`. |
| `--dsh-home`, `--codex-home`, `--claude-home` | Override a provider's home directory, including for isolated validation. |
| `--zcode-db`, `--agy-dir`, `--agy-ide-dir` | Override ZCode's database, the Antigravity CLI data directory, or the Antigravity IDE data directory. |
| `--qoder-home`, `--qoder-ide-db` | Override Qoder's home and read-only IDE/desktop database. |
| `--pi-home`, `--omp-home`, `--qwen-home`, `--opencode-home` | Override the [native store directories](interfaces.md#pi-oh-my-pi-qwen-code-and-opencode). |

Run `harness-bridge --help` or `harness-bridge migrate --help` for the full command reference.

<details>
<summary><strong>Default storage locations</strong></summary>

Paths are relative to the user's home directory.

| Provider | Location |
| :-- | :-- |
| dsh | `~/.dsh/sessions/<project>/<id>/session.v4.jsonl[.zstd]` |
| Codex | `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl` |
| Claude Code | `~/.claude/projects/<project>/<id>.jsonl` |
| ZCode | `~/.zcode/cli/db/db.sqlite`; Desktop task registration in `~/.zcode/v2/tasks-index.sqlite` when present. |
| agy | `~/.gemini/antigravity-cli` |
| Antigravity IDE and desktop app (`agy-ide`) | `~/.gemini/antigravity` |
| Qoder CLI | `QODER_CONFIG_DIR` or `~/.qoder/projects/<project>/<id>.jsonl` |
| Pi | `~/.pi/agent/sessions/` |
| Oh My Pi | `~/.omp/agent/sessions/` |
| Qwen Code | `~/.qwen/projects/<project>/chats/` |
| OpenCode | `$XDG_DATA_HOME/opencode/opencode.db` or `~/.local/share/opencode/opencode.db` |
| Qoder IDE | `~/.qoder/projects/<project>/transcript/<id>.jsonl`; desktop database override with `--qoder-ide-db`. |

</details>

## How conversion works

```mermaid
flowchart LR
    Source["Source session store"] --> Reader["Provider reader"]
    Reader --> Session["Normalized session"]
    Session --> Writer["Provider writer"]
    Writer --> Target["Target session store"]
```

Every provider implements discovery and reading. Support for writing and finding saved children varies by provider. The shared [session model](../src/ir.rs) carries the archive and, when available, a separate set of events representing the source's current model context. The destination writer translates those records into native messages and tool items, then performs any registration its app needs. Claude and DSH writes add native context checkpoints. ZCode keeps archival messages visible in the transcript but hidden from the provider. agy and Antigravity IDE writes keep the retained turns as native user, planner and tool steps, and store the normalized archive separately in `brain/<id>/migration-archive.json`.

Codex writes also update `session_index.jsonl`, the `threads` table in `state_5.sqlite` when present, and `dsh-imports.json`. This lets the Desktop app find imported chats without relying on its initial rollout backfill.

ZCode Desktop 3.17 keeps its sidebar in a separate task index. When that index exists next to the selected CLI store, the writer registers top-level imports under the directory's unique active project, or creates a project if none exists. Duplicate active projects with the same root require resolution in ZCode before importing. Refresh the ZCode window to reload its task list. An arbitrary `--zcode-db` copy does not use the real desktop index; to test desktop registration, copy both databases into the matching `cli/db/db.sqlite` and `v2/tasks-index.sqlite` layout under a temporary directory.

## Review a conversion

```sh
harness-bridge migrate "<id-prefix>" --from qwen --to pi --dry-run --json
```

For each normalized migration or import, compare `extra.fidelity.archive` with `extra.fidelity.retained`. These count events by kind in the writer's inputs, including any family notes. A smaller retained count can mean the source already compacted the conversation. Check `extra.fidelity.known_changes` for the zero-based positions of retained events that undergo a known transformation. This list covers specific conversions and cannot certify lossless native playback.

When pruning occurs, `extra.resume_context_policy.pruned_events` identifies the removed reasoning or shortened tool outputs by position **before** pruning. Positions start at zero and include the recovery notice if context was rebuilt. The input and output lengths count Unicode scalar values, including any truncation marker.

## Resuming in Codex

Source transcripts can retain records from before compaction. Sending that entire log on resume can exceed the model's context window. Claude's latest compact boundary, summary and declared preserved messages, DSH's ordered surface replacements, Codex's plaintext replacement history, and ZCode's persisted summaries are read as retained context.

DSH imports use native v4 turns and record historical tool calls alongside their results. Imported instructions and incomplete tool operations stay readable in the conversation as historical context. The writer uses the destination library's existing encoding, defaults to checksummed Zstandard in a new library, and refuses mixed libraries. An identical import can be retried. If the destination history has changed, the writer reports a conflict. Reopen DSH Desktop to rescan the library.

The DSH reader replays `surfaceOp` replacements in their actual context order and retains the tool calls paired with surviving results. The Codex writer keeps the full converted transcript for display and adds a native `compacted` record containing the retained context. Migration output reports `resume_context_items` and `resume_context_chars` when this metadata is available.

Imported reasoning remains visible in the Codex transcript, while the resume checkpoint represents it as labeled assistant text. The normalized model cannot transfer the originating service's signed or encrypted hidden state. This applies to every source provider, including uncompacted sessions and normalized Codex reads. Replaying synthesized native reasoning can otherwise cause `unsupported_persisted_item_context` on a later response continuation.

A compaction summary that the source kept as text (DSH, ZCode and Antigravity keep it in that form) becomes a user message that starts with `[compacted context]`. The visible transcript shows the compaction marker at that position and does not show the summary as a prompt. The native checkpoint starts with the summary, so the model reads it when the thread resumes. Codex does not show the summary text in its window.

Compacted DSH transcripts without authoritative surface operations and Codex checkpoints without plaintext replacement history fail with an explanation instead of replaying the archive. Uncompacted sources use their full context and the same size preflight.

When retained context exceeds the budget, compact the source or explicitly allow output pruning:

```sh
harness-bridge migrate "<id-prefix>" --from claude --to codex --prune-resume-context --include-subagents --dry-run
```

Pruning retains a notice and the beginning/end of shortened tool outputs; it is not a generated summary. If protected messages or arguments still exceed the budget, the import stops before writing. `--resume-max-chars` can be adjusted for a suitable destination model. Counts describe serialized normalized context, not the destination's exact request or token usage; native instructions, tool catalogs and model limits still affect whether a remote request fits.

After importing or updating a chat, reopen or refresh Codex Desktop so it reloads the rollout and registry. For a chat already loaded in memory, restart the app before resuming.

`python scripts/verify_codex_resume.py <rollout> --codex <executable>` tests an isolated copy with the real app-server and a local Responses stub. It checks request size and unsigned reasoning across a harmless plan-tool continuation. Custom HTTP providers may send full history instead of `previous_response_id`; the probe reports which mode it observed. `--resume-first <parent rollout>` loads a parent thread before the probed child. On Windows, pass the real `codex.exe` and not a `.cmd` wrapper, because the wrapper leaves the app-server running when the probe stops it. This local replay contract makes no remote model calls and does not establish acceptance by the remote service.

## Opening in the Claude Desktop app

Claude Code lists the sessions of a folder from `~/.claude/projects`. The Claude Desktop app does not read that folder for its session list. It lists a session only when its own registry holds an entry for it. When harness-bridge writes a top-level session into the Claude Code home that the app uses, it adds that entry.

On Windows, the app keeps the registry in a different place in each version:

- Version 18 and later: `%LOCALAPPDATA%\Claude-Data\<package>\claude-code-sessions\`
- Earlier versions: `%LOCALAPPDATA%\Packages\Claude_*\LocalCache\Roaming\Claude\claude-code-sessions\`

harness-bridge 0.7.1 and earlier did not search `Claude-Data`. With version 18 it wrote the transcript, and the app did not list the session. To list such a session, migrate it again from the source. A repeated migration replaces the destination transcript, so preserve the turns that you added in the destination first.

The migration output reports the result in two fields of `extra`:

- `registered_in_desktop` is `true` when the write added the registry entry.
- `desktop_registry` names the registry directory that received the entry. A dry run names the directory and writes nothing. When the computer has no registry with sessions, this field gives that reason.

A session that you write with `--claude-home` to another folder gets no entry, and a child session gets no entry of its own.

The app can be open during the migration. Restart it afterwards. Version 18 reads the registry when it starts and keeps the session list in memory, and it does not watch the folder. This comes from the code of version 18.57950, not from an observation of the sidebar.

## Resuming in Antigravity

Antigravity keeps two separate stores on a computer: the CLI (`agy`, `~/.gemini/antigravity-cli`) and the desktop app that the IDE uses (`agy-ide`, `~/.gemini/antigravity`). Migrate to the store where the conversation will be resumed. A migration into both stores creates two independent copies, and turns added in one do not appear in the other.

```sh
harness-bridge migrate "<id-prefix>" --from claude --to agy --dry-run
harness-bridge migrate "<id-prefix>" --from claude --to agy-ide --dry-run
```

A written conversation holds:

- one user step and one planner step for each turn, with the original timestamps. The desktop app therefore lists the conversation at its historical position. `agy conversations list` shows the time of the write.
- Each imported tool call as a native external-tool step (`call_mcp_tool`). The server name is the source provider, for example `claude`, and the tool name is the source tool. The recorded result follows as the step result. The call has no model thought signature, so the Antigravity model reads it as history and continues with its own tools.
- A compaction summary from the source as a user step that starts with `[compacted context]`.
- The complete normalized session, including reasoning, in `brain/<id>/migration-archive.json`. Reasoning is not written as native steps.

Resume in the CLI with `agy --conversation <id>`. The desktop app lists a written conversation in its sidebar after it reloads its list, so restart the app after importing. `agy-ide` assigns the project whose workspace folder in `~/.gemini/config/projects` equals the session directory. A session whose directory has no project is listed as "Outside of Project". The Antigravity IDE extension connects to the desktop app with the same data directory, according to the arguments with which it starts its backend. The IDE itself was not part of the verification.

The verification used `agy` 1.5.26 and the Antigravity desktop app 2.39.0. A migrated conversation was listed, opened with its imported turns, and the model answered a question from the migrated history.

When Antigravity is asked for a conversation that was imported by harness-bridge 0.5.2 or earlier, that conversation holds text turns only. To add its tool steps, migrate it again from the source. A repeated migration replaces the imported steps. It stops before writing when Antigravity added turns after the first import, so that those turns are not discarded. To migrate again in that case, continue the conversation in Antigravity or move its files out of the store first.

## Leaving Antigravity

`--from agy` reads the CLI store and `--from agy-ide` reads the desktop store. A conversation belongs to the store where it was created, so list both stores to find it:

```sh
harness-bridge list --provider agy
harness-bridge list --provider agy-ide
harness-bridge migrate "<id-prefix>" --from agy-ide --to claude --dry-run
```

The reader reads the transcript of a conversation together with its SQLite file:

- The thought text of the model (`thinking` in the transcript) becomes reasoning. A response can hold thought text and no message text.
- Each tool result is joined to the call that the conversation database names for that step. The result then stays with its call after a cancelled turn.
- A checkpoint contributes the complete summary from the database, because the transcript keeps only the first 4,000 characters. A checkpoint without a summary adds no event.
- The retained context starts at the last checkpoint that has a summary. A tool call stays in front of its result when the checkpoint falls between the two.
- The workspace in the index is a URI. It becomes a native folder, for example `file:///e%3A/Projects/App` becomes `E:\Projects\App`.
- Child conversations come from the `parent_conversation_id` column of the index.

The desktop app copies the index of the CLI into its own database. harness-bridge lists a row of `agy-ide` only when the files of that conversation exist in the desktop store.

Limits:

- A conversation without a workspace has no folder. Pass `--cwd` to associate it with a project. Claude Code, Qoder, Pi, Oh My Pi, Qwen Code and OpenCode require a destination folder.
- A cancelled turn can leave an unanswered tool call. Qoder, Pi, Oh My Pi and Qwen Code reject such calls in the context they write. DSH shows the call as text.
- Whether an app nests the imported children below their parent depends on that app.

The verification read the stores of `agy` 1.5.26 and of desktop app 2.39.0. It converted five conversations with 14 children into the targets available at that time in temporary stores. Each message, tool call, tool result, thought text and summary of a source was present in each destination that accepted the conversation. The real Codex app-server resumed the converted threads. A resume in the Claude Code, DSH, ZCode and Qoder apps was not tested.

## Child sessions

`--include-subagents` imports saved child conversations, including nested descendants, and reports their destination ids under `extra.child_sessions`. All members are read and converted in dry-run mode before any actual write. Reimports use deterministic ids. A failure during a later filesystem or registry write can still leave earlier family members written; there is no transaction across separate stores.

The full child-id map is kept in the parent's preserved transcript, alongside native parent links and the command's output. It does not enlarge the parent's model context or trigger additional pruning.

| Destination | Parent link |
| :-- | :-- |
| Codex | Native parent metadata and historical `thread_spawn_edges` when available. The app-server resumes a child thread by itself only when the rollout holds a native checkpoint. Without one it answers that the parent must be resumed first, and it gives the same answer for a child rollout that Codex wrote. |
| Claude Code | Native `subagents/agent-<id>.jsonl` under the translated parent path. |
| DSH | Native `parentSession` header. |
| ZCode | Native `parent_id` when available; migration entry fallback on older schemas. |
| agy, agy-ide | `parent_conversation_id` and `conversation_parents` in the native index, plus the portable link in the migration archive. The child is a separate conversation. Whether an app nests it below its parent was not verified. |
| Pi and Oh My Pi | A translated parent id and, when available, the parent journal path in the session header. |
| Qwen Code | A translated parent id in the archive sidecar. Child discovery uses these saved links. |
| OpenCode | Native `parent_id` in `session_v2`. |
| Qoder CLI | Native subagent JSONL beneath the translated parent path; normalized links remain in the archive sidecar. |

These are historical sessions. Importing them does not start agents or translate destination tool commands. Child discovery uses the native links that each store keeps. Whether children appear in an app's UI depends on that app.

## Common questions

<details>
<summary><strong>Does migration modify the source?</strong></summary>

No. Conversion reads the source and writes to the destination. A DSH preset change also creates a separate session with a deterministic id.

</details>

<details>
<summary><strong>What happens if I run the same migration again?</strong></summary>

Target ids are deterministic, and the Codex import ledger remembers earlier imports. Repeating a migration updates the same target instead of creating another copy. It can overwrite conversation added in the destination since the previous import; preserve that copy before reimporting.

</details>

<details>
<summary><strong>Can I test against an isolated store?</strong></summary>

Yes. Use the home overrides and `--dry-run`. For a real isolated Codex write, copy an existing top-level Desktop rollout into the test home's `sessions` directory as a template. For ZCode, use a database copy with `--zcode-db`. See [local validation](development.md#local-validation).

</details>

<details>
<summary><strong>Why is an imported Codex chat missing from the sidebar?</strong></summary>

Desktop needs both the rollout and its registry entry. This tool registers the chat during a normal write; manually copying a rollout may not be enough. Refresh or reopen the app after migration.

</details>
