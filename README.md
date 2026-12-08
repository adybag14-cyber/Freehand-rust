# Freehand Rust

A native Rust port of the terminal CLI from Microsoft's [Freehand](https://github.com/microsoft/FreeHand/tree/7c8013e2336638d87c8cbb46d8897c3ddb83b8c8). The model receives the original system prompt, one Bash tool, an editable transcript and a usage meter. The terminal, session store, HTTP clients, authentication and command runner are Rust. This independent project is maintained by [adybag14-cyber](https://github.com/adybag14-cyber).

## Install

Install a stable Rust toolchain and Bash. On Windows, install [Git for Windows](https://gitforwindows.org/) for Bash. Run the following in PowerShell, Linux or macOS.

```sh
cargo install --locked --git https://github.com/adybag14-cyber/Freehand-rust
freehand doctor
```

The installed command is `freehand` (`freehand.exe` on Windows). Set `FREEHAND_BASH` to the path to a Bash executable if it is installed in a custom location. Builds from [GitHub Actions](https://github.com/adybag14-cyber/Freehand-rust/actions/workflows/ci.yml) also include the executable and license as run artifacts.

## First session

From the directory where you want to work, run:

```sh
freehand login
freehand
```

`freehand login` opens the ChatGPT browser sign-in flow. Use `freehand login openai` or `freehand login anthropic` to enter an API key at a hidden prompt. The CLI also reads `OPENAI_API_KEY` and `ANTHROPIC_API_KEY`. To use Anthropic, select it with `--provider anthropic`. To check your credentials against a live provider, run `freehand check` with your provider options.

The terminal displays each proposed shell command and its working directory for review. Commands you accept run with your OS account's permissions. In headless mode, supply each permitted command literally with a separate `--allow-command`. Matching includes the arguments, whitespace and shell operators.

```sh
freehand -p "Explain the current Git status" --allow-command "git status --short"
freehand -c -p "Summarize that in a sentence" --json
git diff | freehand -p -
```

For a local OpenAI-compatible server, specify its URL and a model it serves. Use `--auth none` for a keyless endpoint. For a hosted gateway, use `--api-key-env YOUR_GATEWAY_KEY` and set that variable in your shell.

```sh
freehand --provider openai-chat --api-base http://127.0.0.1:8000/v1 --auth none models
freehand --provider openai-chat --api-base http://127.0.0.1:8000/v1 --auth none --model YOUR_MODEL
```

## Working with sessions

| Command | Action |
| --- | --- |
| `freehand trust` | Include this project's instructions and skills in new sessions. Use `--revoke` to remove trust. |
| `freehand skills` | Show the user and trusted-project skills available here. |
| `freehand sessions` | List sessions in this directory. Add `--all` for other directories. |
| `freehand -c` | Continue the latest session here. |
| `freehand --resume ID` | Open a session by ID or unique prefix. Add `--fork` for a copy. |
| `freehand sessions export ID -o chat.html` | Export the transcript as HTML. Use a `.md` filename for Markdown. |
| `freehand sessions rm ID` | Move a session into the local trash. |
| `freehand stats` | Compare recent Freehand, Codex and Claude Code token use. Add `--days N` or `--by-model`. |
| `freehand status` | Show whether credentials are available. |

Type `/help` in a session to see interactive commands. A bare assistant reply ends a turn. With `-p`, stdout contains the final answer and activity goes to stderr. With `--json`, stdout contains JSON Lines including session, model call, text, tool and result events. All three HTTP protocols support streamed text. Chat Completions reassembles tool-call fragments, and Anthropic preserves signed thinking blocks.

## Storage and configuration

The port uses `~/.freehand-rust` by default. Set `FREEHAND_HOME` to choose another directory. The binary stores API keys and OAuth tokens in `auth.json` in that directory. Point it at a private directory accessible to your user account. On Unix, credential files are created with mode 0600. On Windows they inherit the directory's ACL.

Global defaults live in `config.json`. Each session stores its provider settings, prompt, logs and `transcript.json`. The transcript uses the provider's native message format in an object with an `items` array. The agent can edit this file during a command. The next request incorporates the edit and the completed tool result. Invalid JSON restores the previous transcript. When the provider rejects an edited transcript, the CLI retries with the previous context.

Example config for a local server:

```json
{
  "provider": "openai-chat",
  "api_base": "http://127.0.0.1:8000/v1",
  "model": "your-installed-model",
  "auth": "none",
  "bash_timeout_s": 120,
  "max_turns": 100
}
```

The usage meter tracks provider-reported token counts. Cost estimates use upstream's prices at the reference revision or a custom `pricing_per_token` object in the config. Unknown prices are reported as unknown. The full output of each shell command stays in the session's log directory when the transcript excerpt is truncated.

## MCP

Register a stdio server by giving its executable and arguments after `--`, or register a streamable HTTP endpoint with `--url`. Server definitions live in your global config. Header and environment values can reference an environment variable as `${NAME}`.

```sh
freehand mcp add docs --url https://example.org/mcp
freehand mcp tools docs
freehand mcp tools docs TOOL_NAME
freehand mcp call docs TOOL_NAME '{}'
freehand mcp remove docs
```

## Port coverage

The [CLI coverage record](CLI-PARITY.md) tracks the command surface and behavior against the pinned Microsoft revision. The port includes a native terminal editor, workspace snapshots and undo, request tracing, optional compaction, cloud service presets, and an ACP v1 stdio adapter. All 14 upstream terminal/editor subcommands are represented. The browser and Electron workbenches are separate upstream interfaces.

The optional Copilot integration uses Microsoft's Rust SDK 2.0.6. Build with `cargo install --locked --git https://github.com/adybag14-cyber/Freehand-rust --features copilot-bundled` for the SDK-managed runtime, or use `--features copilot-sdk` and set `FREEHAND_COPILOT_LIBRARY` to the matching native runtime library. GitHub's CI executable includes the local-runtime adapter. Then run `freehand login copilot`. The SDK keeps its sign-in in its own directory and enforces managed-policy checks before and after each model turn.

`freehand login --help` lists the region, resource, project and deployment options. Use `freehand models --sync` to refresh context windows and prices, `freehand trace --verify` to check recorded requests, and `freehand gc --dry-run` to preview storage cleanup. An editor can launch `freehand acp` and communicate over stdin/stdout.


## Build and verify

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
```

The terminal queues new messages while a model works. On supported Responses connections, WebSocket steering can deliver an instruction during the current response. Use Esc or Ctrl-C to stop a turn, press Esc twice for rewind, Ctrl-F for conversation search, Ctrl-O for tool outputs, and Alt-P for the model picker. Paste an image with Ctrl-V or type its quoted path.

The integration tests run the compiled CLI against local scripted HTTP servers and real Bash processes. They cover provider request formats, transcript edits and recovery, session operations, command review, timeouts and MCP. The browser sign-in test exercises a loopback callback with a simulated identity provider. CI runs on Windows, Linux and macOS.

## License

The [original MIT license](LICENSE) and Microsoft Corporation copyright are preserved. The prompt, Bash tool schema and initial pricing table come from the pinned upstream revision.
