---
title: CLI Reference
description: "Reference for Zode's command-line interface (CLI), including opening files and directories, integrating with tools, and controlling Zode from scripts."
---

# CLI Reference

Use Zode's command-line interface (CLI) to open files and directories, integrate with other tools, and control Zode from scripts.

## Installation

**macOS:** Run the `cli: install` command from the command palette ({#kb command_palette::Toggle}) to install the `zode` CLI to `/usr/local/bin/zode`.

**Linux:** The CLI is installed as `~/.local/bin/zode` by the installation script. See [Zode on Linux](../linux.md).

**Windows:** The CLI is included with Zode. The CLI is `zode.exe` in the `bin` folder of the installation directory. It is on your PATH when the installer's "Add to PATH" task is ticked; otherwise use the full path.

## Usage

```sh
zode [OPTIONS] [PATHS]...
```

## Opening Files and Directories

Open a file:

```sh
zode myfile.txt
```

Open a directory as a workspace:

```sh
zode ~/projects/myproject
```

Open multiple files or directories:

```sh
zode file1.txt file2.txt ~/projects/myproject
```

Open a file at a specific line and column:

```sh
zode myfile.txt:42        # Open at line 42
zode myfile.txt:42:10     # Open at line 42, column 10
```

## Options

### `-w`, `--wait`

Wait for all opened files to be closed before the CLI exits. When opening a directory, waits until the window is closed.

This is useful for integrating Zode with tools that expect an editor to block until editing is complete (e.g., `git commit`):

```sh
export EDITOR="zode --wait"
git commit  # Opens Zode and waits for you to close the commit message file
```

### `-n`, `--new`

Open paths in a new workspace window, even if the paths are already open in an existing window:

```sh
zode -n ~/projects/myproject
```

### `-a`, `--add`

Add paths to the currently focused workspace instead of opening a new window. When multiple workspace windows are open, files open in the focused window:

```sh
zode -a newfile.txt
```

### `-r`, `--reuse`

Reuse an existing window, replacing its current workspace with the new paths:

```sh
zode -r ~/projects/different-project
```

### `--diff <OLD_PATH> <NEW_PATH>`

Open a diff view comparing two files. Can be specified multiple times:

```sh
zode --diff file1.txt file2.txt
zode --diff old.rs new.rs --diff old2.rs new2.rs
```

### `--foreground`

Run Zode in the foreground, keeping the terminal attached. Useful for debugging:

```sh
zode --foreground
```

### `--serve`

Run Zode without a window on a server or over SSH, and work in the given folders from your paired devices. It runs in this terminal until you press Ctrl-C:

```sh
zode --serve ~/projects/myproject
```

Of the other options, only `--user-data-dir` and `--zode` go with it. It works on Linux and macOS, not on Windows. See [Zode without a screen](../serve.md).

### `--user-data-dir <DIR>`

Use a custom directory for all user data (database, extensions, logs) instead of the default location:

```sh
zode --user-data-dir ~/.zode-custom
```

Default locations:

- **macOS:** `~/Library/Application Support/Zode`
- **Linux:** `$XDG_DATA_HOME/zode` (typically `~/.local/share/zode`)
- **Windows:** `%LOCALAPPDATA%\Zode`

### `-v`, `--version`

Print Zode's version and exit:

```sh
zode --version
```

### `--uninstall`

Uninstall Zode and remove all related files (macOS and Linux only):

```sh
zode --uninstall
```

### `--zode <PATH>`

Specify a custom path to the Zode application or binary:

```sh
zode --zode /path/to/Zode.app myfile.txt
```

## Reading from Standard Input

Read content from stdin by passing `-` as the path:

```sh
echo "Hello, World!" | zode -
cat myfile.txt | zode -
ps aux | zode -
```

This creates a temporary file with the stdin content and opens it in Zode.

## URL Handling

The CLI can open `zode://`, `http://`, and `https://` URLs:

```sh
zode zode://settings
zode https://github.com/zed-industries/zed
```

## Using Zode as Your Default Editor

Set Zode as your default editor for Git and other tools:

```sh
export EDITOR="zode --wait"
export VISUAL="zode --wait"
```

Add these lines to your shell configuration file (e.g., `~/.bashrc`, `~/.zshrc`).

## macOS: Switching Release Channels

On macOS, you can launch a specific release channel by passing the channel name as the first argument:

```sh
zode --stable myfile.txt
zode --preview myfile.txt
zode --nightly myfile.txt
```

## WSL Integration (Windows)

On Windows, the CLI supports opening paths from WSL distributions. This is handled automatically when launching Zode from within WSL.

## Controlling the Running Zode

The `zode` command can also ask the Zode that is running to list, start and type into things:

```sh
zode worktree list
zode worktree create fix/login --base main
zode terminal list
zode terminal open --cwd ~/project
zode terminal send 4294967297 "npm test" --enter
zode terminal read 4294967297 --lines 50
zode agent start claude --prompt "Fix the failing test"
zode agent list
zode automation run 3f2a
```

### Turning It On

This is off until you allow it in your user settings (open them with `zode: open settings file`), or with **Allow Control From the Command Line** in the Settings window:

```json
{
  "cli": {
    "allow_control": true
  }
}
```

It is off by default for a reason. Any program running as you, an agent in a tab included, could otherwise type into your other tabs and answer the permission questions agents ask you. A project's settings file cannot turn it on.

While it is off, each of these commands says how to turn it on and does nothing.

### What Each Command Does

| Command                                                    | What it does                                                       |
| ---------------------------------------------------------- | ------------------------------------------------------------------ |
| `zode worktree list [--repo PATH]`                         | Lists the worktrees of the repository holding `PATH`               |
| `zode worktree create <branch> [--base REF] [--repo PATH]` | Makes a worktree on a new branch, from `HEAD` unless `--base` says |
| `zode terminal list`                                       | Lists terminal tabs, in the panel and in the editor area           |
| `zode terminal open [--cwd PATH]`                          | Opens a terminal in the terminal panel                             |
| `zode terminal read <id> [--lines N]`                      | Prints what a terminal shows and has scrolled by                   |
| `zode terminal send <id> <text> [--enter]`                 | Types text in a terminal; `--enter` presses Enter after it         |
| `zode agent list`                                          | Lists agent tabs and what each agent is doing                      |
| `zode agent start <agent> [--cwd PATH] [--prompt TEXT]`    | Opens a new agent tab, behind the one you are on                   |
| `zode agent send <id> <text>`                              | Puts text at an agent's input, for you to read and send            |
| `zode agent read <id> [--lines N]`                         | Prints what an agent's tab shows                                   |
| `zode automation list`                                     | Lists your automations                                             |
| `zode automation run <id>`                                 | Runs one now                                                       |

`--cwd` and `--repo` default to the current folder. A terminal or an agent opens in the project that holds that folder, one on this machine first if the folder is here, or else in the window you are using. Put `--` before text that starts with a dash: `zode terminal send 7 -- -la`.

`read` gives plain text, at most the last 2,000 lines and 256 KiB, and says when something was left out.

Ids belong to a tab for as long as it lives, and are not given to another while Zode runs.

`zode worktree create` only makes the worktree. It does not open it, and does not run your `create_worktree` tasks.

`zode agent send` leaves you in the tab you are in. A notice tells you that text is waiting, with a button that takes you there.

`zode agent start --prompt` sends the prompt as soon as the agent is ready for it. An agent started that way asks before it acts, even in a checkout where you turned that off. So only Claude Code, Codex, Gemini CLI, Qwen Code and goose are [started this way](../managing-agents.md#automations); the others are refused with the reason. A prompt that starts with `!` is sent after the words `Your task:`, for every agent. Without `--prompt` none of this applies.

### What Is Refused

- Nothing answers what an agent asks. `zode agent send` never presses Enter, and refuses while the agent is starting, is asking something, or has a draft at its input.
- `zode terminal send` does not type into agent tabs, into a terminal where an agent CLI runs, or into a screen that shows a question with numbered choices.
- `zode terminal send --enter` also refuses where Zode cannot see what would get the Enter, since an agent could be asking something there: when it cannot tell what runs in the terminal, which is always so on Windows, when the terminal belongs to a project on another machine, and when `tmux`, `ssh`, `docker` or something like them runs in it. Without `--enter` the text is typed, and you press Enter yourself.
- `zode terminal send` types text and tabs only. Text with other control characters in it, such as `Ctrl-C` or `Escape`, is refused. So is a tab where the program would take it as the Tab key, on which a shell can run a command in the line.
- Sending more than one line to a program that takes each line as it is typed needs `--enter`, since every line would run.
- At most 32 tabs opened from the command line can be open at once, terminals and agents together. Agents started with `--prompt` also count towards the 16 that automations and other agents may have open.

### JSON Output

Every command takes `--json`. The fields are:

| Command                        | Output                                                                     |
| ------------------------------ | -------------------------------------------------------------------------- |
| `worktree list`                | List of `path`, `branch`, `head`, `is_main`, `is_missing`                  |
| `worktree create`              | `path`, `branch`                                                           |
| `terminal list`                | List of `id`, `title`, `directory`, `project`                              |
| `terminal open`, `agent start` | `id`                                                                       |
| `terminal read`, `agent read`  | `id`, `text`, `truncated`                                                  |
| `terminal send`, `agent send`  | `id`, `submitted` (whether Enter was pressed)                              |
| `agent list`                   | List of `id`, `agent`, `title`, `directory`, `project`, `status`           |
| `automation list`              | List of `id`, `name`, `agent`, `project`, `enabled`, `trigger`, `last_run` |
| `automation run`               | `id`, `status` (`started` or `skipped_by_precheck`)                        |

An agent's `status` is `starting`, `idle`, `working`, `asking`, `asleep`, `exited` or `failed`. `trigger` has `on` (`schedule`, `new_issue` or `new_pull_request`) with `cron` or `repo`. `last_run` is `null`, or has `at`, `status` (`started`, `missed`, `skipped_by_precheck` or `failed`) and, when it failed, `reason`. A field with no value is `null`.

A command that fails prints why on standard error and exits with `1`, with or without `--json`.

### When Zode Does Not Answer

These commands never start Zode. It has to be running, and a command fails if Zode says nothing for 10 seconds. A Zode older than the `zode` command cannot answer them; update it. On macOS, a development build that is not packaged as `Zode.app` cannot be reached. On macOS and on Windows `--user-data-dir` is refused: the command could reach a Zode that uses another user data directory.

In a project opened over SSH, give `--cwd` and `--repo` as paths on the remote machine. Terminals in the floating window are not listed.

Only the first word makes one of these commands, so write options after it, as in `zode agent list --json`. A file or folder named `worktree`, `terminal`, `agent` or `automation` still opens as `zode ./agent`.

## Exit Codes

| Code | Meaning                           |
| ---- | --------------------------------- |
| `0`  | Success                           |
| `1`  | Error (details printed to stderr) |

When using `--wait`, the exit code reflects whether the files were saved before closing.
