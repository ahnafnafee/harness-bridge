# AGENTS.md — using harness-bridge as an agent

Instructions for AI coding agents (Claude Code, Codex, ZCode, dsh subagents, …) that use
`harness-bridge` to migrate sessions on the user's behalf. Humans benefit from reading this too.

## Maintaining this repository

For changes to harness-bridge, work directly on `main`. Run the tests, commit the relevant changes
and push directly to `origin/main` without creating a feature branch or pull request. Never force-push.
Check CI and the version workflow, then install the updated tool locally with both interfaces.
Verify the installed CLI on `PATH` by checking its version and exercising the changed behavior.
Always ask for separate confirmation immediately before merging a pull request and wait for approval.

## What this tool is

`harness-bridge` converts coding-agent session transcripts between harnesses:
`dsh` (DeepSeek Harness), `codex` (Codex Desktop/CLI), `claude` (Claude Code), `zcode`, `agy` (Antigravity CLI),
`agy-ide` (Antigravity IDE and desktop app), `qoder` (Qoder CLI), `pi` (Pi), `omp` (Oh My Pi),
`qwen` (Qwen Code) and `opencode` (OpenCode). Qoder IDE (`qoder-ide`) is a read-only source.
It reads the source, converts through a normalized model, and writes a native session the target
harness can list and resume. Nothing in the source is modified. It also reads the data exports of
ChatGPT, claude.ai and Gemini as read-only sources (`chatgpt`, `claude-web`, `gemini-web`).

## When to use it

- The user asks to "move/copy/migrate a session to Codex/Claude/…", to "resume my old session in another tool",
  or to "import" a conversation from one assistant into another.
- The user wants a session to appear in a harness it was not created in.
- The user wants to continue a ChatGPT, claude.ai or Gemini web chat locally, or asks what to do with one
  of those data exports. Web apps have no import: chats move out of them, never into them.
- The user wants a brief handoff from retained context. Use `inspect` or its alias `handoff`.

The tool cannot merge sessions, edit conversation content or produce a full human-readable transcript.
Even `--preset full` produces a bounded excerpt. Review messages, summaries and paths for sensitive
information before sharing output. Use portable `export` to preserve the normalized archive.

## Commands

The bare command opens the terminal workbench when attached to a terminal. `tui` opens it explicitly; an optional `web-ui` build supplies `ui --open`. Both interfaces preview before writing. Use regular subcommands and `--json` for automation. `providers` lists capabilities and `doctor` reports source discovery without making model requests.

```bash
harness-bridge list                                   # all providers, with ids, titles, migrated flags
harness-bridge list --provider dsh                    # one provider
harness-bridge list --source pi --here -n 5 --jsonl   # one session per line in this folder
harness-bridge inspect --from pi --here --recent 1    # newest Pi session in this folder
harness-bridge handoff <id> --from pi --preset standard --write-md handoff.md
harness-bridge migrate <id-prefix-or-title> --from dsh --to codex
harness-bridge migrate <query> --from dsh --to codex --cwd "F:\\target\\dir" --name "New name"
harness-bridge migrate <query> --dry-run              # full conversion, nothing written
harness-bridge export <query> --from claude --output session.hbridge.json --include-subagents
harness-bridge import session.hbridge.json --to codex --cwd "D:\\project" --dry-run
harness-bridge list --export chatgpt-export.zip       # web export; the app is detected
harness-bridge migrate <query> --from chatgpt --to claude --export chatgpt-export.zip --cwd "D:\\chats\\topic"
```

