---
title: Telemetry
description: "This build collects no telemetry and sends no usage or crash data."
---

# Telemetry

**This build collects no telemetry.** Nothing about your usage, your projects, or
your crashes is recorded or transmitted.

This is not a setting you have to find and switch off — it is a property of the
build. The code that gathered events, the code that uploaded them, and the crash
reporter were all removed rather than disabled:

- No usage or metric events are recorded, and there is no event queue or log to
  upload. The `telemetry::event!` macro that the rest of the editor calls discards
  its argument.
- No crash reports or [minidumps](https://learn.microsoft.com/en-us/windows/win32/debug/minidump-files)
  are captured or uploaded. Hang traces are still written, but only to a local file
  under your own data directory, and nothing reads them but you.
- The optional Zode account exists only to sync your own `settings.json` and
  `keymap.json`, and it is off until you sign in. It records nothing about how you
  use the editor, and what it does store is encrypted on your machine with a key
  the server never receives — `legal/privacy-policy.md` in the repository has the
  mechanism in full.
- There is no third-party analytics or crash-reporting service in the dependency
  tree.

## The `telemetry` setting

A `telemetry` key is still accepted in `settings.json`:

```json [settings]
"telemetry": {
    "diagnostics": false,
    "metrics": false
},
```

It is parsed, but **nothing acts on it** — there is no collection for it to
enable or disable. It remains only so that existing settings files keep loading
unchanged. Setting either value to `true` does not cause anything to be collected.

## What still reaches the network

Removing telemetry is not the same as never opening a socket. This build still
makes deliberate outbound requests, and it is worth being precise about them:

- **Extension downloads**, when you browse or install an extension.
- **Language server downloads**, when a language you open needs a server that is
  not already on your machine.
- **Database driver downloads**, the first time you connect to a database engine.
  The request carries the driver name and version — not your connection string,
  your credentials, or your queries.
- **The update check**, once each time Zode starts and whenever you run
  _Check for Updates_. It reads this repository's published releases and sends
  no identifier. The check at start is the one request in this list you do not
  start yourself; it downloads nothing until you choose _Update_, and builds
  installed by a package manager skip it.
- **Settings sync**, if you signed in and turned it on. It uploads your
  `settings.json` and `keymap.json` as ciphertext the server cannot read.
- **Remote development**, when you connect to a host you chose yourself.

These are downloads and connections you initiate, and none of them carry usage
data. One more outbound connection does not fit that description, so it gets
its own section below.

## Agent subscription quota

The status bar can show how much of each coding agent's quota or balance is
used. See [Agent Usage Indicator](./agent-usage.md) for the full picture. Unlike
the requests above, this one is not triggered by an explicit action: shown
agents are read every 15 minutes while a window is focused, and sooner after a
failure or when you come back. An agent you switch off, or one that is not set
up, is not read.

It carries no editor telemetry and never touches this build's (removed)
telemetry pipeline. Each agent's own credential goes to that agent's own
provider and nowhere else.

| Agent         | Contacted                                                        |
| ------------- | ---------------------------------------------------------------- |
| Claude        | `api.anthropic.com`                                              |
| Codex         | through `codex app-server`; `chatgpt.com` when it cannot answer  |
| Gemini        | `cloudcode-pa.googleapis.com`                                    |
| Antigravity   | through `agy`                                                    |
| OpenCode Go   | `opencode.ai`                                                    |
| Kimi          | `api.kimi.com`, or the address in your Kimi configuration        |
| MiniMax       | `platform.minimax.io`, or `minimaxi.com` and `minimax.cn`        |
| Grok          | `cli-chat-proxy.grok.com`, or your override; through `grok`      |
| ZCode         | `api.z.ai`, `open.bigmodel.cn` or `dev.bigmodel.cn`              |
| Muse          | through `muse`                                                   |
| Mistral Vibe  | `api.mistral.ai`                                                 |
| Cursor        | `cursor.com`                                                     |
| Copilot       | through `gh`, to the GitHub host of your Copilot CLI login       |
| DeepSeek      | `api.deepseek.com`                                               |

Using a limit reset, which you confirm each time, goes to `api.anthropic.com`
or, for Codex, through `codex app-server` or to `chatgpt.com`.

Keys in `DEEPSEEK_API_KEY`, `OPENCODE_API_KEY`, `OPENCODE_AUTH_CONTENT` and
`MISTRAL_API_KEY` are used without asking, each for its own provider. While a
Claude Code tab runs, Zode also takes the percentages it reports there. That is
a file on your machine and makes no request.

Zode keeps `agent_usage.json`, `agent_usage.key`, `agent_usage_readings.json`
(14 days of history) and `agent_usage_resets.json` in its state folder. They
hold percentages, times and hashed accounts: no token, key or e-mail address.
The history also holds the display name of a remote host. Keys and cookies you
save go to the system credential store (on a development build, a plain text
file). See
[Numbers kept between runs](./agent-usage.md#numbers-kept-between-runs).

## Verifying this yourself

The claims above are meant to be checkable rather than taken on trust:

- `rg -n "MINIDUMP_ENDPOINT|multipart|telemetry/events" crates/` returns nothing.
- `crates/telemetry/src/telemetry.rs` is a no-op — read it; it is a few dozen lines.
- Watch the process with a network monitor and confirm that editing, saving and
  quitting produce no outbound traffic.
