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

The status bar can show how much of each coding agent's subscription quota is
used — see [Agent Usage Indicator](./agent-usage.md) for the full picture.
Unlike the requests above, this one is not triggered by an explicit action: the
agents that are shown are read every 60 seconds while a window is focused. An
agent you switch off, or one that is not set up on your machine, is not read.

It carries no editor telemetry and never touches this build's (removed)
telemetry pipeline. Each agent's own credential goes to that agent's own
service and nowhere else:

- **Claude Code**: your Claude OAuth access token, read fresh from the keychain
  or `~/.claude/.credentials.json` for each request to Anthropic's usage
  endpoint.
- **OpenCode Go**, **Gemini CLI** and **Cursor**: the key or sign-in that CLI
  keeps on your machine, sent to `opencode.ai`, Google's
  `cloudcode-pa.googleapis.com` and `cursor.com` respectively.
- **Codex**, **GitHub Copilot** and **Antigravity**: nothing credential-shaped
  leaves this editor. Zode runs `codex app-server`, `gh` and `agy`, and each
  holds its own session.

While a Claude Code tab runs, Zode also takes the percentages Claude Code
reports in that tab. That is a file on your machine and makes no request.

The last numbers for Claude Code and Codex are kept in `agent_usage.json` in
Zode's state folder so that they show at the next start. It holds percentages
and times, and the account only as hashes keyed to this installation: no token,
email address or account id. See
[Numbers kept between runs](./agent-usage.md#numbers-kept-between-runs).

## Verifying this yourself

The claims above are meant to be checkable rather than taken on trust:

- `rg -n "MINIDUMP_ENDPOINT|multipart|telemetry/events" crates/` returns nothing.
- `crates/telemetry/src/telemetry.rs` is a no-op — read it; it is a few dozen lines.
- Watch the process with a network monitor and confirm that editing, saving and
  quitting produce no outbound traffic.