For [handoffs](docs/interfaces.md#session-search-and-handoffs), supply a query or a one-based
`--recent N` rank. Use an id if you already know the intended session. `--write-md` requires a new path.

Conversion flags: `--cwd` (target base directory), `--name` (display title), `--dry-run`,
`--resume-max-chars` (normalized context character budget, default 750,000),
`--prune-resume-context` (explicit output shortening with the archive preserved),
`--rebuild-resume-context` (import/migrate: explicit recovery of unavailable context),
`--include-subagents` (saved children with translated parent links), plus home overrides
`--dsh-home`, `--codex-home`, `--claude-home`, `--zcode-db`, `--agy-dir`, `--agy-ide-dir`, `--qoder-home`, `--qoder-ide-db`,
`--pi-home`, `--omp-home`, `--qwen-home`, `--opencode-home` (use these for testing against
throwaway homes; see Testing below).

Portable exports preserve the normalized archive and retained context in a versioned JSON file. Export reads
only the source store and refuses to overwrite an existing file. Import validates the version/checksum/family,
reads no source stores, and uses the receiver's native writer and context preflight. All bundled children import
automatically. Initialize the destination harness and its required template on the receiving machine first.
See [the format specification](docs/portable-format.md). Import re-runs have the same destination-overwrite
caveat as local migrations; preserve any later destination turns before repeating an import.

## Decision rules for agents

1. **Resolve ambiguities before writing.** If `migrate` reports multiple matches, do not pick one silently —
   show the user the id/title list and let them choose (or pick only when the user's intent is unambiguous,
   e.g. exactly one session with user-level prompts and the rest are its subagent siblings).
2. **Prefer `--dry-run` first** for unfamiliar sources or when the user seems cautious. Report the event/item
   counts it prints, then run for real on confirmation — or directly when the user explicitly asked for the move.
3. **Ask about `--cwd` when it matters.** The default target cwd is the *source* session's original working
   directory. If the user wants the new thread "based" elsewhere (common for Codex), pass `--cwd`. Explain that
   `--cwd` changes only the new session's base directory — history content and file paths are never rewritten.
   An Antigravity conversation without a workspace has no folder. Claude Code, Qoder, Pi, Oh My Pi, Qwen Code and OpenCode then
   require `--cwd`, so ask for that folder.
4. **Re-runs update in place.** A ledger (`~/.codex/dsh-imports.json`) maps source session → target thread, and writes
   are deterministic (same source → same target id). Re-running can overwrite turns added in the destination;
   preserve that destination copy before reimporting.
5. **Report outcomes faithfully.** After a real write, tell the user: the target location, the native id, and
   any caveats below that apply.
6. **Web sources need a folder.** `--cwd` is required for `chatgpt`, `claude-web` and `gemini-web`. Ask where the
   chat should live, create that folder, and tell the user that attachments the export contains are copied into
   `<provider>-attachments/<chat id>/` there. Report the `attachments` counts from the output.

## dsh -> dsh preset porting

`harness-bridge migrate <q> --from dsh --to dsh --preset <name>` copies a conversation to another
agent preset with full event fidelity (raw transcript copy; header `agentPreset` rewritten; the
projcache clone gets the preset row patched). The preset must exist as a directory preset under
`~/.dsh/.agent-presets/<name>` — if it is missing, tell the user to install it (and run the
preset's `sync.mjs` for desktop visibility) rather than picking a different preset silently.
The port is idempotent: same source + preset -> same new session id.

## Provider caveats (tell the user when relevant)

- **Pi, Oh My Pi, Qwen Code and OpenCode** have separate stores. Check the [directory overrides](docs/interfaces.md#pi-oh-my-pi-qwen-code-and-opencode)
  and [native validation scope](docs/native-validation.md) before making claims about continuation.
  Review `extra.fidelity` in a JSON preview for [known changes](docs/migration-guide.md#review-a-conversion).

- **Qoder**: `qoder` / `qoder-cli` reads and writes native CLI project transcripts under `QODER_CONFIG_DIR` or `~/.qoder`; `qoder-ide` reads IDE hook transcripts and desktop history without writing the IDE database. A matching native transcript supplies desktop resume context when present. Otherwise explicit recovery is required. Unsupported replacement/compression state also requires recovery; malformed content and incomplete checkpoints fail. CLI writes preserve a normalized archive sidecar and do not register in the IDE. The writer refuses a source that has a tool call without a result, which a cancelled turn leaves behind. Qoder 1.1.85 discovery was verified; authenticated continuation was not. Use `--qoder-home` and `--qoder-ide-db` for isolated tests.

- **Codex Desktop sidebar**: the desktop app's thread registry (`state_5.sqlite` `threads` table) is filled by a
  one-time backfill; files added later are invisible to the app. harness-bridge registers the thread automatically.
  The user may need to reopen/refresh the Codex window to see it.
- **dsh discovery**: 0.3.3 accepts UUID and `session-UUID` folders, normalizes parent IDs across both forms, and reads compressed legacy `session.jsonl.zstd` transcripts. Saved family lookup reads native headers and caches parent links for the conversion.
- **dsh writes** use the session library's existing encoding and use checksummed Zstandard in a new
  library. DSH rejects a library that mixes encodings. Cross-harness imports preserve historical messages
  and tool activity and refuse to overwrite changed destination history. Writes also register the session
  in `storages/workspace.json` (the destination project's workspace, created if missing) and give it a
  `session_projcache` entry with its title, so the desktop sidebar lists it under that project; the app
  keeps its own backup `workspace.json.bak-harness-bridge`. Reopen DSH Desktop to rescan. Sessions
  imported before this registration existed stay unlisted until you migrate them again.
- **Claude Code writes** drop harness-context messages (no developer channel): user prompts, assistant replies,
  reasoning, tool calls/results and compaction summaries are kept. A session without a destination folder is
  refused with a message that asks for `--cwd`, because an empty folder puts the transcript where no reader lists it.
  The Claude Desktop app does not read `~/.claude/projects` for its session list: it lists a session only through its
  own registry of `local_<uuid>.json` entries. A top-level write into the user's Claude Code home adds one entry.
  Version 18 and later of the app keep that registry under `%LOCALAPPDATA%\Claude-Data\<package>\claude-code-sessions`,
  earlier versions below the app package, and the first location that holds sessions receives the entry. The write
  reports `registered_in_desktop` and names the registry in `desktop_registry`. 0.7.1 and earlier did not search
  `Claude-Data`, so migrate such a session again to list it. Tests supply a temporary registry and never reach
  the registry of the real app. Version 18 reads the registry when it starts and keeps the session list in memory
  (read from the code of 18.57950, not observed), so the user must restart the Claude Desktop app after a migration.
- **Codex reads**: current Desktop rollouts also carry `additional_tools` tool catalogs (retained as
  `tool-registry` notes), delegation receipts without a `call_id` (skipped, like the transcript reader
  skips them), and compressed `.jsonl.zst` rollouts (discovered, and usable as the desktop template
  for writes). Such a session may need `--rebuild-resume-context` and `--prune-resume-context` together.
- **Codex compaction summaries**: a summary that a source kept as text (DSH, ZCode, Antigravity) becomes a
  `[compacted context]` user message in the rollout and the first item of the native checkpoint. The Codex window
  shows its compaction marker there. The app-server resumes a child thread by itself only when the rollout holds a
  native checkpoint; otherwise it answers that the parent must be resumed first, as it does for its own children.
- **ZCode writes** go into the live `db.sqlite` (WAL). For zero-risk operations, copy the db and pass
  `--zcode-db` to the copy. Desktop 3.17 also requires a task entry with a project link in
  `~/.zcode/v2/tasks-index.sqlite`; the writer registers top-level imports there when that index exists.
  Reuse the unique active project for the destination directory, or create one if none exists. Refresh
  the ZCode window after importing. The index path is derived only from the selected `cli/db/db.sqlite`,
  so an isolated database copy never falls back to the real desktop index.
- **agy and agy-ide writes need no template**: harness-bridge builds the conversation db (steps, metadata,
  summaries index, brain transcripts) from the schemas that are embedded in `agy.exe`. User prompts, assistant text,
  tool calls and tool results become native steps. An imported tool call is stored as a `call_mcp_tool` step with
  the source provider as the server name, and it has no thought signature. Reasoning stays in the migration archive.
  A repeated migration stops before writing when Antigravity added turns after the first import, so that those turns
  are not discarded. Content that trips Google's safety filters may still be blocked when agy generates responses.
- **agy and agy-ide reads** use the transcript of a conversation and its SQLite file. The thought text of the model
  (`thinking`) becomes reasoning, and each tool result is joined to the call that the database names. A checkpoint
  contributes its summary from the database, and a checkpoint without a summary adds no event. The workspace URI of
  the index becomes a native folder. Children come from `parent_conversation_id` of the index. The desktop app copies
  the CLI index, so `agy-ide` lists only rows whose conversation files exist in the desktop store.
- **Antigravity has two separate stores**: `agy` writes `~/.gemini/antigravity-cli` and `agy-ide` writes
  `~/.gemini/antigravity`, the store of the desktop app that the IDE uses. The desktop app lists only the conversations
  of its own store. Ask which one the user wants to resume in, or migrate into both. Imported conversations keep
  their original timestamps; the desktop app lists them at their historical position, so scroll or search for them.
- **Resume preflight** applies across providers. Character budgets are not model token limits; smaller models
  may need a lower budget. Incomplete or unsupported checkpoints fail explicitly. Raw DSH preset copies retain
  their existing context semantics and do not use normalized context pruning.
- **Encrypted Codex compaction**: 0.3.1 exports readable archives even when complete retained context is unavailable.
  Such files use format v2 and require 0.3.1 on the receiving PC. Import/migrate requires explicit
  `--rebuild-resume-context`, using readable checkpoint items and later turns or the archive as fallback.
  A recovery notice describes missing hidden state. Budgets/pruning still apply; encrypted state cannot be recovered,
  and decisions present only there can be lost. Unknown/malformed active items still fail rather than being discarded.
- **Codex agent mail**: 0.3.2 reads native `agent_message` model-input records in archives, retained checkpoints and later turns. These become labeled user input preserving author, recipient and plaintext. Encrypted payloads are marked unavailable and require the same explicit recovery, even without compaction. Similar assistant UI notifications are not duplicated.
- **Saved child links** use native destination fields where supported; agy and agy-ide also write `parent_conversation_id`
  and `conversation_parents`, and ZCode uses a migration entry on schemas without `parent_id`. These imports do not start agents or translate tools.
- **Web exports** are read-only sources passed with `--export` (the zip, its folder, or the conversations file).
  Only the visible branch of a ChatGPT or claude.ai chat migrates; reasoning arrives as summaries. Gemini's Takeout
  must be My Activity > Gemini Apps exported as JSON (the top-level "Gemini" item holds only Gems); its records are
  grouped into chats by the chat link, or by 30-minute gaps without one. Files are copied only when the export
  contains them, and portable files carry their references but not the files.
- **Reasoning** is retained in the normalized archive. Active reasoning in Codex writes becomes labeled assistant
  text in a native resume checkpoint, including for uncompacted sources, because normalized text has no verifiable
  hidden state. Claude writes also use plain assistant text for active foreign reasoning. agy and agy-ide writes keep
  reasoning in the migration archive only.

## Testing pattern (when something looks wrong)

```bash
# 1. convert into throwaway homes
harness-bridge migrate <q> --from dsh --to codex --codex-home "C:\\temp\\hb-test" --dry-run
# 2. for a real isolated write, create the dir, copy one existing desktop rollout as template + the ledger
#    (plain .jsonl or .jsonl.zst both count), then drop --dry-run and point --codex-home at it
# 3. verify with the real app-server (no model calls, safe):
#    CODEX_HOME=<test home> codex app-server   (JSON-RPC: initialize -> thread/resume {threadId} -> thread/turns/list)
```

A successful probe resumes the thread and pages turns/items. If `thread/resume` fails, the rollout is
malformed — do not hand it to the user's real home. `scripts/verify_codex_resume.py` runs the same steps with a
local Responses stub. On Windows, pass the real `codex.exe` to it and not a `.cmd` wrapper, because the wrapper
leaves the app-server running. Add `--resume-first <parent rollout>` when a child rollout needs its parent.

For the reverse direction (Antigravity as the source), read the real stores, which stay read-only, and write into
throwaway homes for every target. Export the written session from each throwaway home and compare it with an export
of the source. A resume in the Claude Code, DSH, ZCode and Qoder apps was not part of the verification, so do not
claim it.

For the Antigravity CLI, write into a throwaway data dir and let the real `agy` read it through its hidden
`--gemini_dir` option (the data dir is `<gemini_dir>/antigravity-cli`). Listing makes no model call; a resumed
conversation does:

```bash
harness-bridge migrate <q> --from claude --to agy --agy-dir "C:\\temp\\hb-agy\\antigravity-cli" --dry-run
agy --gemini_dir "C:\\temp\\hb-agy" conversations list
agy --gemini_dir "C:\\temp\\hb-agy" --conversation <id> --print "What did we decide earlier?"
```

The desktop app reads only its own data dir (`~/.gemini/antigravity`). A throwaway `--agy-ide-dir`
works for real isolated writes too (verified end to end), so prefer it over the real store when
validating an `agy-ide` conversion.

## Never do this

- Never edit or delete anything under the source harness's store, including any database or archive sidecar.
- Never write to the real codex home while validating a suspected-bad conversion — use a throwaway home.
- Never write a test conversation into the real Antigravity stores (`~/.gemini/antigravity-cli`,
  `~/.gemini/antigravity`) to validate a conversion — use `--agy-dir <throwaway dir>` and `--dry-run`.
- Never fabricate a "migrated" result: run the command, report its actual output.
