# Ubume

One terminal workspace for coding agents: Codex, Claude Code, Antigravity, Mistral Vibe, the
Anthropic API and local models in a single terminal UI. You can switch providers and models
without leaving your session, and every agent gets the same planning, permissions, change review
and recovery workflow.

This is the Rust version of Ubume. It looks and behaves like the TypeScript app and is one
program that needs neither Node nor Bun. The few intentional differences are listed in
[DIVERGENCES.md](DIVERGENCES.md).

> *Ubume* (IsiXhosa) conveys structure, form, embodiment and configuration.

## Install

Download the archive for your system from the
[releases page](https://github.com/golba98/Ubume-CLI/releases), or fetch it from a terminal:

```bash
# darwin-arm64 (Apple Silicon), darwin-x64 (Intel Mac) or linux-x64
system=darwin-arm64
curl -fLO "https://github.com/golba98/Ubume-CLI/releases/download/v0.2.0/ubume-0.2.0-$system.tar.gz"
tar -xzf "ubume-0.2.0-$system.tar.gz"
"./ubume-0.2.0-$system/ubume"
```

Move `ubume` to a folder on your `PATH` to start it from anywhere. The macOS programs are not
notarized: macOS may refuse to open a copy downloaded with a browser, but not one fetched with
`curl`. The npm package `ubume` is still the TypeScript version.

## Build

You need Rust 1.89 or later and a C compiler.

```bash
cargo build --release --locked
./target/release/ubume
```

Development builds (`cargo run`) refuse to start outside a test sandbox, so that work on Ubume
cannot touch your real settings and chats. Use a release build to work with it.

## Providers

| Provider | What it needs |
| --- | --- |
| OpenAI / Codex | The `codex` CLI, installed and signed in |
| Anthropic / Claude | The `claude` CLI, installed and signed in, or `ANTHROPIC_API_KEY` for the Messages API |
| Google | The Antigravity CLI (`agy`), installed and signed in |
| Mistral Vibe | The `vibe` CLI, installed and signed in |
| Local model | A model loaded in LM Studio or Unsloth |

Credentials stay with each provider's own tool. API keys are read from the environment or from
Ubume's private provider configuration.

## Use

```bash
ubume                                        # open the workspace in this folder
ubume --resume <id>                          # open a saved chat

ubume exec "summarize this project"          # run once without the UI; the session is saved
ubume exec --resume <id> "next instruction"  # continue a saved session
ubume exec --file src/main.rs "Review this"  # attach a file
ubume doctor                                 # check your setup
ubume sessions list                          # list saved sessions
```

`ubume --help` lists everything else.

| In the UI | |
| --- | --- |
| `/help` | Show all commands |
| `/model`, `/providers` | Choose a model or a provider |
| `/permissions` | Safety and sandbox controls |
| `/diff`, `/rewind` | Review changes, go back |
| `/resume` | Browse saved sessions |
| Shift+Tab | Change between Plan, Read-only, Auto and Full Access |
| Enter during a run | Queue the next instruction |
| Ctrl+C | Interrupt, or clear the draft; twice on an empty prompt to exit |

## Local models

Ubume runs the agent for local models itself: file and shell tools, approvals, subagents,
workflows and a browser. Shell commands run in the system's sandbox: `sandbox-exec` on macOS,
bubblewrap or Landlock on Linux.

For the browser tools, install Chromium once:

```bash
ubume browser install
```

Password fields and other sensitive fields are covered in every screenshot a model gets. Pages
cannot reach private networks; the only exception is this computer itself, for development servers.
None of this makes it safe to give a model access to accounts you care about.

| Variable | Effect |
| --- | --- |
| `UBUME_BROWSER_ENABLED=0` | Turn the browser tools off |
| `UBUME_BROWSER_EXECUTABLE_PATH` | Use another Chromium |
| `UBUME_DATA_DIR` | Keep Ubume's data in another folder |

## Platforms

Ubume runs on macOS (Apple Silicon and Intel) and on x64 Linux. Windows and ARM Linux are not
supported yet, and there are no builds for them.

## Develop

```bash
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

The program is in `crates/`. `golden/` holds what the TypeScript app answered to recorded inputs;
the tests replay it. The scripts in `parity/` made those recordings and are not part of the
program.

## License

[MIT](LICENSE)
