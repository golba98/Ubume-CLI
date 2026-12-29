<div align="center">

# Ubume

**All your coding agents in one terminal.**

Use Codex, Claude Code, Antigravity, Mistral Vibe and local models side by side,<br>with the same plans, permissions, change review and saved chats for all of them.

[![Release](https://img.shields.io/github/v/release/golba98/Ubume-CLI?color=10b981)](https://github.com/golba98/Ubume-CLI/releases/latest) [![Tests](https://img.shields.io/github/actions/workflow/status/golba98/Ubume-CLI/ci.yml?branch=main&label=tests)](https://github.com/golba98/Ubume-CLI/actions/workflows/ci.yml) [![Built with Rust](https://img.shields.io/badge/built_with-Rust-dea584?logo=rust&logoColor=white)](https://www.rust-lang.org) [![License: MIT](https://img.shields.io/badge/license-MIT-3b82f6)](LICENSE)

[Install](#install) · [Providers](#providers) · [Usage](#usage) · [Commands](#commands-and-keys) · [Local models](#local-models) · [Development](#development)

<img src="assets/ubume.png" width="820" alt="Ubume running in a terminal: a local model has run the tests, edited a file and explained the fix">

</div>

## Why Ubume

- **Switch agents, not tools.** Change provider or model without leaving your session.
- **You decide what runs.** Move between Plan, Read-only, Auto and Full Access with <kbd>Shift</kbd>+<kbd>Tab</kbd>.
- **See and undo changes.** `/diff` shows what an agent changed, and `/rewind` takes you back.
- **Keep typing while it works.** Press <kbd>Enter</kbd> to queue your next instruction.
- **Pick up where you left off.** `/resume` opens saved chats from Ubume, Claude Code, Codex, Antigravity and Mistral Vibe.
- **Bring your own model.** Models in LM Studio or Unsloth get file, shell and browser tools.
- **One native program.** Since 0.2.0 Ubume is written in Rust and needs neither Node nor Bun.

<table>
  <tr>
    <td width="50%"><img src="assets/permission.png" alt="Ubume asking whether a local model may run a shell command"></td>
    <td width="50%"><img src="assets/diff.png" alt="Ubume showing the lines an agent added to a file"></td>
  </tr>
  <tr>
    <td align="center"><strong>Approve</strong> what a local model does</td>
    <td align="center"><strong>Review</strong> every change with <code>/diff</code></td>
  </tr>
</table>

## Install

Ubume runs on macOS and x64 Linux. This puts the `ubume` command in `~/.local/bin`:

```bash
system=darwin-arm64   # Intel Mac: darwin-x64 · Linux: linux-x64

curl -fL "https://github.com/golba98/Ubume-CLI/releases/download/v0.2.0/ubume-0.2.0-$system.tar.gz" | tar -xz
mkdir -p ~/.local/bin && mv "ubume-0.2.0-$system/ubume" ~/.local/bin/
```

Then open a project and start it:

```bash
cd my-project
ubume
```

If your shell can't find `ubume`, add `~/.local/bin` to your `PATH`.

<details>
<summary>Other ways to install, updating, and what isn't supported yet</summary>

- **Download it yourself:** every build and its checksum is on the [releases page](https://github.com/golba98/Ubume-CLI/releases/latest). The macOS builds are not notarized, so macOS may block a copy downloaded with a browser. A copy fetched with `curl` is not affected.
- **Build it from source:** see [Development](#development).
- **npm:** the `ubume` package is still the older TypeScript version, 0.1.18. If you installed it,
  run `npm uninstall -g ubume` so that your shell doesn't start the old one.
- **Updating:** Ubume's own update check only looks at npm, so it doesn't see new GitHub releases
  yet. Get a newer version from the [releases page](https://github.com/golba98/Ubume-CLI/releases/latest).
- **Windows and ARM Linux** are not supported yet.

</details>

## Now written in Rust

Ubume began as a TypeScript app. Version 0.2.0 replaced it with a native Rust program:

- **One file to install.** The interface, the agent for local models and the browser tools are all
  in the `ubume` program.
- **Your setup carries over.** It reads the settings and chats of earlier versions as they are, and
  the screens and commands work the same way.
- **Checked against the original.** The tests replay answers recorded from the TypeScript app, and
  every intended difference is listed in [DIVERGENCES.md](DIVERGENCES.md).

The TypeScript sources are still in the Git history, before 0.2.0.

## Providers

Set up at least one. Ubume uses the tools and sign-ins you already have.

| Provider | What you need |
| --- | --- |
| **OpenAI Codex** | The `codex` CLI, signed in |
| **Anthropic Claude** | The `claude` CLI, signed in, or an `ANTHROPIC_API_KEY` |
| **Google Antigravity** | The `agy` CLI, signed in |
| **Mistral Vibe** | The `vibe` CLI, signed in |
| **Local models** | A model loaded in LM Studio or Unsloth |

Your sign-ins stay with each provider's own tool. API keys are read from the environment or from
Ubume's private provider configuration. Run `ubume doctor` to check your setup.

## Usage

```bash
ubume                                        # open the current folder
ubume "explain this repo"                    # open it with a first prompt
ubume --resume <id>                          # open a saved chat
```

For scripts and quick questions, `ubume exec` runs once without the interface:

```bash
ubume exec "summarize this project"
ubume exec --file src/main.rs "review this"  # attach a file
ubume exec --resume <id> "now add tests"     # continue a saved chat
ubume sessions list                          # find a chat's id
```

`ubume --help` lists everything.

## Commands and keys

| Command | What it does |
| --- | --- |
| `/model` · `/providers` | Choose a model or provider |
| `/reasoning` | Choose how much the model thinks |
| `/plan` | Plan before changing anything |
| `/permissions` | Control what agents may do |
| `/diff` · `/rewind` | Review changes, or go back |
| `/queue` · `/send-now` | Edit queued instructions, or send them right away |
| `/transcript` | See every command and its output |
| `/resume` | Browse saved chats |
| `/usage` | See your account limits |
| `/help` | Show all commands |

| Key | What it does |
| --- | --- |
| <kbd>Shift</kbd>+<kbd>Tab</kbd> | Switch between Plan, Read-only, Auto and Full Access |
| <kbd>Enter</kbd> during a run | Queue the next instruction |
| <kbd>Ctrl</kbd>+<kbd>O</kbd> | Open the model picker |
| <kbd>Ctrl</kbd>+<kbd>T</kbd> | Open the transcript |
| <kbd>Ctrl</kbd>+<kbd>C</kbd> | Interrupt, or clear the draft; twice on an empty prompt to exit |

## Reasoning levels

> [!NOTE]
> This describes the `main` branch. It is not in the 0.2.0 download yet; to try it,
> [build from source](#development).

`/reasoning` and the model picker show the levels each provider reports for a model, so new models
don't need a new version of Ubume.

- **Default** sends no level. The provider's own default applies, or your setting in that tool.
- **Each model keeps its own level.** If a model lacks the one you picked, Ubume uses the nearest
  lower one, or else its lowest, and tells you.
- **Models with a thinking budget** also take a number of tokens, such as `/reasoning 8k`.

## Local models

Load a model in LM Studio or Unsloth, then choose **Local** in `/providers`. Ubume runs the agent
itself, with file and shell tools, approvals, subagents, workflows and a browser. Shell commands
run in your system's sandbox: `sandbox-exec` on macOS, bubblewrap or Landlock on Linux.

To use the browser tools, install Chromium once:

```bash
ubume browser install
```

> [!WARNING]
> Ubume covers passwords and other sensitive fields in the screenshots a model gets, and keeps
> pages away from private networks other than your own computer. That still doesn't make it safe to
> give a model access to accounts you care about.

<details>
<summary>Settings</summary>

| Variable | Effect |
| --- | --- |
| `UBUME_BROWSER_ENABLED=0` | Turn the browser tools off |
| `UBUME_BROWSER_EXECUTABLE_PATH` | Use another Chromium |
| `UBUME_DATA_DIR` | Keep Ubume's data in another folder |

</details>

## Development

You need Rust 1.89 or later and a C compiler.

```bash
git clone https://github.com/golba98/Ubume-CLI.git
cd Ubume-CLI
cargo build --release --locked
./target/release/ubume
```

Use a release build to try your changes. Development builds (`cargo run`) only start inside a test
sandbox, so they can't touch your real settings and chats.

Before opening a pull request, run:

```bash
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

| Folder | What's inside |
| --- | --- |
| `crates/ubume-cli` | The `ubume` program: startup, the app and its slash commands |
| `crates/ubume-core` | Settings, saved chats, providers and `ubume exec` |
| `crates/ubume-agent` | The agent for local models, with its tools, sandbox and browser |
| `crates/ubume-ui` | The screens |
| `crates/ubume-term`, `-layout`, `-text`, `-json` | Terminal, layout, text and JSON building blocks |
| `crates/ubume-testkit` | Test support |
| `golden/` | Recorded answers from the TypeScript version, which the tests replay |
| `parity/` | The scripts that made those recordings |
| `snapshots/` | Recorded screens that the tests compare with |
| `npm/` | Packaging |

## More

- [What's new](VERSIONS.md) and the detailed [changelog](CHANGELOG.md)
- [Differences from the TypeScript version](DIVERGENCES.md)
- [Report a security problem](SECURITY.md)

*Ubume* is an isiXhosa word for structure, form and embodiment.

Released under the [MIT License](LICENSE).
