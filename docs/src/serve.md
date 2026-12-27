---
title: Zode without a screen
description: Run Zode on a server or over SSH with --serve, and control its projects, agents and terminals from a paired phone, browser or another Zode.
---

# Zode without a screen

`--serve` runs Zode on a machine nobody sits at, such as a Linux server or a Mac
you reach over SSH. It opens no window and needs no display. You work in its
projects, agents and terminals from a device you paired with it, exactly as you
would with an open Zode: see [Remote control](./remote-control.md).

It runs only when you start it, and opens no port. Devices reach it through the
same encrypted relay as any other Zode, and through nothing else.

It works on Linux and macOS, not on Windows.

## Start it

You need the [`zode` command](./reference/cli.md#installation). Name the folders
to open:

```sh
zode --serve ~/projects/website ~/projects/api
```

If the `zode` command is not installed, give the same options to the app itself:
`~/.local/zode.app/libexec/zode-editor` on Linux, or
`/Applications/Zode.app/Contents/MacOS/zode` on macOS.

The projects that were open last time are opened too, as set by
`restore_on_startup`. A paired phone can open more.

Zode refuses to start while another Zode runs with the same data folder. Quit
that one, or give this one its own with `--user-data-dir <folder>`.

On Linux, if it does not start, this lists the system libraries it misses:

```sh
ldd ~/.local/zode.app/libexec/zode-editor | grep "not found"
```

## Sign in and pair {#sign-in-and-pair}

The first time, start it in a terminal you can type in. Everything you would do
in a window is a word you type there; `help` lists them all.

1. Type `sign-in`. Zode prints an address and a code. Open the address on any
   device with a browser, check that it shows the same code, and approve.
2. Type `pair`. Zode draws a QR code. Scan it with the Zode app on your phone.
   The code works once, for two minutes; Enter takes it down.

To pair a browser or another Zode, choose this machine there and start pairing.
Both sides show six digits. If they are the same, type the six digits into the
terminal. If not, type `no`. Three wrong answers lock pairing until you type
`unlock`.

| Type         | To                                                                                |
| ------------ | --------------------------------------------------------------------------------- |
| `devices`    | List the paired devices                                                           |
| `forget <n>` | Stop trusting one of them                                                         |
| `disconnect` | Disconnect every device that is connected now                                     |
| `trust`      | List the folders in [Restricted Mode](./worktree-trust.md)                        |
| `trust <n>`  | Trust the one with that number in the list last shown, so that devices can use it |
| `retry`      | Start remote control again after it stopped                                       |
| `sign-out`   | Sign out of your account                                                          |

Nobody can be paired without an answer typed at this terminal. When Zode runs
with no terminal, as a service does, devices that are already paired can connect
and new ones are turned away at once.

`--serve` turns remote control on while it runs. It does not change the setting,
so a Zode you open in a window later is as it was.

### Where the sign-in is kept

Zode keeps your sign-in and its pairing key in the system keychain. A server
often has none, and macOS locks its keychain for a login over SSH. Zode then
asks whether to keep them in a file instead:
`serve/credentials.json` in its data folder, which only your user may read.

Anyone who can read that file, or a backup of it, can act as you. On macOS you
can unlock the keychain before you start Zode instead:

```sh
security unlock-keychain
```

To go back to the keychain, delete the file, then sign in and pair again.

## Stop it

Press Ctrl-C, or send the process SIGTERM. Closing the terminal ends it too,
unless you started it with `nohup`.

[Agents](./managing-agents.md#agents-that-keep-running) and
[terminals](./terminal.md#terminals-that-keep-running) that you set to keep
running go on, and are there again when Zode is. The others end.

## Run it as a service

Sign in and pair by hand first, stop Zode, then save this as
`~/.config/systemd/user/zode.service`. A service needs the app's full path:

```ini
[Unit]
Description=Zode, controlled from paired devices

[Service]
ExecStart=%h/.local/zode.app/libexec/zode-editor --serve %h/projects/website
Restart=on-failure
RestartSec=10
# Agents and terminals that keep running are left alone when Zode stops.
KillMode=process
TimeoutStopSec=30

[Install]
WantedBy=default.target
```

Start it, and let it run while you are not logged in:

```sh
systemctl --user daemon-reload
systemctl --user enable --now zode
loginctl enable-linger
```

To pair another device later, stop the service, start Zode by hand, pair, and
start the service again.

## Logs

Zode writes its log to the usual file: `~/.local/share/zode/logs/Zode.log` on
Linux, `~/Library/Logs/Zode/Zode.log` on macOS. Sign-in codes, pairing codes and
tokens are not written there. What it says in the terminal is short, and goes to
the journal when it runs as a service:

```sh
journalctl --user -u zode
```

## What is different

- **Questions are refused.** What would wait for an answer in a window, such as
  an SSH password or a file to choose, is turned down at once, and the log says
  so. An agent that waits for your approval is not affected: you answer it from
  a paired device, as always.
- **Projects on other machines are not opened.** Only folders of the machine
  Zode runs on are.
- **Updates are off,** because installing one ends in a restart. Update as you
  installed, then start Zode again.
- **Desktop notifications are off,** since there is no desktop. Push
  notifications to paired devices work.
- **Browser tabs do not open,** as they need a real window. Agents have no
  browser tools.
- **Extensions work** as in the app.
