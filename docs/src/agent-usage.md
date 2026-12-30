---
title: Agent Usage Indicator
description: What the status bar shows about your coding agents' quotas and balances, the popover it opens, where each number comes from, when it is read, what is kept on disk, and when nothing is shown.
---

# Agent Usage Indicator

A small indicator on the left side of the status bar shows how much of each
coding agent's quota you have used:

```
Used  [Claude] 53%  [Codex] 10%  [Kimi] 4%
```

Each agent has its own icon. An agent that is not set up on your machine takes
no space.

**Left-click** the indicator to open the usage popover. **Right-click** it to
choose which agents are read. The related settings are listed under
[Status Bar settings](./visual-customization.md#status-bar).

## What changed

If you used the indicator before:

- Zode reads usage every 15 minutes, not every 60 seconds.
- `agent_usage_display` now defaults to `compact`.
- Seven more agents can be read: Kimi, MiniMax, Grok, ZCode, Muse, Mistral Vibe
  and DeepSeek. Each is on by default and shows nothing until it is set up.
- If you had hidden every usage item, the indicator stays hidden.

## The status bar

The word `Used` or `Remaining` comes once, before the agents. It follows
`agent_usage_percent`. The agent nearest its limit comes first.

`agent_usage_display` chooses how much each agent shows:

- `compact`, the default: one percentage per agent, for its most used window. A
  window that belongs to one model is not picked unless the agent has no other.
  When Claude's separate Fable limit is shown, its name follows the number.
  Hover an agent to read which window the number is.
- `detailed`: every window that still matters, each with a countdown to its
  reset and a small bar. A window blocked by a spent longer one is left out. A
  monthly window shows when it is the only one or when it blocks the others.
  Gemini names its model, and Antigravity names its pools.

A countdown reads like `47m`, `3h 54m` or `6d 7h`. Numbers are green below 80%
used, the warning color from 80% and the error color from 90%.

In a narrow window the indicator shrinks in steps: the bars and status words go
first, then each agent keeps one percentage, then agents fold into a `+N` chip,
those below 80% first. Hover the chip to see what it holds.

The refresh button at the end of the indicator reads every shown agent.

### While numbers are on their way

Each agent is drawn as soon as it answers. While one is first being read it
shows `···` (`--` for Antigravity). A warning triangle means a read failed, or,
after numbers, that they are old. `--` means there is nothing to read. Some
states are written out, such as `Updates when Claude runs`. Open the popover for
the reason.

### Your own format

`agent_usage_format` replaces each agent's numbers on the status bar with your
own template. For example:

```json [settings]
{
  "status_bar": {
    "agent_usage_format": "{provider} {5h}[ ({5h.reset})]"
  }
}
```

| Placeholder                                   | What it becomes                  |
| --------------------------------------------- | -------------------------------- |
| `{provider}`, `{plan}`                        | The agent's name and plan        |
| `{buckets}`                                   | Every window with its percentage |
| `{5h}`, `{5h.reset}`, `{5h.resetAt}`          | The 5-hour window                |
| `{7d}`, `{7d.reset}`, `{7d.resetAt}`          | The weekly window                |
| `{30d}`, `{30d.reset}`, `{30d.resetAt}`       | The monthly window               |
| `{fable}`, `{fable.reset}`, `{fable.resetAt}` | Claude's Fable window            |
| `{balance}`                                   | DeepSeek's balance, else empty   |

A percentage includes the `%` sign and follows `agent_usage_percent`. `.reset`
is a countdown, `.resetAt` is a local time such as `14:30`. A part in `[...]`
is left out when a placeholder inside it is empty. Brackets with no placeholder
stay as typed, as does an unknown `{name}`. Groups do not nest.

## The popover

The popover has a header, one row per agent, and two links: **Usage details &
history** and **Manage Accounts…**.

The header has a refresh button and a **Usage options** menu. **View** picks
**Detailed** or **Compact** and **Show** picks **Left** or **Used**. They write
`agent_usage_display` and `agent_usage_percent`.

A row shows the agent, its plan when the provider states one, and its windows.
In Detailed each window has a percentage, a bar and a reset countdown. A row can
also show:

- a refresh button that reads that agent alone, after some failures and for
  lapsed or full windows. Not every agent offers it
- a **Sign in** button, where the accounts page has a card for the agent
- a balance or credits
- for Claude or Codex signed in with an API key: an estimate of today's spend,
  such as `today $4.20 · 1.2M tok`. It comes from the session logs on this
  machine, priced at API list prices. It is not your bill

Click a row, or select it with the arrow keys and press right, to open its
detail panel: every window with its reset, usage credits or balance, and a
switch between **Used** and **Left**. Left goes back and Escape closes.

For Claude and Codex the detail panel also lists your other
[accounts](./managing-agents.md#accounts) and their usage, with **Add another
account…**. Zode reads them only while the list is on screen, at most once a
minute each, and keeps those numbers in memory only.

A row that has no numbers says why, for example `Network issue`, `Signed out`,
`Sign-in expired`, `Limited`, `No subscription`, `Updates when Codex runs`,
`Keychain access is off` or `Refresh failed`.

### Using a reset

Claude and Codex accounts can hold limit resets. **Use reset** appears for the
account in use when:

- a limit is spent, or for Claude the service says you are at your limit
- the account holds a reset for it
- Zode can tell who is signed in
- the window is not a remote one, and for Claude **Check Claude usage** is on

Using one spends one of the account's resets, and you cannot undo it. Zode
always asks first. If Zode cannot confirm what happened, it says the reset may
have been used. **Retry** sends the same request again, so it does not spend a
second reset. It stays, even when the account's list no longer shows that reset,
until the service says how it ended or the limit is lifted. A try that has had no
answer for 8 days is forgotten: the weekly limit has refilled by then, and the
next press is a new reset.

## Right-click menu

Right-clicking the indicator opens a menu with one tick-box per agent, from
**Claude Usage** to **DeepSeek Balance**. A switched-off agent is not read.

The menu of an empty part of the status bar has a single **Agent Usage** row
that switches all of them. **Switching off all of them removes the indicator**,
and with it its menu. Use **Agent Usage**, the Settings Editor
({#kb zode::OpenSettings}) or your
[settings file](./configuring-zode.md#settings-files) to get it back. Before
you edit that file by hand, press **Backup and Update** if Zode offers it, or
name every `*_usage_button` you care about:
[the first seven also decide for the later ones](./reference/all-settings.md).

When nothing is set up, the indicator offers **Configure usage tracking**. Its
card has **Connect an account** and **Hide from status bar**. Hiding it is
permanent.

## Where the numbers come from

Zode runs the agent's own program, or asks the provider with the sign-in or key
the agent already has. Each credential goes only to its own provider.

Many of these are **undocumented endpoints**: Claude, Codex's fallback,
Gemini, OpenCode Go (key and console), Kimi, MiniMax, Grok, ZCode, Cursor,
Copilot and Mistral Vibe. They can change or stop working without any change in
Zode.

### Claude

A request to `api.anthropic.com` with Claude Code's access token. On macOS the
token comes from the keychain, and from `.credentials.json` when the keychain
has none. Elsewhere it comes from `.credentials.json` in `~/.claude`, or in
`CLAUDE_CONFIG_DIR` when that is a full path. With an account chosen, that
account's sign-in is used.

It shows the 5-hour, weekly and Fable windows, usage credits, the plan and
resets. To ask about resets Zode runs `claude --version`.

Nothing is shown when no one is signed in or the plan has no quota windows. With
`ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN` or `ANTHROPIC_API_KEY` set, you
are billed for a key, not a plan: Zode shows today's estimated spend instead.
This does not apply to an account you chose.

**While a session runs**, a local Claude Code tab (CLI 2.1.80 or newer) gets a
status line that prints nothing. Zode takes the 5-hour and weekly numbers from
it, so they move as you work without another request. With any status line set,
Claude Code leaves out some footer hints such as `? for shortcuts`. A tab gets
no such status line when:

- **Claude Usage** is off
- you or your organization set a status line, or a settings file that could set
  one cannot be read
- the tab's environment or a settings file points Claude Code at another
  sign-in, key, endpoint, provider or configuration directory, or sets
  `apiKeyHelper`
- Zode cannot tell who is signed in
- on Windows, Git Bash is not found

A report is ignored when its tab runs under an account other than the selected
one, or was opened before you signed in as someone else.

**Check Claude usage** is a switch on the accounts page
(`claude_usage_polling`). Turn it off and Zode makes no request with your Claude
login: no usage, no credits, no other accounts, no resets. Only the 5-hour and
weekly numbers from a running session are shown.

### Codex

Zode starts `codex app-server` and asks it for your rate limits, with the chosen
account's `CODEX_HOME`. When it cannot answer, or leaves something out, Zode
reads the token in Codex's `auth.json` and asks `chatgpt.com`. It never saves or
changes that token. Other accounts are asked at `chatgpt.com` only. A token that
is refused three times is sent again only when you ask.

It shows the windows Codex reports, the plan, credits and resets. Signed in with
an API key, it shows today's estimated spend. Nothing is shown when `codex` is
missing or no one is signed in. A sign-in kept in the system keyring is read
only through `codex app-server`.

### Gemini

A request to `cloudcode-pa.googleapis.com` with the Google sign-in in
`~/.gemini/oauth_creds.json` (`GEMINI_CLI_HOME` moves it). The project comes
from `GOOGLE_CLOUD_PROJECT` or `GOOGLE_CLOUD_PROJECT_ID` when set. It shows the
most used model. Zode does not renew a lapsed sign-in; it renews when Gemini CLI
runs. Nothing is shown without that file.

### Antigravity

Zode runs `agy usage --output-format json`, with `agy` 1.5.22 or newer. It does
not read the credential. It shows 5-hour and weekly windows per pool. Nothing is
shown when `agy` is missing or was never signed in.

### OpenCode Go

The key is the one you saved in Zode, or else OpenCode's own: its database
`opencode.db`, then `OPENCODE_AUTH_CONTENT`, then `auth.json`, then
`OPENCODE_API_KEY`. Zode asks `opencode.ai` and shows the 5-hour, weekly and
monthly windows.

If no key answers and you saved a session cookie, Zode reads the `opencode.ai`
console instead, including a prepaid Zen balance. Nothing is shown with neither
a key nor a cookie.

### Kimi

Needs the `kimi` or `kimi-code` program. Zode reads the sign-in under
`KIMI_CODE_HOME` or `~/.kimi-code` and asks `api.kimi.com`, or the address in
Kimi's `config.toml`, `KIMI_CODE_BASE_URL`. HTTPS is required. It shows 5-hour,
weekly and monthly limits. An expired session is not renewed: run `kimi`, then
refresh. Nothing is shown without the program or the sign-in.

### MiniMax

Needs a saved API key or session cookie. The key is used first. Zode asks
`platform.minimax.io`, or for the China endpoint `minimaxi.com`
(`minimax.cn` too with a cookie). A cookie must include `_token`. It shows the
short window and the weekly window. Nothing is shown with neither saved.

### Grok

Needs the `grok` program. Zode reads `auth.json` under `GROK_HOME` or `~/.grok`
and asks `cli-chat-proxy.grok.com`, or `GROK_CLI_CHAT_PROXY_BASE_URL`. For a
sign-in issued by Cursor it runs `grok usage --json` instead. For a lapsed
sign-in it runs `grok sessions list` to renew it, at most once every 5 minutes.
It shows a weekly or monthly window. Nothing is shown without the program or the
sign-in.

### ZCode

This is the GLM Coding Plan. Zode uses a saved API key, or else the sign-in of
the ZCode app (`~/.zcode/v2`, or `ZCODE_DATA_BASE_DIR`), or else the ZCode CLI's
`~/.zcode/cli/config.json`. It asks `api.z.ai` or `open.bigmodel.cn` (the CLI
file may also name `dev.bigmodel.cn`). It shows 5-hour, weekly and monthly MCP
windows and the plan level. A sign-in sealed by the system keychain cannot be
read: save a key instead. Nothing is shown without a key or a sign-in.

### Muse

Zode runs `muse usage --json`, with `muse` 1.4.13 or newer, and turns off its
automatic update and login for that run. It shows the session and weekly windows
and the tier. Nothing is shown when `muse` is missing, too old, not signed in or
has no allowance.

### Mistral Vibe

The sign-in is looked for in this order: `MISTRAL_API_KEY`, the `.env` in
`VIBE_HOME` or `~/.vibe`, then the system keyring (an API key, then Vibe's
browser login). The keyring is looked at only when the Vibe folder exists, or
when you refresh. On macOS the browser login cannot be read, and reading a key
item can raise a keychain prompt. Zode asks `api.mistral.ai` and shows the
monthly budget. Nothing is shown with no sign-in.

### Cursor

The token comes from Cursor Agent's `auth.json` (`~/.cursor` on macOS,
`%APPDATA%\Cursor` on Windows, `~/.config/cursor` on Linux). Newer versions keep
it in the macOS keychain. Zode reads it there only with
`cursor_usage_from_keychain` set to `true`, because macOS asks you to allow it.
Zode asks `cursor.com` and shows plan usage for the billing cycle, on-demand
usage and the plan. Nothing is shown when Cursor Agent is not signed in.

### Copilot

Zode takes the login from the Copilot CLI's `config.json` and runs
`gh api /copilot_internal/user` for it, so `gh` holds the credential. When `gh`
cannot answer, the CLI's cached answer is used if it is at most a week old. It
shows AI credits, chat and completions, and the plan. Nothing is shown without a
Copilot CLI login.

### DeepSeek

The key is the one you saved, or else `DEEPSEEK_API_KEY`. Zode asks
`api.deepseek.com` and shows your prepaid balance, not a percentage. Nothing is
shown without a key.

## Usage sources

The accounts page of **Manage Agents** has a **Usage sources** section. Four of
its cards take a key or cookie:

| Card            | What you can save       | Other fields                    |
| --------------- | ----------------------- | ------------------------------- |
| DeepSeek API    | API key                 |                                 |
| MiniMax         | Session cookie, API key | Endpoint, group ID, model names |
| OpenCode Go     | API key, session cookie | Workspace ID                    |
| GLM Coding Plan | API key                 | Plan site                       |

Gemini, Antigravity, Grok, Cursor, GitHub Copilot and Mistral Vibe have a card
that says whether their CLI is signed in, how to sign in, and what was last read.
You sign in with the CLI itself.

A saved key or cookie is never shown again. You can replace it or remove it.
Saved values go to the system credential store, and each release channel
(stable, preview, nightly) has its own. A development build keeps them as plain
text in `development_credentials` in Zode's config folder, unless
`ZODE_DEVELOPMENT_USE_KEYCHAIN` is set. The other fields are
[settings](./reference/all-settings.md#agent-usage).

`DEEPSEEK_API_KEY`, `OPENCODE_API_KEY`, `OPENCODE_AUTH_CONTENT` and
`MISTRAL_API_KEY` are used without asking you, each only for its own provider.
To stop that, switch the agent off in the right-click menu.

## When it is read

While a Zode window is focused, shown agents are read every 15 minutes. Coming
back to Zode reads again if the last read is more than 5 minutes old. Refresh
reads at once.

- After a failure, Claude, Codex, Antigravity, Kimi and Grok are retried after
  30 seconds, doubling up to 15 minutes. The others wait for the next full read.
  Failures that need you, such as a missing subscription or sign-in, are not
  retried on a timer.
- Zode waits as long as a server's `Retry-After` asks. After a rate limit, Claude
  waits at least 5 minutes, then 15, 30 and 60 for repeated ones.
- A Claude token that is refused is not sent again. Reads resume when Claude Code
  holds a new one.
- Old numbers stay, with a warning mark, for 30 minutes after an ordinary
  failure, and for up to 24 hours after a rate limit or while an agent has yet to
  renew its sign-in. A window past its reset is dropped.

On macOS, when a keychain prompt for Claude is refused or left unanswered for 25
seconds, Zode does not ask again until you refresh or sign in as someone else.

## Numbers kept between runs

Zode saves the last numbers for Claude and Codex, so they are on the status bar
as soon as it starts. They carry the warning mark until a fresh read. They are
shown only when the same account is selected, the same person is signed in, they
are less than 24 hours old and the window has not reset.

### What is stored where

The state folder is `~/.local/state/Zode` on macOS, `~/.local/state/zode` on
Linux and `%LOCALAPPDATA%\Zode` on Windows.

| File or place               | What it holds                                                                                                         |
| --------------------------- | --------------------------------------------------------------------------------------------------------------------- |
| `agent_usage.json`          | Claude and Codex: percentages, reset times, plan, read times, a hashed account. No money                              |
| `agent_usage.key`           | A random value for this installation, used for the hashes                                                             |
| `agent_usage_readings.json` | The history below                                                                                                     |
| `agent_usage_resets.json`   | Resets being used or used: provider, hashed person, request and reset ids, the kind of reset, times. No token or name |
| System credential store     | Keys and cookies you saved                                                                                            |
| Zode's database             | Which keys are saved, and that you hid the setup card                                                                 |

Lock files sit beside the JSON files; those for saved keys and cookies sit in the
database folder. Token totals for the spend estimate are
cached with those of the **Tokens & Cost** page. Programs that Zode
runs for usage start in a `usage-probe` folder in Zode's temporary folder.

### History

`agent_usage_readings.json` keeps 14 days of percentages and reset times for each
agent, account and window, and longer after a break: a stretch without a reading
counts as one day at most. A file from another version, or a damaged one, is
renamed to end in `other-version.json` or `damaged.json`, and a new one begins. Accounts are hashes: no names or e-mail addresses. A
remote host's readings include the name the host is shown by.

Removing a Claude or Codex account removes its history. **Quota history** on the
**Tokens & Cost** page draws one chart per account. Zode keeps no account list
for the other agents: it tells their accounts apart by the sign-in, key or
cookie that answered, and labels every chart but that of the one signed in now
**Another sign-in**. A new key or a re-pasted cookie can start a new chart, as
can a rewritten sign-in that names no user. Copilot and Muse name no account, so
each has one chart, as does Antigravity when its sign-in is in the keychain.
History recorded before Zode told these accounts apart is drawn on the chart of
the account seen first.

## Remote windows

In a WSL, SSH or dev container window the indicator shows the usage of the
account signed in **on the host**, because that is the account its agents spend.
It never falls back to the account on this machine. Only Claude and Codex are
read on a host. When Codex needs the fallback there, its token is read from the
host and sent from this machine to `chatgpt.com`.

When the host's account cannot be read, the popover says why. A window on a
collaborator's shared project keeps this machine's account.

## Several accounts

When you have chosen an account under
[Managing Agents](./managing-agents.md#accounts), the numbers for Claude or
Codex in local windows are that account's. Choosing another reads it at once.
When you sign in as someone else, the old numbers are dropped.

With **Switch when the account in use runs out** on, Zode moves to another
account when a read shows the one in use is spent. It asks the other accounts
then, not only when the list is open.

See also [Telemetry](./telemetry.md#agent-subscription-quota).
