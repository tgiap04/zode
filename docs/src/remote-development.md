---
title: Remote Development in Zode - SSH Workflows
description: Use remote development in Zode to edit code over SSH with local UI performance, remote terminals, language servers, and tasks.
---

# Remote Development

Remote Development lets you edit code on a remote server while running Zode locally. The UI stays responsive because it runs on your machine, while language servers, tasks, and terminals run on the server.

For day-to-day workflows, pair remote development with [Tasks](./tasks.md),
[Terminal](./terminal.md), and [Debugger](./debugger.md).

## Overview

Remote development requires two computers, your local machine that runs the Zode UI and the remote server which runs a Zode headless server. The two communicate over SSH, so you will need to be able to SSH from your local machine into the remote server to use this feature.

![Architectural overview of Zode Remote Development](https://zed.dev/img/remote-development/diagram.png)

On your local machine, Zode runs its UI, uses Tree-sitter to parse and syntax-highlight code, and stores unsaved changes and recent projects. The source code, language servers, tasks, and the terminal all run on the remote server.

> **Note:** The original version of remote development sent traffic via Zode's servers. As of Zode v0.157 you can no-longer use that mode.

## Setup

1. Download and install the latest [Zode](https://github.com/tgiap04/zode/releases).
1. Use {#kb projects::OpenRemote} to open the "Remote Projects" dialog.
1. Click "Connect New Server" and enter the command you use to SSH into the server. See [Supported SSH options](#supported-ssh-options) for options you can pass.
1. Your local machine will attempt to connect to the remote server using the `ssh` binary on your path. Assuming the connection is successful, Zode will download the server on the remote host and start it.
1. Once the Zode server is running, you will be prompted to choose a path to open on the remote server.
   > **Note:** Zode does not currently handle opening very large directories (for example, `/` or `~` that may have >100,000 files) very well. We are working on improving this, but suggest in the meantime opening only specific projects, or subfolders of very large mono-repos.

For simple cases where you don't need any SSH arguments, you can run `zode ssh://[<user>@]<host>[:<port>]/<path>` to open a remote folder/file directly. If you'd like to hotlink into an SSH project, use a link of the format: `zode://ssh/[<user>@]<host>[:<port>]/<path>`.

## Supported platforms

The remote machine must be able to run Zode's server. The following platforms should work, though note that we have not exhaustively tested every Linux distribution:

- macOS Catalina or later (Intel or Apple Silicon)
- Linux (x86_64 or arm64, we do not yet support 32-bit platforms)
- Windows is not yet supported as a remote server, but Windows can be used as a local machine to connect to remote servers.

## Configuration

The list of remote servers is stored in your settings file {#kb zode::OpenSettings}. You can edit this list using the Remote Projects dialog {#kb projects::OpenRemote}, which provides some robustness - for example it checks that the connection can be established before writing it to the settings file.

```json [settings]
{
  "ssh_connections": [
    {
      "host": "192.168.1.10",
      "projects": [{ "paths": ["~/code/zed/zed"] }]
    }
  ]
}
```

Zode shells out to the `ssh` on your path, and so it will inherit any configuration you have in `~/.ssh/config` for the given host. That said, if you need to override anything you can configure the following additional options on each connection:

```json [settings]
{
  "ssh_connections": [
    {
      "host": "192.168.1.10",
      "projects": [{ "paths": ["~/code/zed/zed"] }],
      // any argument to pass to the ssh master process
      "args": ["-i", "~/.ssh/work_id_file"],
      "port": 22, // defaults to 22
      // defaults to your username on your local machine
      "username": "me"
    }
  ]
}
```

There are two additional Zode-specific options per connection, `upload_binary_over_ssh` and `nickname`:

```json [settings]
{
  "ssh_connections": [
    {
      "host": "192.168.1.10",
      "projects": [{ "paths": ["~/code/zed/zed"] }],
      // by default Zode will download the server binary from the internet on the remote.
      // When this is true, it'll be downloaded to your laptop and uploaded over SSH.
      // This is useful when your remote server has restricted internet access.
      "upload_binary_over_ssh": true,
      // Shown in the Zode UI to help distinguish multiple hosts.
      "nickname": "lil-linux"
    }
  ]
}
```

If you use the command line to open a connection to a host by doing `zode ssh://192.168.1.10/~/.vimrc`, then extra options are read from your settings file by finding the first connection that matches the host/username/port of the URL on the command line.

Additionally it's worth noting that while you can pass a password on the command line `zode ssh://user:password@host/~`, we do not support writing a password to your settings file. If you're connecting repeatedly to the same host, you should configure key-based authentication.

## Remote Development on Windows (SSH)

Zode on Windows supports SSH remoting and will prompt for credentials when needed.

If you encounter authentication issues, confirm that your SSH key agent is running (e.g., ssh-agent or your Git client's agent) and that ssh.exe is on PATH.

### Troubleshooting SSH on Windows

When prompted for credentials, use the graphical askpass dialog. If it doesn't appear, check for credential manager conflicts and that GUI prompts aren't blocked by your terminal.

## WSL Support

Zode supports opening folders inside of WSL natively on Windows.

### Opening a local folder in WSL

To open a local folder inside a WSL container, use the `projects: open in wsl` action and select the folder you want to open. You will be presented with a list of available WSL distributions to open the folder in.

### Opening a folder already in WSL

To open a folder that's already located inside of a WSL container, use the `projects: open wsl` action and select the WSL distribution. The distribution will be added to the `Remote Projects` window where you will be able to open the folder.

## What runs where

In a WSL, SSH or dev container window, a project's tools run on the machine the project lives on, not on the machine whose screen you are looking at. Zode needs its remote server running there to do this.

| Feature                                                                                               | Where it runs                                                                                                     |
| ----------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| Agent CLIs (Claude Code, Codex, Copilot, opencode)                                                    | On the host, in the project folder. Their sessions, history and resume are read from the host's agent folders.    |
| [Session history](./agent-sessions.md#remote-projects)                                                | Lists, resumes, forks and deletes the sessions stored on the host.                                                |
| [Remote control](./remote-control.md)                                                                 | Sessions of every open remote host appear in the device's History; a current device app marks each with its host. |
| Container and cluster tools (`docker`, `podman`, `kubectl`, `docker compose`), `gh`, `glab` and `git` | The copy found on the host's `PATH`. In WSL the Windows programs under `/mnt/<letter>` are not used.              |
| `.env` sync and the vault                                                                             | Read and written through the host's files. See [.env files in remote windows](#env-files-in-remote-windows).      |
| Database drivers                                                                                      | Downloaded, installed and started on the host. See [Database drivers on a host](#database-drivers-on-a-host).     |
| [Commit graph](./git.md#commit-graph)                                                                 | Commits and commit details are read from the host's repository.                                                   |
| [Agent usage](./agent-usage.md#remote-windows)                                                        | The usage of the account signed in on the host.                                                                   |

If the host cannot be reached, the feature says so; it does not fall back to your local machine.

### .env files in remote windows

Syncing a `.env` file in a remote window reads and writes it on the host. In a WSL window, a project on a Windows drive (`/mnt/c`, `/mnt/d`, and so on) is not synced: those files belong to the Windows machine, not to the distro, so move the project into the distro's own file system to sync its `.env` files.

### Database drivers on a host

The database panel's drivers are per host. The first time you connect to an engine in a remote window, the driver is downloaded and installed on that host, and every window on that host reuses it. A driver installed on your local machine does not help a remote project, and the reverse.

### "Update the remote server…"

Zode replaces the remote server on the host when its version differs, but a window can still be connected to an older server that predates a feature. Such a feature says so instead of doing nothing, for example "Update the remote server to use database drivers here" or "Update the remote server to sync this file", and the session history says "Remote server is out of date — reconnect, then refresh". Reconnecting the window makes Zode install the matching server (see [Initializing the remote server](#initializing-the-remote-server)).

### "The remote server is older than this version of Zode"

Reloading a project folder (the ↻ button or **Reload** in the Project Panel, see [Project Panel](./visual-customization.md#project-panel)) asks the remote server to rescan the folder on the host. An older server cannot, and answers "The remote server is older than this version of Zode. Reconnect to update it, then reload again." Reconnect the window, then reload.

### The git graph in remote windows

The Git Panel's Graph section, its commits section and the Git Graph tab work in remote windows; see [Commit Graph](./git.md#commit-graph) for the states the section can show. If the window is connected to a server that predates this, the graph says "The remote server is older than this version of Zode. Reconnect to update it to show the git graph." Reconnect the window to install the matching server. A graph that failed to load ("Could not load the graph: ...") is not retried on its own: reload the panel or reopen the Git Graph tab.

## Port forwarding

If you'd like to be able to connect to ports on your remote server from your local machine, you can configure port forwarding in your settings file. This is particularly useful for developing websites so you can load the site in your browser while working.

```json [settings]
{
  "ssh_connections": [
    {
      "host": "192.168.1.10",
      "port_forwards": [{ "local_port": 8080, "remote_port": 80 }]
    }
  ]
}
```

This will cause requests from your local machine to `localhost:8080` to be forwarded to the remote machine's port 80. Under the hood this uses the `-L` argument to ssh.

By default these ports are bound to localhost, so other computers in the same network as your development machine cannot access them. You can set the local_host to bind to a different interface, for example, 0.0.0.0 will bind to all local interfaces.

```json [settings]
{
  "ssh_connections": [
    {
      "host": "192.168.1.10",
      "port_forwards": [
        {
          "local_port": 8080,
          "remote_port": 80,
          "local_host": "0.0.0.0"
        }
      ]
    }
  ]
}
```

These ports also default to the `localhost` interface on the remote host. If you need to change this, you can also set the remote host:

```json [settings]
{
  "ssh_connections": [
    {
      "host": "192.168.1.10",
      "port_forwards": [
        {
          "local_port": 8080,
          "remote_port": 80,
          "remote_host": "docker-host"
        }
      ]
    }
  ]
}
```

### Ports list {#ports-list}

A project on an SSH host or in a container has a **Ports** button in the status bar (or run {#action execution_host::ShowPorts}). It lists the TCP ports that your user's programs listen on there, with the process, the folder it runs in when that can be read, and the port on this computer once forwarded.

- **Forward** makes the port reachable at `localhost` on this computer only. The number is the same when it is free here, otherwise another one, which the list shows. **Stop** ends it.
- **Open in Browser** opens the forwarded address in Zode's browser or the system's, following [`browser.open_links_in`](./browser.md).
- A port that a program starts listening on after you connect is offered once, in a notification with a **Forward** button. Set `offer_port_forwarding` to `"never"` to stop the offers, in general or in one entry of `ssh_connections`. Nothing is ever forwarded on its own.
- Ports below 1024, those of programs Zode itself started there and those already in `port_forwards` are not offered. The SSH daemon and Zode's remote server are not listed.
- Forwards end with the connection, come back when it does if they were on, and end when the last project on that host is closed. Two windows on one host share one list.

The ports are read every few seconds while a window of that host is active, from `/proc/net/tcp` on a Linux host and with `lsof` on a macOS host. A host that says it cannot list them is asked once, and the list says why. When a reading fails or gets no answer after earlier ones worked, the last list stays and Zode tries again, waiting longer each time; after five failures in a row the list says why, and opening it again tries afresh. Windows hosts are not supported, and WSL does not need this: it shares your computer's `localhost`.

A `localhost` link clicked in a terminal of the project is forwarded on its own path, described under [Browser](./browser.md), and does not show in this list.

## Zode settings

When opening a remote project there are three relevant settings locations:

- The local Zode settings (in `~/.zode/settings.json` on macOS or `~/.config/zode/settings.json` on Linux) on your local machine.
- The server Zode settings (in the same place) on the remote server.
- The project settings (in `.zode/settings.json` or `.editorconfig` of your project)

Both the local Zode and the server Zode read the project settings, but they are not aware of the other's main settings file.

Which settings file you should use depends on the kind of setting you want to make:

- Project settings should be used for things that affect the project: indentation settings, which formatter / language server to use, etc.
- Server settings should be used for things that affect the server: paths to language servers, proxy settings, etc.
- Local settings should be used for things that affect the UI: font size, etc.

In addition any extensions you have installed locally will be propagated to the remote server. This means that language servers, etc. will run correctly.

## Proxy Configuration

The remote server will not use your local machine's proxy configuration because they may be under different network policies. If your remote server requires a proxy to access the internet, you must configure it on the remote server itself.

In most cases, your remote server will already have proxy environment variables configured. Zode will automatically use them when downloading language servers, communicating with LLM models, etc.

If needed, you can set these environment variables in the server's shell configuration (e.g., `~/.bashrc`):

```bash
export http_proxy="http://proxy.example.com:8080"
export https_proxy="http://proxy.example.com:8080"
export no_proxy="localhost,127.0.0.1"
```

Alternatively, you can configure the proxy in the remote machine's `~/.config/zode/settings.json` (Linux) or `~/.zode/settings.json` (macOS):

```json
{
  "proxy": "http://proxy.example.com:8080"
}
```

See the [proxy documentation](./reference/all-settings.md#network-proxy) for supported proxy types and additional configuration options.

## Initializing the remote server

Once you provide the SSH options, Zode shells out to `ssh` on your local machine to create a ControlMaster connection with the options you provide.

Any prompts that SSH needs will be shown in the UI, so you can verify host keys, type key passwords, etc.

Once the master connection is established, Zode will check to see if the remote server binary is present in `~/.zode_server` on the remote, and that its version matches the current version of Zode that you're using.

If it is not there or the version mismatches, Zode will try to download the latest version. By default, it will download it from the [GitHub releases](https://github.com/tgiap04/zode/releases) of Zode directly, but if you set: `{"upload_binary_over_ssh":true}` in your settings for that server, it will download the binary to your local machine and then upload it to the remote server.

If you'd like to maintain the server binary yourself you can. You can either download our prebuilt versions from [GitHub](https://github.com/tgiap04/zode/releases), or [build your own](https://zodekit.com/docs/development) with `cargo build -p remote_server --release`. If you do this, you must upload it to `~/.zode_server/zode-remote-server-{RELEASE_CHANNEL}-{VERSION}` on the server, for example `~/.zode_server/zode-remote-server-stable-0.217.3+stable.105.80433cb239e868271457ac376673a5f75bc4adb1`. The version must exactly match the version of Zode itself you are using.

## Maintaining the SSH connection

Once the server is initialized. Zode will create new SSH connections (reusing the existing ControlMaster) to run the remote development server.

Each connection tries to run the development server in proxy mode. This mode will start the daemon if it is not running, and reconnect to it if it is. This way when your connection drops and is restarted, you can continue to work without interruption.

In the case that reconnecting fails, the daemon will not be re-used. That said, unsaved changes are by default persisted locally, so that you do not lose work. You can always reconnect to the project at a later date and Zode will restore unsaved changes.

If you are struggling with connection issues, you should be able to see more information in the Zode log `cmd-shift-p Open Log`. If you are seeing things that are unexpected, please file a [GitHub issue](https://github.com/tgiap04/zode/issues/new/choose).

## Supported SSH Options

Under the hood, Zode shells out to the `ssh` binary to connect to the remote server. We create one SSH control master per project, and then use that to multiplex SSH connections for the Zode protocol itself, any terminals you open and tasks you run. We read settings from your SSH config file, but if you want to specify additional options to the SSH control master you can configure Zode to set them.

When typing in the "Connect New Server" dialog, you can use bash-style quoting to pass options containing a space. Once you have created a server it will be added to the `"ssh_connections": []` array in your settings file. You can edit the settings file directly to make changes to SSH connections.

Supported options:

- `-p` / `-l` - these are equivalent to passing the port and the username in the host string.
- `-L` / `-R` for port forwarding
- `-i` - to use a specific key file
- `-o` - to set custom options
- `-J` / `-w` - to proxy the SSH connection
- `-F` for specifying an `ssh_config`
- And also... `-4`, `-6`, `-A`, `-B`, `-C`, `-D`, `-I`, `-K`, `-P`, `-X`, `-Y`, `-a`, `-b`, `-c`, `-i`, `-k`, `-l`, `-m`, `-o`, `-p`, `-w`, `-x`, `-y`

Note that we deliberately disallow some options (for example `-t` or `-T`) that Zode will set for you.

## Known Limitations

- You can't open files from the remote Terminal by typing the `zode` command.

## Feedback

Please share remote development feedback by opening an issue in the [Zode repository](https://github.com/tgiap04/zode/issues).

## See also

- [Running & Testing](./running-testing.md): Run tasks, terminal commands, and
  debugger sessions while you work remotely.
- [Configuring Zode](./configuring-zode.md): Manage shared and project settings,
  including `.zode/settings.json`.
- [Remote Development](https://zodekit.com/docs/remote-development): Overview
  overview and release updates.
