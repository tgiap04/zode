---
title: Managing Agents
description: Accounts, more agents, MCP servers, skills, token costs, automations, agents that start agents, agents that sleep when idle, and agents that keep running after Zode is quit.
---

# Managing Agents

**Manage** in the agents menu on the rail, or `agent: manage agents` in the
command palette, opens one window for what your agents share. The pages are
described below, followed by the behaviours that are switched on in settings.

## Accounts

Keep several Claude Code and Codex accounts, and choose which one agents run
under. **Add** asks for a name and opens a terminal in which the CLI signs in;
Zode does not see what you type there.

Each account has a config folder of its own inside Zode's data folder, which is
passed to the CLI as `CLAUDE_CONFIG_DIR` or `CODEX_HOME`. Sessions, skills and
similar folders are links to your own, so every account sees the same history,
and settings files are copied over when yours change or are deleted. Settings
that choose a sign-in, a provider or another address to send requests to stay
behind. Your own sign-in is never changed.

- The choice applies to agents started afterwards, in local projects. A running
  agent keeps its account until it is restarted or reaches its limit.
- With an account chosen, the usage indicator shows that account.
- With **Switch when the account in use runs out** on, Zode changes the account
  in use to the one with the most left when its quota is used up, and says so.
  It looks at most every 15 minutes, only while usage is being read. An agent
  that reaches the limit moves too; see [Usage limits](#usage-limits).
- An account cannot be removed while an agent runs under it, in a tab or in the
  background, or while a terminal is signing in to it.
- Removing a Codex account whose sign-in Codex keeps in the system's keyring also
  runs `codex logout` for that account. If that fails, the account is removed all
  the same and the keyring entry stays.

Check that your plan's terms allow using several accounts this way.

## Agents

Every agent Zode can open. The common ones are always in the menus; the others,
such as Aider, Cline, Crush, Kiro and Grok, appear there once their command is
on your `PATH`. **Install…** types the vendor's command into a terminal without
running it. The commands come from the vendors' documentation, and Zode has not
tried each of these CLIs.

## MCP servers

One list, given to every agent that takes MCP servers for a session: Claude
Code, Codex, GitHub Copilot and OpenCode, in local and WSL projects. Paste a
URL, a command, an `mcpServers` block, or the `claude mcp add` line from a
README. A server can be switched off as a whole or for single agents.

Servers in an agent's own settings are left alone and keep working. Changes
apply to agents started afterwards. The list, with any keys in it, is stored as
text in `agent_mcp_servers.json` in Zode's settings folder.

Codex takes servers on its command line only, which other programs can read, so
Zode hands it the ones that run a command through a private file. A remote server
cannot be handed over that way. It is left out for that launch, and Zode says so:

- when its address contains a user name, a password or anything after a `?`,
  which is where keys are given
- inside WSL, when it has headers
- for a Codex installed by npm on Windows, when its address or header names
  contain characters such as `&` or `%`

Zode cannot tell a key in the path of an address, as in
`https://example.com/mcp/<key>`, from the rest of it. Such an address is on
Codex's command line, where other programs on the computer can read it.

Codex does not support SSE servers.

## Skills

Shows the skills in each agent's own folder, and installs more from a Git
repository or a folder on this machine: give `owner/repository`, an address or
the folder's full path, choose the agents, and press
**Install** on the ones you want. Nothing is installed until you do, and nothing
in the repository is run.

A repository over 500 MB, or one that takes over two minutes to fetch, is given
up on. An address with a user name, a password or a `?` in it is refused: leave
the sign-in to git's credential helper.

**Update** and **Remove** are offered for skills Zode installed. A skill that got
another name in its repository is updated in the folder it was installed in. A skill you
have changed since is not overwritten or removed, nor is one of the same name
that came from elsewhere.

## Tokens & Cost

What Claude Code and Codex sessions on this machine used in the last 7, 30 or
90 days, by model, project and day, read from their transcripts. The cost is
what the tokens would come to at API prices, which is not what a subscription
is billed. Models whose price Zode does not know are counted but left out of
the cost.

## Team Work

The tasks agents gave each other, with what each waits for and how it ended,
and the questions they have for you. See
[Agents that start agents](#agents-that-start-agents).

## Automations

Starts an agent on a prompt:

- **on a schedule**: a cron line such as `0 9 * * 1-5`, or `@hourly`, `@daily`
  (9:00) or `@weekly` (Monday, 9:00), in your local time
- **for each new GitHub issue or pull request** in a repository, checked every
  5 minutes with the `gh` command, at most three at a time. `{{number}}` and
  `{{url}}` in the prompt stand for the one it is about.

An optional command runs in the project first, and the run is skipped if it
fails. The agent opens in a tab of the project; a project that is not open is
opened behind your current window.

Automations run only while Zode does. A scheduled run missed by up to an hour
still starts when Zode opens, once however many were missed; after that it is
listed as missed.

When two Zodes are open, such as two release channels, they share one list. The
first to open runs it. The other shows it, can change it, says that it does not
run it, and takes over once the first is quit.

While 16 agents started by automations or by other agents are running,
automations start no more. New issues and pull requests wait for the next look.

Agents started this way always ask for permission, even in a checkout set to
skip the prompts and after a restart, until you turn the prompts off in that
tab. So one can stop and wait for you. For the GitHub triggers,
remember that anyone who can open an issue decides what the agent reads.

## Background

Lists the agents kept running by `keep_running` (below), including any whose tab
was never reopened. **Stop** asks first: it ends the agent at once, whatever it is
doing.

## Agents that start agents

With `agents.orchestration` on, an agent gets tools to start other agents on
tasks, wait for them, exchange messages with them, read their screens and stop
them. Each works in a tab of its own, in the same folder unless the first agent
names another one inside the project. An agent reaches only the ones it started
and the one that started it.

What one agent tells another is marked as an agent's words, line by line, so it
cannot be mistaken for yours. Two agents can exchange at most 100 messages about
a task. An agent can have 6 others working at a time, and 12 open including those
that are done: it can end those, or you can. Tasks
planned before that limit was reached are still started.

An agent that ends its turn is told in its tab when there is news, but only if
Zode can tell when that agent asks for permission. OpenCode 1, and Codex and
Copilot on Windows, do not say: they have to wait for news within their turn, or
you ask them to check their messages. Turning the setting off keeps agents that have the
tools from starting others.

In a project on another machine or in WSL, an agent is started in the folder of
the one that starts it, not in another folder of the project.

**Chains.** A task can wait for others. Zode starts it once they have all
succeeded and gives it their reports. If one of them fails, is stopped or ends
without a report, the tasks that depend on it are skipped, and the agent that
planned them is told.

**Decisions.** An agent can put a question to you, and hold a task back until
you give a certain answer. The question appears above the agent's terminal and
on the **Team Work** page; only you can answer it. Closing the agent's tab drops
its questions and the tasks that have not started.

**Worktrees.** An agent can be started in a Git worktree of its own, on a new
branch named `agent-…` from the last commit, so that agents do not edit the same
files. Changes that are not committed are not in it. The folder follows
`git.worktree_directory`. Zode does not merge or delete these worktrees; do that
from the branch panel. With `agents.own_worktree` on, every started agent gets
one unless the agent starting it says otherwise. When Git fails partway, the new
branch or its folder can be left behind; the message names both. An agent may ask whether you
trust the new folder.

**Status.** An agent can set the status and a one-line note on the card its own
worktree has in the **Branches** panel, so you see how far it is. See
[Notes and Status](./git.md#notes-and-status).

Every agent started this way uses tokens of its own, and always asks for
permission. For Claude Code, Codex, GitHub Copilot and OpenCode.

## Usage limits

When a Claude Code or Codex tab in a local project stops at its usage limit, a
bar above the terminal says so, and:

1. With **Switch when the account in use runs out** on and another account with
   quota left, the agent is restarted on the same conversation under that
   account and told to continue. It does not go back to an account it ran out
   of before that one has reset.
2. Otherwise, with `agents.continue_after_limit` on, which it is by default, it
   is told to continue about a minute after the limit has reset, while Zode is
   open. **Don't Continue** in the bar turns that off for this time, and
   **Continue Now** does it at once. In a session you opened again it is off
   until you choose **Continue After Reset**.

An agent is not continued while something you typed is still at its prompt or may
be, as after choosing from a list with the arrow keys, until you send something
or press Ctrl-C there. Nor is it while it is asking something, or when the limit reset more than a day ago. Zode reads the
limit from Claude Code's transcript and from Codex's screen, so wording a new
version of the CLI changes is missed until Zode is updated.

A Codex tab is moved to another account only when Zode can tell which session is
its own: when no other Codex tab runs in the same folder and one session of that
folder was written since the tab started. It waits for the reset otherwise. A
Codex agent that kept running while Zode was closed is not seen to be at a limit
until something is sent to it.

## Idle agents that sleep

With `agents.hibernate_idle` on, a Claude Code tab that has been idle and out of
sight for `agents.hibernate_after_minutes` has its process ended, which gives
back its memory. Opening the tab starts it again on the same session and
account, and so does a message from another agent.

An agent is left running while it is working, waiting for approval, running
subagents, waiting for its usage limit to reset, part of a group of agents, or
holding something you typed and have not sent. One that kept running while Zode
was closed is left alone until it has finished a turn. Zode cannot see commands the agent left running in the background,
such as a development server: those end with it.

## Agents that keep running

With `agents.keep_running` on, agents in local projects are run by a second,
windowless Zode process. Quit Zode and they go on working; open it again and
their tabs show them as they are now. Closing a tab still ends its agent, and
the process ends when it has no agent left.

After a restart, an agent that kept running:

- no longer has the browser tools and the tools for starting agents, which
  belonged to the Zode that was quit. Restart the agent to get them back.
- shows its state from its screen instead of its hooks.
- may lose its MCP servers when it starts a new conversation, until it is
  restarted.

A session is not opened a second time while an agent in another tab or in the
background is on it, or may be: close that tab, or stop the agent on the
**Background** page, first. Codex does not say which session it is on, so one
that has run in the same folder since before the session was last written may be.

The agents do not survive logging out or restarting the computer. Updating Zode
while they run may end them.

## Settings

In the Settings Editor these are on the **Agents** page, or in your settings file:

```json [settings]
{
  "agents": {
    "orchestration": false,
    "own_worktree": false,
    "continue_after_limit": true,
    "hibernate_idle": false,
    "hibernate_after_minutes": 30,
    "keep_running": false
  }
}
```
