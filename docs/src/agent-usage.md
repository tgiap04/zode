---
title: Agent Usage Indicator
description: What the status bar shows about your coding agents' quotas, the panel and menu it opens, where the numbers come from, what is kept on disk, and when nothing is shown.
---

# Agent Usage Indicator

A small indicator on the left side of the status bar shows how much of each coding agent's quota is used:

```
53% used 1h 17m · 10% used 6d 12h · 0% used Fable
```

Each agent has its own icon. Each `·`-separated group after it is one quota window: a percentage, then a countdown to when it resets. A window with no reset time shows the name of what it covers instead, such as a model. A small bar beside each window shows how full it is. It turns to the warning color at 75% and to the error color at 90%, and it slides to a new value when the number changes.

Seven agents can be read: Claude Code, Codex, GitHub Copilot, Antigravity, OpenCode Go, Gemini CLI and Cursor. An agent that is not set up on your machine takes no space.

**Left-click** the indicator to open the usage panel. **Right-click** it to choose which agents are shown. Both are described below. The related settings are listed under [Status Bar settings](./visual-customization.md#status-bar).

## While numbers are on their way

Each agent is drawn as soon as it answers. Zode does not wait for the slowest one.

Before the first answer, Claude Code and Codex show their icon and `···`.

The refresh mark at the end of the indicator turns during the first read and during a read you asked for. Background reads replace the numbers without it.

A muted warning mark after an agent's numbers means they are not fresh: the last read failed, or they were saved by an earlier run. Open the panel for the reason.

## Numbers kept between runs

Zode saves the last numbers read for Claude Code and Codex, so that they are on the status bar as soon as it starts. They carry the warning mark, and the panel says `from last session`, until every window shown has a fresh number. A running session reports only Claude Code's 5-hour and weekly windows, so while a model's own window is shown the mark stays until the request for usage answers.

Saved numbers are shown only when all of these hold:

- the same account is selected as when they were read
- the same person is still signed in to it, and for Claude Code to the same organization. For the CLI's own sign-in, nothing is restored when Zode cannot tell who that is
- they are less than 24 hours old. Each window has its own age: one that a session has not reported keeps the time it was last read
- the window has not reset since. A window past its reset is left out

The file is `agent_usage.json` in Zode's state folder: `~/.local/state/Zode` on macOS, `~/.local/state/zode` on Linux, `%LOCALAPPDATA%\Zode` on Windows. It holds percentages, reset times, window names and the time each was read. The account is recorded only as hashes, keyed with a random value made for this installation and kept beside it in `agent_usage.key`, so that the numbers file alone cannot confirm who you are. When that key cannot be read or made, nothing is saved or restored. No token, email address, account id or user name is written. On macOS and Linux both files are readable by you alone.

A provider's entry is deleted when a read finds there is nothing to show for it, for example after you sign out or set an `ANTHROPIC_*` override. Remote windows save nothing.

## Remote windows

In a WSL, SSH or dev container window the indicator shows the usage of the account signed in **on the host**, because that is the account its agents spend. It never falls back to the account on this machine.

Only Claude Code and Codex are read on a host. The other five are not shown in remote windows.

When the host's account cannot be read, the indicator shows muted icons, and the panel says why: for example that no one is signed in on that host, that its `codex` CLI is missing, or that the connection is unavailable. A window opened on a collaborator's shared project keeps this machine's account.

## Several accounts

When you have chosen an account under [Managing Agents](./managing-agents.md#accounts), the numbers for Claude Code or Codex in local windows are that account's. Choosing another account reads it at once.

When you sign in again as someone else, or to another organization, under the same account or the CLI's own sign-in, the numbers held for the one before are dropped. Numbers read while you were signing in, or while Zode could not tell who was signed in, are shown but not saved. When another running copy of Zode chooses a different account, this one notices at its next read, or within 30 seconds once a session under that account reports.

With **Switch when the account in use runs out** on, Zode moves to another account when a read shows the one in use is spent. See [Accounts](./managing-agents.md#accounts).

## Usage panel

Left-clicking the indicator opens a panel. It closes when you click outside it.

- A header reading "Usage", a label for which agents are on the bar (`all agents`, `some agents`, one agent's name followed by `only`, or `none on the bar`), and a refresh button that reads every shown agent again.
- A **Detailed** / **Compact** toggle. It writes the `agent_usage_display` setting, so the choice stays after a restart, and it changes both the panel and the status bar. Compact shows only the window closest to running out on the status bar.
- One card per agent that is set up: its icon, its name and a one-line status. The status is a countdown for the window closest to running out, followed by a reason when the numbers are not fresh. In **Detailed**, each window has its own row: name, percentage, bar and reset time in your local time zone. In **Compact**, the card shows one line such as `5h 3%  wk 41%`. An agent with no numbers says why, followed by "No windows reported."

Click a card's header to fold it, and again to unfold it.

Opening the panel, folding a card and switching Detailed/Compact make no network request.

## Right-click menu

Right-clicking the indicator opens a menu with one tick-box per agent: **Claude Usage**, **Codex Usage**, **Copilot Usage**, **Antigravity Usage**, **OpenCode Go Usage**, **Gemini CLI Usage** and **Cursor Usage**. Each writes the matching `status_bar.*` setting.

Right-clicking an _empty_ part of the status bar opens the menu of all status-bar items. Its single **Agent Usage** row switches all seven at once. See [All Settings § Status Bar](./reference/all-settings.md#status-bar).

**Switching off all seven removes the indicator**, and with it this menu. To get it back, use **Agent Usage** in the empty-area menu, the Settings Editor ({#kb zode::OpenSettings}), or your [settings file](./configuring-zode.md#settings-files).

## Where the numbers come from

**Claude Code**: a request to `https://api.anthropic.com/api/oauth/usage` with the access token Claude Code already holds. On macOS the token comes from the keychain; otherwise, and when the keychain has none, from `.credentials.json` in `~/.claude`, or in `CLAUDE_CONFIG_DIR` when that is set. With an account chosen, both the keychain item and the file are that account's. On a remote host the file is read over the connection. The token is read again for each read, and is never stored or logged. This is **not a documented public API**. It can stop working without any change in Zode.

**Claude Code, while a session runs**: a local Claude Code tab (CLI 2.1.80 or newer) gets a status line that prints nothing. It keeps the last report Claude Code hands it in that tab's temporary directory, and Zode takes the 5-hour and weekly percentages and reset times from it, and nothing else, so they move as you work without another request. A model's own window still comes from the request above. With any status line set, Claude Code leaves out some footer hints such as `? for shortcuts`.

A tab gets no such status line when any of these holds:

- **Claude Usage** is switched off
- you or your organization have set a status line, in a settings file or in a `--settings` the command already passes
- a settings file that could set one cannot be read
- the tab's environment, or a settings file under `env`, points Claude Code at another sign-in, key, endpoint or configuration directory, or at another provider (Amazon Bedrock, Google Vertex AI, Microsoft Foundry, Anthropic through AWS or Google Cloud, or a gateway), or a settings file sets `apiKeyHelper`. An `ANTHROPIC_*` variable in the environment does not count for an account you chose, because Zode clears it
- Zode cannot tell who is signed in
- on Windows, Git Bash is not found (`CLAUDE_CODE_GIT_BASH_PATH`, or the one installed with Git)

A report is ignored when its tab runs under an account other than the selected one, or was opened before you signed in again as someone else; open a new tab for that sign-in. A status line you add while a tab is open shows in tabs you open afterwards.

**Codex**: a short-lived `codex app-server` process, asked over JSON-RPC for `account/rateLimits/read`. Zode sends no Codex credential anywhere; the CLI holds its own session. With an account chosen, the process gets that account's `CODEX_HOME`.

**GitHub Copilot**: `gh api /copilot_internal/user`, for the login named in the Copilot CLI's `config.json`. `gh` holds the credential. When `gh` cannot answer, or is signed in as someone else, the CLI's own cached answer is used if it is less than a week old.

**Antigravity**: `agy usage --output-format json`, with `agy` 1.5.22 or newer. Zode does not read the credential.

**OpenCode Go**: a request to `https://opencode.ai/zen/go/v1/usage` with your Go key, taken from opencode's database, its `auth.json` or `OPENCODE_API_KEY`. Only the Go plan has a quota.

**Gemini CLI**: a request to Google's `cloudcode-pa.googleapis.com` with the Google sign-in in `~/.gemini/oauth_creds.json`. It shows the most used model. An expired sign-in is not renewed by Zode; it renews when Gemini CLI runs.

**Cursor**: a request to `https://cursor.com/api/usage-summary` with Cursor Agent's token from its `auth.json`. Newer versions keep the token in the keychain instead. On macOS, Zode reads it there only if you set `status_bar.cursor_usage_from_keychain` to `true`, because macOS asks you to allow it.

## When it shows nothing

An agent with no numbers is left off the status bar. The panel keeps a card for an agent that is set up and says why.

- **Claude Code**: an `ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN` or `ANTHROPIC_API_KEY` override is set (this does not apply to an account you chose), no one is signed in, or the plan has no quota windows.
- **Codex**: the `codex` CLI is not installed, or its answer could not be understood.
- **GitHub Copilot**: the Copilot CLI is not signed in (no card), `gh` is not signed in to the same account and there is no cached answer, or the plan has no quota.
- **Antigravity**: `agy` is missing or was never signed in (no card), is too old, needs you to sign in again, or the plan has no quota.
- **OpenCode Go**: there is no Go key or no Go plan (no card), or the key is refused.
- **Gemini CLI**: there is no Google sign-in (no card), the sign-in is refused, or the account has no quota.
- **Cursor**: Cursor Agent is not signed in (no card), its sign-in has expired or is refused, or it is in the keychain and reading it is off.

A request that fails for a passing reason, such as a timeout or a rate limit, keeps the numbers already shown, with the warning mark.

## Polling

The shown agents are read every 60 seconds while a Zode window is focused. The countdowns are redrawn on the same beat. Copilot and Antigravity are read at most every 5 minutes, because each starts a command-line program. A switched-off agent is not read.

Coming back to the window reads again at once, unless the last read started less than 30 seconds earlier. The refresh button in the panel always reads every shown agent. Clicking the indicator, including its refresh mark, only opens the panel.

A read of Claude Code that has not finished after 30 seconds is given up. When a macOS keychain prompt is refused, or left unanswered for 25 seconds, Zode stops asking the keychain for that account on its own, both for the numbers and when looking for another account with room, so that the prompt is not raised again every minute. Where Claude Code also keeps the sign-in in a `.credentials.json` file, the numbers are read with that meanwhile; otherwise none are read. Zode asks the keychain again when you press refresh, or when Claude Code is signed in as another account or organization; signing in again as the same account does not. While nothing can be shown for that reason, the status bar keeps the agent's icon so that the panel and its refresh button stay within reach. A keychain that is locked and cannot show its prompt is not a refusal: the numbers on screen stay, and Zode asks it again at the next read.

A read of Claude Code that fails with `408`, `425`, a `5xx` or a connection error is tried up to three times. Other answers are not retried:

- **`429` (too many requests)**: background reads of Claude Code wait for as long as the server asks, or for a time that doubles with each refusal, up to 30 minutes.
- **`401` (sign-in refused)**: reads stop until Claude Code holds a new token or you press refresh. A new token that only a held-back keychain has is seen when you press refresh.

See also [Telemetry](./telemetry.md#agent-subscription-quota).
