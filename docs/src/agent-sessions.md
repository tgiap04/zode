# Agent Sessions Across Restarts

Close Zode with agent tabs open and reopen it, and the tabs come back: the same
agents, in the same panes, named the same way. What this page is about is the
part underneath — whether a tab comes back on the **conversation** it was in,
or on an empty one.

This page is about agents that end with Zode, which is the default. With
[`agents.keep_running`](./managing-agents.md#agents-that-keep-running) on, they
go on in the background and their tabs find them again as they are.

## What is remembered

Per tab, per project:

- which agent it runs
- its mode
- the name you gave it, if you renamed it
- the session it belongs to, and that session's own title as it read the moment
  the tab opened onto it. This is a snapshot, not a live link — it is what the
  tab is called when you have never renamed it, or after you clear a rename, but
  it will not follow the session's title if the transcript gets re-summarized
  later. A tab that started its own session is still called after its agent,
  even once that session's transcript is titled.

The conversation itself is never stored by Zode. It belongs to the agent's own
CLI, in the agent's own directory, and reconstructing it here would mean
inventing it. What Zode keeps is the session's **id**, which it hands back to the
CLI so that the CLI does the continuing.

## Which agents come back on their conversation

This is not the same for every agent, and the reason is a flag:

| Agent       | A tab you opened from history | A tab you opened fresh        |
| ----------- | ----------------------------- | ----------------------------- |
| Claude Code | comes back on its session     | **comes back on its session** |
| Codex       | comes back on its session     | comes back empty              |
| Copilot     | comes back on its session     | comes back empty              |
| opencode    | comes back on its session     | comes back empty              |

Claude Code accepts `--session-id`, so Zode chooses the id **before** starting
the CLI and knows it from that moment on. Codex, Copilot and opencode mint their
own id and do not report it, so a tab you opened fresh has no id for Zode to
write down — and writing down a guess would be worse than writing down nothing,
because the tab would then come back on somebody else's conversation.

Open a Codex, Copilot or opencode session from the history panel and it is
tracked from the start, because the id came from the panel.

## Two cases worth knowing

**A tab you opened and never typed in.** Claude writes its transcript only after
the first message, so a tab you opened yesterday and never used has an id and no
session on disk. It comes back as a working fresh tab that still owns that id —
type in it and the id becomes real.

**A session you deleted.** Deleting a session from the history panel removes the
conversation, not the tab that was in it. A Claude tab starts fresh under its own
id. A Codex, Copilot or opencode tab says the session is not available on this
machine and offers to start a new one, rather than quietly opening a blank
session that looks like a continuation.

Deleting is not the same operation for every agent, though. Claude, Codex and
Copilot transcripts move to the OS trash and can be recovered from there.
opencode owns its sessions in its own store, not a file this editor can move to
the trash, so deleting one asks opencode itself to remove it (`opencode session
delete`). Antigravity has no command that deletes, so Zode removes the
conversation from `~/.gemini/antigravity-cli` itself: its entry in the
conversation list and the files named after it, together with the subagent
conversations it ran. If `agy` has the conversation open, or is writing to that
list at the time, the delete stops, changes nothing, and says so. **Neither can
be undone.** A bulk delete says so explicitly whenever the sweep includes an
opencode or Antigravity session. **Delete all sessions for this project** leaves
conversations that also belong to another folder, or where Zode cannot tell
whether they do, and the question says how many.

Deleting a session that is running in an open tab stops its agent and closes the
tab first, then waits for the agent to exit, so it cannot write the session back.
If the agent is still running after a few seconds, nothing is deleted and Zode
says so. A tab you opened fresh has no session id Zode knows, so while such a tab
of the same agent is running in that folder (for Antigravity, in that project),
the delete is refused: close that tab first.

## Looking through your sessions

The history panel lists the sessions of the open project. Switch **All
projects** on to list those of every folder on this computer, grouped by project
or by day; the switch is off until you turn it on, and Zode remembers it. It is
not offered in a remote project or a collaboration.

Resuming a session of another project opens its folder first, the way opening a
folder does, and then the session in it. A session whose folder is gone says so:
it can be read and deleted, and not resumed, because the CLI would have to run
somewhere else.

The filter button narrows the list by agent, by when the session was last
active, and by whether a tab is showing it. The search box finds words in what
was said. One search reads at most 64 MB of a session and 512 MB in all, tool
output included, so in a larger history some sessions are not searched. Click a
row to read the last few things you and the agent said; reading starts nothing.

## Other CLIs

Sessions of these CLIs are listed, searched, read and resumed on this computer:

| CLI        | Where Zode reads | Resumed with            |
| ---------- | ---------------- | ----------------------- |
| Gemini CLI | `~/.gemini/tmp`  | `gemini --resume`       |
| Cursor CLI | `~/.cursor`      | `cursor-agent --resume` |
| Droid      | `~/.factory`     | `droid --resume`        |
| Kimi       | `~/.kimi-code`   | `kimi --session`        |

`GEMINI_CLI_HOME`, `FACTORY_HOME_OVERRIDE` and `KIMI_CODE_HOME` move the store,
when set to a full path. Zode does not delete or fork these sessions, and does
not list them from a remote host. A session whose folder Zode cannot tell from
the store is left out. Amp, Qwen Code, Goose and Crush are not listed: Zode does
not know the format of what they store.

## Sessions of several accounts

With several [accounts](./managing-agents.md#opencode-devin-and-kimi-code) of
OpenCode or Kimi Code, the history lists, searches and previews the sessions of
all of them, and each row names the account its session ran under. **Own
sign-in** is the one your CLI has outside Zode.

Resuming, forking and deleting happen in that account, whichever is in use now.
**Copy Resume Command** includes the account's folder, so the command works in
your own shell. When the account was removed its sessions are gone with it, and
Zode says so instead of starting another conversation. If the store of one
account cannot be read, its sessions are missing, the panel names that account
at the bottom, and the others are listed as usual.

This is for local projects; a remote host lists the sessions of its own sign-in.
Devin's sessions are not listed.

## Reading what subagents did

Right-click the tab of a Claude Code, Codex or OpenCode session in a local
project and choose **Read Subagents**. It lists the subagents the session
started, finished ones too, and shows what the one you choose said and did. It
is read only, and shows the end of a long conversation. A tab whose session Zode
does not know, such as one you opened fresh with Codex, has no such entry.

## Forked sessions are not tracked

**Continue in New Session…** in the history panel forks a session. The tab
starts the CLI in the folder the session ran in with the agent's own fork flag
(`--resume <id> --fork-session` for Claude Code, `-s <id> --fork` for opencode),
so the new tab starts from the conversation so far. Codex and Copilot have no
fork, so the entry is disabled for them. If the original is gone from the
agent's store, the tab says the session is not available rather than opening a
blank one.

The CLI makes a **new** session id for the branch, and it does not say which, so
Zode cannot write it down. A forked tab is therefore not tracked: after you
restart Zode it comes back empty rather than resuming the branch, which is the
one thing that would be actively misleading. Starting the agent again in that
tab, after its CLI has ended, forks the original once more and gives a new
branch.

## What starting looks like

Restored tabs start their CLI immediately rather than waiting to be clicked, so
the agents are ready when the window is. With several tabs open that means
several CLI processes at startup, each loading its transcript and any MCP servers
it is configured with. The [project footprint
indicator](./project-footprint-indicator.md) on the status bar is where that shows
up.

## Antigravity sessions

Antigravity sessions appear in the history panel for local projects and resume
with `agy --conversation`. Fork is not offered, because the CLI has none.
Delete removes the conversation from Antigravity's own store and cannot be
undone.

## Where Claude Code's transcripts are read from

Zode reads Claude Code's transcripts from the `projects` folder under
`CLAUDE_CONFIG_DIR` when that variable is set to an absolute path, and from
`~/.claude/projects` otherwise. It reads the variable from its own environment.
An empty value and a relative path are ignored: a relative path is relative to
the CLI's working directory, which Zode does not have, so Zode reads the default
folder instead.

Only transcripts named by a session UUID are listed. A `.jsonl` file with any
other name is skipped, because its name is what gets passed to `--resume`, and
Claude Code cannot resume a transcript it did not name that way.

## Remote projects

In a WSL, SSH or dev container window the agent CLI runs on the host, and so do
its transcripts. The history panel lists, resumes, forks and deletes the
sessions stored on that host, and a restored tab resumes on it. Nothing is
copied to your local machine, and a host that cannot be reached is reported instead of being replaced by your local sessions. If the host's Zode server
is older than this Zode, the panel says so; reconnect the window, then refresh.

## Where it is stored

In Zode's own database, beside the rest of the workspace layout — not in your
settings file, and not in the agent's directory. Removing a project's history
removes its tabs' session ids with it.
