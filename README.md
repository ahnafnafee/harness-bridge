<div align="center"><a name="readme-top"></a>

<img src="./assets/icon.png" alt="" height="72">

# harness-bridge

**Switch tools. Keep your place.**<br>
Find a conversation, preview what carries over, and open it in one of 11 native destinations. The original session stays intact.

[![Build from source][source-badge]](#quick-start)
[![Download v0.5.1][download-badge]](#downloads)

[Quick start](#quick-start) · [Supported tools](#supported-tools) · [Features](#features) · [Screenshots](#screenshots) · [Migration guide](docs/migration-guide.md) · [Contributing](#contributing)

<a href="./.github/assets/bridge-demo.mp4"><img src="./.github/assets/bridge-preview.webp" alt="Watch a coding session move between tools with harness-bridge" width="100%"></a>

[![MIT][license-badge]](LICENSE)
[![Tests][build-badge]][build]
[![Star on GitHub][stars-badge]][stars]

</div>

<a id="install"></a>

## Quick start

For Pi, Oh My Pi, Qwen Code, OpenCode and Markdown handoffs, build the current checkout with stable Rust. Run these commands from the repository root.

```sh
cargo install --locked --path . --features web-ui
harness-bridge
```

Search for a session in the terminal. Press **Enter** to choose a destination and preview the transfer, then **w** to write it. For a terminal-only installation, omit `--features web-ui`.

### Local browser UI

Run `harness-bridge ui --open` and keep the process running. Search and preview sessions as soon as they appear, even while other tools are still scanning. Press **/** to search or filter by provider or project. Use **Refresh** to pick up changes saved outside the browser.

The Material 3 Expressive interface uses Google Sans and provider logos. Rune handles layout and motion through WebAssembly. The executable serves all assets on `127.0.0.1`. Keep the printed URL private because it includes an access key. [Interface guide](docs/interfaces.md#local-browser-interface)

### Downloads

The latest published build, [v0.5.1][release], includes both interfaces and predates the browser redesign, four new providers and handoff commands. Extract the archive and put the executable on your `PATH`.

[Windows x64 ZIP][windows] · [Linux x64 tar.gz][linux] · [macOS Apple Silicon tar.gz][macos] · [SHA-256 checksums][checksums]

<a id="compatibility"></a>

## Supported tools

Run `harness-bridge providers` to see what your build supports. Use `harness-bridge doctor` to check which session libraries it can find.

| Tool | Provider id | Support |
| --- | --- | --- |
| [Codex CLI and Desktop](docs/migration-guide.md#resuming-in-codex) | `codex` | Read and write |
| [Claude Code](docs/migration-guide.md#opening-in-the-claude-desktop-app) | `claude` | Read and write |
| [Pi and Oh My Pi](docs/interfaces.md#pi-oh-my-pi-qwen-code-and-opencode) | `pi`, `omp` | Read and write |
| [Qwen Code](docs/interfaces.md#pi-oh-my-pi-qwen-code-and-opencode) | `qwen` | Read and write |
| [OpenCode](docs/interfaces.md#pi-oh-my-pi-qwen-code-and-opencode) | `opencode` | Read and write |
| [Qoder CLI](docs/interfaces.md#qoder) | `qoder` | Read and write |
| DeepSeek Harness | `dsh` | Read and write |
| ZCode | `zcode` | Read and write |
| [Antigravity CLI and IDE/Desktop](docs/migration-guide.md#resuming-in-antigravity) | `agy`, `agy-ide` | Read and write |
| [Qoder IDE](docs/interfaces.md#qoder) | `qoder-ide` | Read only |
| [ChatGPT, claude.ai and Gemini exports](docs/migration-guide.md#continue-a-web-chat) | `chatgpt`, `claude-web`, `gemini-web` | Read only |

Codex needs an existing top-level Desktop session as a template. ZCode and OpenCode need initialized databases. Open the destination project in OpenCode once to register its worktree. Antigravity CLI and Desktop use separate stores.

## Features

### Migrate a coding session

Find the session id, preview the conversion, then repeat without `--dry-run` to write it. The result includes the destination's native id and location.

```sh
harness-bridge list --provider codex
harness-bridge migrate "<session-id>" --from codex --to claude --dry-run
harness-bridge migrate "<session-id>" --from codex --to claude
```

Use `--cwd` to change the destination folder without rewriting paths in messages. Add `--include-subagents` to copy [saved child sessions](docs/migration-guide.md#child-sessions). Use `--json` to [review known conversion changes](docs/migration-guide.md#review-a-conversion).

### Inspect a session

List recent sessions for the current folder and inspect the newest one. Save a Markdown handoff by id once you have selected the right session.

```sh
harness-bridge list --source pi --here -n 5 --jsonl
harness-bridge inspect --from pi --here --recent 1
harness-bridge handoff "<session-id>" --from pi --preset standard --write-md handoff.md
```

`handoff` is an alias for `inspect`. Even the [full preset](docs/interfaces.md#session-search-and-handoffs) produces a limited excerpt of retained context. Review messages, summaries and paths for sensitive information before sharing.

### Move a session to another machine

Export the normalized archive and retained context on the first computer. Copy the file to the second computer, then preview the import there. Remove `--dry-run` to finish.

```sh
harness-bridge export "<session-id>" --from claude --output session.hbridge.json --include-subagents
harness-bridge import session.hbridge.json --to codex --cwd "/path/to/project" --dry-run
```

The receiver imports every bundled child without needing the original application. Transfer project files and attachments separately. [Portable format and receiver requirements](docs/portable-format.md)

### Continue a web chat

Start with a [supported data export](docs/migration-guide.md#continue-a-web-chat). Choose a destination folder with `--cwd`. During migration, the bridge copies available attachments into that folder.

```sh
harness-bridge list --export chatgpt.zip
harness-bridge migrate "<chat-id>" --from chatgpt --to claude --export chatgpt.zip --cwd "./chats" --dry-run
```

<a id="common-questions"></a>

### Before you transfer

- **Preserve later turns.** Reimports reuse the same destination id. Some writers reject a changed session and others can overwrite it.
- **Check the resume context.** A compacted session can retain a summary and recent turns while the archive keeps earlier work. Explicit pruning shortens eligible context to fit a character budget. Rebuilding unavailable context cannot restore encrypted state.
- **Review tool history.** Tool calls record earlier work. Migration does not translate commands or start child agents. [Conversion limits and options](docs/migration-guide.md#options)

## Screenshots

<a href="./.github/assets/workbench.png"><img src="./.github/assets/workbench.png" width="49%" alt="Session workbench"></a>
<a href="./.github/assets/transfer.png"><img src="./.github/assets/transfer.png" width="49%" alt="Migration preview"></a>

[Workbench](.github/assets/workbench.png) · [Transfer preview](.github/assets/transfer.png) · [Watch the demo](.github/assets/bridge-demo.mp4) · [Vertical teaser](.github/assets/bridge-story.mp4) · [Promo kit](promo/README.md)

<a id="documentation"></a>
<a id="development"></a>

## Contributing

If a migration fails, [open an issue][issues] with the source and destination tools, client versions, operating system and steps to reproduce. Remove private messages, credentials and identifying paths.

```sh
cargo test --locked --all-features
cargo +stable test --locked --manifest-path ui/Cargo.toml
```

[Development guide](docs/development.md) · [Native validation](docs/native-validation.md) · [Agent instructions](AGENTS.md) · [Release notes][release] · [Back to top](#readme-top)

<a id="license"></a>

[MIT](LICENSE) · [Third-party licenses](assets/licenses/README.md)

[source-badge]: https://img.shields.io/badge/Build_from_source-193BD1?logo=rust&logoColor=white&style=for-the-badge
[download-badge]: https://img.shields.io/badge/Download_v0.5.1-20304C?style=for-the-badge
[license-badge]: https://img.shields.io/badge/license-MIT-193BD1?style=flat-square
[build-badge]: https://img.shields.io/github/actions/workflow/status/ahnafnafee/harness-bridge/ci.yml?branch=main&style=flat-square&label=tests
[stars-badge]: https://img.shields.io/github/stars/ahnafnafee/harness-bridge?style=flat-square
[build]: https://github.com/ahnafnafee/harness-bridge/actions/workflows/ci.yml
[stars]: https://github.com/ahnafnafee/harness-bridge/stargazers
[release]: https://github.com/ahnafnafee/harness-bridge/releases/tag/v0.5.1
[windows]: https://github.com/ahnafnafee/harness-bridge/releases/download/v0.5.1/harness-bridge-v0.5.1-x86_64-pc-windows-msvc.zip
[linux]: https://github.com/ahnafnafee/harness-bridge/releases/download/v0.5.1/harness-bridge-v0.5.1-x86_64-unknown-linux-gnu.tar.gz
[macos]: https://github.com/ahnafnafee/harness-bridge/releases/download/v0.5.1/harness-bridge-v0.5.1-aarch64-apple-darwin.tar.gz
[checksums]: https://github.com/ahnafnafee/harness-bridge/releases/download/v0.5.1/sha256sums.txt
[issues]: https://github.com/ahnafnafee/harness-bridge/issues
