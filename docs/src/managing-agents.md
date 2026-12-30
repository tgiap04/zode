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
under. [OpenCode, Devin and Kimi Code](#opencode-devin-and-kimi-code) can have
several too, with differences described below. **Add** asks for a name and opens a terminal in which the CLI signs in;
Zode does not see what you type there.

Each account has a config folder of its own inside Zode's data folder, which is
passed to the CLI as `CLAUDE_CONFIG_DIR` or `CODEX_HOME`. Sessions, skills and
similar folders are links to your own, so every account sees the same history,
and settings files are copied over when yours change or are deleted. If the copy
in an account's folder was changed there, Zode keeps it as `<name>.set-aside`
(then `<name>.set-aside-2`, and so on) before replacing it, unless that content is already set aside. Settings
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
- Removing a Claude Code or Codex account also deletes, for good, what only that
  account's folder holds, such as `file-history`, `plans` or `history.jsonl`. The
  question lists those entries, at most 8 and then how many more there are. What
  the account shares with your own setup is kept.
- Removing a Codex account whose sign-in Codex keeps in the system's keyring also
  runs `codex logout` for that account. If that fails, the account is removed all
  the same and the keyring entry stays.

Check that your plan's terms allow using several accounts this way.

### OpenCode, Devin and Kimi Code

These can have several accounts too, added from the same page. They differ from
the two above because the CLI keeps its sessions beside its sign-in:

- **Each account has its own sessions.** One account does not see another's, and
  they are not shared with your own sign-in.
- **Resuming goes back to the account a session ran under**, whichever is in use
  now. If that account was removed, Zode says so and does not resume.
- **Removing an account deletes its sign-in and its sessions.** Zode asks first,
  and this cannot be undone. Zode only deletes the folder it made for the
  account, and refuses if that folder has been replaced by a link.
- **There is no usage indicator per account and no automatic switching.** Those
  are for Claude Code and Codex.

Zode passes the account's folder to the agent it starts, and to nothing else:
your own shells keep your own sign-in.

| CLI       | Set for the agent                                | Still shared with your own sign-in |
| --------- | ------------------------------------------------ | ---------------------------------- |
| OpenCode  | `XDG_DATA_HOME`, `XDG_STATE_HOME`, `OPENCODE_DB` | Settings, plugins and skills       |
| Devin     | `XDG_DATA_HOME`, `XDG_STATE_HOME`, `DEVIN_HOME`  | Settings                           |
| Kimi Code | `KIMI_CODE_HOME`                                 | Nothing: settings start out empty  |

Commands the agent runs get these variables as well, so a tool that follows
`XDG_DATA_HOME` keeps its data in the account's folder while an agent runs it.

A variable that would win over the account, such as `OPENCODE_API_KEY`,
`OPENCODE_AUTH_CONTENT` or `KIMI_CODE_BASE_URL`, is emptied for that agent. Keys
for a model provider, such as `ANTHROPIC_API_KEY`, are left alone: OpenCode
offers that provider in every account.

Accounts are for local projects. In a remote project these agents use the
sign-in of the remote host. Devin accounts are not offered on Windows, where its
CLI does not go by these variables.

Antigravity, Copilot and Gemini CLI have no accounts here. Their sign-in is kept,
or may be kept, in the system's keychain, where a folder of its own does not
separate one account from another.

## Agents

Every agent Zode can open. The common ones are always in the menus; the others,
such as Aider, Cline, Crush, Kiro and Grok, appear there once their command is
on your `PATH`. **Install…** types the vendor's command into a terminal without
running it. The commands come from the vendors' documentation, and Zode has not
tried each of these CLIs.

**Check Versions** asks each installed CLI for its version and, for Claude
Code, Codex, Copilot, OpenCode, Gemini CLI, Qwen Code and Pi, asks the npm
registry for the newest one. Nothing is checked or sent until you press it.
**Update…** types the CLI's own update command into a terminal without running
it; it is offered when a newer version exists, or when Zode cannot tell.

## MCP servers

One list, given to every agent that takes MCP servers for a session: Claude
Code, Codex, GitHub Copilot and OpenCode, in local and WSL projects. Paste a
URL, a command, an `mcpServers` block, or the `claude mcp add` line from a
README, or add one of the **Well-known servers** with one click. A server can be
switched off as a whole or for single agents.

A server you add by pasting a URL or a command takes its name from that text. If a
different server already has that name, the new one gets a number after it. A name
you give yourself, in an `mcpServers` block or with `claude mcp add <name>`,
replaces the server that has it.

Servers in an agent's own settings are left alone and keep working. Changes
apply to agents started afterwards. The list, with any keys in it, is stored as
text in `agent_mcp_servers.json` in Zode's settings folder.

The config each agent tab is given for its servers sits in a private
`zode-mcp-*` folder in the temporary folder, removed when the tab closes. One
left by a Zode that was killed is removed at the next start. Folders left by
older versions of Zode stay, and you can delete them by hand while no Zode is
running.

Codex takes servers on its command line only, which other programs can read, so
Zode hands it the ones that run a command through a private file. A remote server
with headers goes the same way: Codex runs `zode --run-mcp`, which speaks to the
server itself, so neither the headers nor the address are on Codex's command line
or in its environment. Zode makes those requests with its own proxy settings and
refuses a redirect to another origin. Inside WSL such a server is left out for that
launch, and Zode says so. If such a server refuses a request (401), the agent is
told to check the headers saved for it, or to sign in.

A remote server without headers is named on Codex's command line. It is left out,
and Zode says so:

- when its address contains a user name, a password or anything after a `?`,
  which is where keys are given
- for a Codex installed by npm on Windows, when its address contains characters
  such as `&` or `%`

Zode cannot tell a key in the path of an address, as in
`https://example.com/mcp/<key>`, from the rest of it. The address of a server
without headers is on Codex's command line, where other programs on the computer
can read it.

Codex does not support SSE servers.

### Signing in to a server

A remote server that asks for a sign-in gets a **Sign In** button. It opens your
browser, and one sign-in serves every agent. **Sign Out** deletes the sign-in
from this computer, and so does removing the server. Agents that are already
running lose their access with their next request. The server itself is not told,
so end the session on its website if you want it gone there too.

- The tokens are kept in the system's credential store: the Keychain on macOS,
  the Credential Manager on Windows, the Secret Service on Linux. They are never
  written to `agent_mcp_servers.json`. A development build of Zode keeps them in
  a plain file instead.
- Agents are not given the tokens. They are given a command of Zode's that
  passes messages on to the server and adds the token itself, only for the
  address you added.
- Every agent Zode starts on this computer can use the server as you, unless you
  switch the server off for it.
- A sign-in does not reach into WSL or SSH projects. In WSL the server is left
  out and Zode says so. Agents in SSH projects get no servers from this list.

Some servers only take a key, or only let in programs their maker has approved.
Zode says when it cannot sign in. Give such a server a key as a header, if its
maker offers one.

### Checking a server

**Check** starts the server, or connects to it, counts its tools and lets go of
it again. It gives up after 15 seconds and shows what went wrong. Zode checks a
remote server by itself when you add it or sign in, but runs a command only when
you press the button or start an agent. Servers of the older SSE kind cannot be
checked or signed in to.

### Copying servers from your agents

**Look for Servers** lists the servers in the settings of Claude Code, Codex,
GitHub Copilot and OpenCode, and those Claude Code has for the open project,
including its `.mcp.json`. Each is shown with the file it is from. Tick the ones
to copy; nothing is ticked beforehand, and the agents' files are only read.

Values in your own files that look like keys are shown as `••••`, but are copied
with the server. Somebody else may have written the servers in a project's files,
so those are shown in full, keys included: read what each one runs before you
tick it. A server in your list is never replaced: a copy with the same name gets
a number after it.

## Skills

Shows the skills in each agent's own folder, and installs more from a Git
repository or a folder on this machine: give `owner/repository`, an address or
the folder's full path, choose the agents, and press
**Install** on the ones you want. Nothing is installed until you do, and nothing
in the repository is run.

**Show Files** lists what a skill would install, with sizes, and opens any of those
files read-only. Opening one closes the window; reopen **Skills** and the same list
is there. What gets installed is the copy that was fetched and shown, even if the
repository has moved on since. If the fetched files change after they were listed, **Install** refuses until you list them again, hidden or not.

A repository over 500 MB, or one that takes over two minutes to fetch, is given
up on. An address with a user name, a password or a `?` in it is refused: leave
the sign-in to git's credential helper.

**Update** and **Remove** are offered for skills Zode installed. **Update** fetches
the skill again and shows the old and the new commit and the files added, changed
and removed. Nothing is replaced until you press **Replace**, and if nothing changed
it says the skill is up to date. For a skill from a folder, or one installed by an
earlier version of Zode, the installed version is unknown and every file is listed.
An update applies to every agent the skill is installed in; if any of those copies
was edited, none is replaced. A copy you remove while Zode is asking is not put back, and Zode names its agent. A skill that got
another name in its repository is updated in the folder it was installed in. A skill you
have changed since is not overwritten or removed, nor is one of the same name
that came from elsewhere. **Update** and **Remove** also refuse when the skill's
folder holds a `.git` or anything else Zode did not install.

## Tokens & Cost

What Claude Code and Codex sessions on this machine used in the last 7, 30 or
90 days, by model, project and day, read from their transcripts. The cost is
what the tokens would come to at API prices, which is not what a subscription
is billed. Models whose price Zode does not know are counted but left out of
the cost.

## Team Work

The tasks agents gave each other, with what each waits for and how it ended,
the model and effort it was given, and the questions they have for you. See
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

A first prompt that starts with `!` is sent after the words `Your task:`, for
every agent, so that no CLI reads it as a shell command.

**Model** and **Effort** launch the agent's CLI with a model or an effort other
than the one you have set for it. They are checked when you save. Of the agents
[an automation can start](#automations), Claude Code and Codex take both, and
the others take neither.

With **A worktree for each run** on, every agent works on a new branch, named
after the automation, in a folder of its own, made as for an
[agent started by another](#agents-that-start-agents). The branch starts from
the project's current commit, or from the **Base branch** you give, which is
looked for when the run starts. The command to run first still runs in the
project. Zode never removes these worktrees: delete the ones you are done with.

Automations run only while Zode does. A scheduled run missed by up to an hour
still starts when Zode opens, once however many were missed; after that it is
listed as missed.

When two Zodes are open, such as two release channels, they share one list. The
first to open runs it. The other shows it, can change it, says that it does not
run it, and takes over once the first is quit.

While 16 agents started by automations or by other agents are running,
automations start no more. New issues and pull requests wait for the next look.
Only an agent that is working or starting counts, so one that was idle can take
the number past 16 when it goes back to work.

An agent that an automation or another agent starts must ask for permission, even
in a checkout set to skip the prompts. Zode can make only these ask:

- **Claude Code** runs in its default permission mode. Your own allow rules still
  apply.
- **Codex** asks for approval on request, in a read-only sandbox. What that
  sandbox permits, and commands your own rules allow, still run unasked.
- **Gemini CLI** and **Qwen Code** run in their default approval mode. What you
  have already allowed in them still runs unasked.
- **goose** runs in approve mode. Tools you marked "Always Allow" still run.
  It is told by an environment variable, which a Windows computer reached over
  SSH is not handed, so goose is not started this way there.

Every other agent, GitHub Copilot and OpenCode among them, is not started this
way. Nor is any agent when Zode cannot save the record that nobody watches it.
The tab, the run history and the answer to the agent that asked say why.

A conversation started this way keeps asking wherever it is opened again: from the
run history or the session history, in a fork, in a hand-off to another agent and
after a restart, until you turn the prompts off for it yourself. So one can stop
and wait for you. For the GitHub triggers, remember that anyone who can open an
issue decides what the agent reads.

A conversation you start yourself with the same agent in the same folder while
such a run is under way is treated the same until you turn the prompts off for
it, because Zode cannot tell the two apart.

Under each automation is how its last run went. **History** lists its runs, the
newest first, 20 at a time: when each was, what started it, how it ended, how
long it took and its branch. A run has finished once its agent ends a turn.
An agent that does not tell Zode when its turns end reads as running until its
CLI ends or you close its tab. A run that was open when Zode quit reads as ended
with Zode. Zode keeps the last 200 runs of all automations together.

**Open** shows the run's tab, or opens its session again where Zode knows which
one it is. **Run Again**, on a run that failed or was skipped, starts an agent
for the same issue or pull request, with the prompt as it is saved now.

A Zode older than these settings that shares the list does not know the model,
the effort or the worktree, and drops them when it saves the list. When it is
the one that runs the automations, their agents work in the project itself.

## Background

Lists the agents kept running by `keep_running` (below), including any whose tab
was never reopened. **Stop** asks first: it ends the agent at once, whatever it is
doing.

Below them are the [terminals that keep running](./terminal.md#terminals-that-keep-running),
each with its folder and what runs in it. **Open** shows one in its project.

## Activity

What agents did in every window since Zode started, newest first: a turn that
started or finished, a question about permission, an agent that failed or ended.
**Open Tab** goes to the tab. The list is kept in memory only, holds the last 500
entries, and **Clear** empties it. A turn you broke off yourself is not listed
as finished.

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

**Model and effort.** An agent can say which model, and how much reasoning
effort, the one it starts runs with. Zode passes them to that agent's CLI as
launch flags, and they stay with the tab while Zode is open. A task that waits
gets them when it starts.

| Agent       | Model     | Effort                                                                  |
| ----------- | --------- | ----------------------------------------------------------------------- |
| Claude Code | `--model` | `--effort`: `low`, `medium`, `high`, `xhigh`, `max`                     |
| Codex       | `--model` | `-c model_reasoning_effort=`: `minimal` to `max`, `ultra`, `persistent` |
| Gemini CLI  | none      | none                                                                    |
| Qwen Code   | none      | none                                                                    |
| goose       | none      | none                                                                    |

Asking for what a CLI has no flag for is refused, and nothing is started. A
model name is passed on as written, so a name the CLI or your account does not
have shows up as that CLI's own error in the tab. Which efforts a model takes is
also the CLI's to say.

**Trying again.** An agent can retry a task of its own that failed, ended
without a report, was stopped or was skipped, with a note on what to do
differently. The new try is a new task with the same agent, instructions,
folder, worktree, model and effort, and it counts against the same limits. Tasks
that waited for the old one were skipped and stay skipped until they are retried
too; they then wait for the new try. The earlier agent's tab is left open.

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

Every agent started this way uses tokens of its own and must ask for permission,
so only the agents that [can be made to ask](#automations) are started. The tools
are for Claude Code, Codex, GitHub Copilot and OpenCode.

## Agents that use simulators

With `devices.agent_tools` on, an agent in a local project can picture a running
simulator or emulator, install your app on it and read its log; on an Android
emulator it can also tap, swipe and type. Zode asks before an agent uses a device
your project did not start, and the Devices panel takes it away. See
[Devices](./devices.md).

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

### Codex and OpenCode (experimental)

`agents.hibernate_idle_codex` and `agents.hibernate_idle_opencode` do the same
for those two, each switched on by itself, after the same number of minutes. A
tab sleeps only when all of this holds:

- it was opened on an existing session, so Zode knows which one to start again;
- a turn has run and ended since its CLI was started, and the session's store
  shows it, with no subagent still at work;
- no permission dialog is up, nothing has been typed since that turn began, and
  the tab is out of sight;
- nothing started since that first turn is still running under the CLI. A
  command the agent left behind keeps it awake, and so does a server the CLI
  only starts once it needs it.

Whenever one of these cannot be told, the agent stays awake. A tab you opened
fresh never sleeps. Codex hooks do not run on Windows, so Codex does not sleep
there, and an OpenCode store from before version 2 cannot say what is at work.
Copilot is never put to sleep: nothing says whether one of its subagents is
running.

## Agents that keep running

With `agents.keep_running` on, agents in local projects are run by a second,
windowless Zode process. Quit Zode and they go on working; open it again and
their tabs show them as they are now. Closing a tab still ends its agent, and
the process ends when it has no agent left.

After a restart, an agent that kept running:

- no longer has the browser tools, the device tools and the tools for starting
  agents, which belonged to the Zode that was quit. Restart the agent to get
  them back.
- shows its state from its screen instead of its hooks.
- may lose its MCP servers when it starts a new conversation, until it is
  restarted. This also holds for the start after a crash.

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
    "hibernate_idle_codex": false,
    "hibernate_idle_opencode": false,
    "hibernate_after_minutes": 30,
    "keep_running": false
  }
}
```
