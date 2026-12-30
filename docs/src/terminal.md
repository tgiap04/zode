---
title: Built-in Terminal - Zode
description: Zode's integrated terminal with multiple instances, custom shells, and deep editor integration.
---

# Terminal

Zode includes a built-in terminal emulator that supports multiple terminal instances, custom shells, and deep integration with the editor.

## Opening Terminals

| Action                  | macOS           | Linux/Windows   |
| ----------------------- | --------------- | --------------- |
| Toggle terminal panel   | `` Ctrl+` ``    | `` Ctrl+` ``    |
| Open new terminal       | `Ctrl+~`        | `Ctrl+~`        |
| Open terminal in center | Command palette | Command palette |

You can also open a terminal from the command palette with `terminal panel: toggle` or `workspace: new terminal`.

### Terminal Panel vs Center Terminal

Terminals can open in two locations:

- **Terminal Panel** — Docked at the bottom (default), left, or right of the workspace. Toggle with `` Ctrl+` ``.
- **Center Pane** — Opens as a regular tab alongside your files. Use `workspace: new center terminal` from the command palette.

## Working with Multiple Terminals

Create additional terminals with `Cmd+N` (macOS) or `Ctrl+N` (Linux/Windows) while focused in the terminal panel. Each terminal appears as a tab in the panel.

Split terminals horizontally with `Cmd+D` (macOS) or `Ctrl+Shift+5` (Linux/Windows).

## Terminals That Keep Running {#terminals-that-keep-running}

> This is experimental and off by default.

With `terminal.keep_running` on, terminals go on when you quit Zode, along with whatever runs in them. Open Zode again and each tab shows the same shell, with its scrollback:

```json [settings]
{
  "terminal": {
    "keep_running": true
  }
}
```

A second, windowless Zode process runs these terminals. It is the one that runs [agents that keep running](./managing-agents.md#agents-that-keep-running), and it ends when it has nothing left to run.

- Closing a terminal's tab still ends it and what runs in it. Closing the window or quitting Zode does not, and does not ask about it.
- The setting applies to terminals you open afterwards. Turning it off does not end the ones already running.
- Up to two megabytes of the latest output come back. What a terminal printed before that is gone.
- A terminal is shown in one tab at a time. If its tab finds that another Zode is showing it, or that it has ended, it opens a new shell in the same folder and says so in its first line.
- Terminals do not survive logging out or restarting the computer. Updating Zode while they run may end them.
- At most 64 terminals are kept running. Any more work as usual and end with Zode, which their first line says.

The **Background** page of Manage Agents (`agent: manage agents`) lists these terminals, including any that no tab shows, with what runs in each and its folder. **Open** brings one up in its project, and **Stop** ends it.

These terminals always end with Zode:

- terminals of remote projects (SSH, WSL and containers)
- terminals that run a task
- terminals opened from outside the terminal panel and the editor area, such as by the `zode` command

A remote project's terminal cannot be kept because its shell belongs to the connection Zode holds to the other machine, such as `ssh` or `docker exec`, and that connection closes when you quit.

## Configuring the Shell

By default, Zode uses your system's default shell (from `/etc/passwd` on Unix systems). To use a different shell:

```json [settings]
{
  "terminal": {
    "shell": {
      "program": "/bin/zsh"
    }
  }
}
```

To pass arguments to your shell:

```json [settings]
{
  "terminal": {
    "shell": {
      "with_arguments": {
        "program": "/bin/bash",
        "args": ["--login"]
      }
    }
  }
}
```

## Working Directory

Control where new terminals start:

| Value                                         | Behavior                                                                                                          |
| --------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| `"current_file_directory"`                    | Uses the current file's directory, falling back to the project directory, then the first project in the workspace |
| `"current_project_directory"`                 | Uses the current file's project directory (default)                                                               |
| `"first_project_directory"`                   | Uses the first project in your workspace                                                                          |
| `"always_home"`                               | Always starts in your home directory                                                                              |
| `{ "always": { "directory": "~/projects" } }` | Always starts in a specific directory                                                                             |

```json [settings]
{
  "terminal": {
    "working_directory": "first_project_directory"
  }
}
```

## Environment Variables

Add environment variables to all terminal sessions:

```json [settings]
{
  "terminal": {
    "env": {
      "EDITOR": "zode --wait",
      "MY_VAR": "value"
    }
  }
}
```

> **Tip:** Use `:` to separate multiple values in a single variable: `"PATH": "/custom/path:$PATH"`

### Python Virtual Environment Detection

Zode can automatically activate Python virtual environments when opening a terminal. By default, it searches for `.env`, `env`, `.venv`, and `venv` directories:

```json [settings]
{
  "terminal": {
    "detect_venv": {
      "on": {
        "directories": [".venv", "venv"],
        "activate_script": "default"
      }
    }
  }
}
```

The `activate_script` option supports `"default"`, `"csh"`, `"fish"`, and `"nushell"`.

To disable virtual environment detection:

```json [settings]
{
  "terminal": {
    "detect_venv": "off"
  }
}
```

## Fonts and Appearance

The terminal can use different fonts from the editor:

```json [settings]
{
  "terminal": {
    "font_family": "JetBrains Mono",
    "font_size": 14,
    "font_features": {
      "calt": false
    },
    "line_height": "comfortable"
  }
}
```

Line height options:

- `"comfortable"` — 1.618 ratio, good for reading
- `"standard"` — 1.3 ratio, better for TUI applications with box-drawing characters (default)
- `{ "custom": 1.5 }` — Custom ratio

The terminal an agent tab runs its CLI in has its own `agent_line_height`, which takes the same values and also defaults to `"standard"`.

The Docker and Database panels follow the terminal font unless `data_tools.font_family` is set; see [Appearance](./appearance.md).

### Cursor

Configure cursor appearance:

```json [settings]
{
  "terminal": {
    "cursor_shape": "bar",
    "blinking": "on"
  }
}
```

Cursor shapes: `"block"`, `"bar"`, `"underline"`, `"hollow"`

Blinking options: `"off"`, `"terminal_controlled"` (default), `"on"`

### Minimum Contrast

Zode adjusts terminal colors to maintain readability. The default value of `45` ensures text remains visible. Set to `0` to disable contrast adjustment and use exact theme colors:

```json [settings]
{
  "terminal": {
    "minimum_contrast": 0
  }
}
```

### Color Schemes from Ghostty, Kitty and Warp {#color-schemes-from-ghostty-and-warp}

The terminal takes its colors from Zode's theme. If you would rather keep the colors you use in Ghostty, Kitty or Warp, import them. A color scheme changes the terminal only: its background, text, cursor, selection and the 16 ANSI colors. The rest of Zode keeps its theme.

Run `terminal: import color scheme` from the command palette. The list holds:

- the theme your Ghostty config names, and the colors set in that config itself
- the colors of your `kitty.conf` and of the files it includes
- the themes in Ghostty's and Warp's theme folders
- **Choose a file…**, for a theme kept anywhere else

Picking one saves it in your settings under its name and selects it. A dark scheme is selected for when Zode is dark and a light one for when Zode is light, so a light scheme imported while Zode is dark changes nothing until you switch; the notice that follows the import says which it was.

Run `terminal: select color scheme` to change between the schemes you have imported, or to go back to the theme's colors.

An imported scheme ends up in your settings, where you can also write or edit a scheme by hand:

```json [settings]
{
  "terminal": {
    "color_schemes": {
      "Tokyo Night": {
        "background": "#1a1b26",
        "foreground": "#c0caf5",
        "red": "#f7768e"
      }
    },
    "color_scheme": { "dark": "Tokyo Night" }
  }
}
```

A scheme may set `background`, `foreground`, `cursor`, `selection_background`, the eight colors `black`, `red`, `green`, `yellow`, `blue`, `magenta`, `cyan`, `white`, and their `bright_` versions. A color it leaves out keeps the theme's.

Where themes are looked for:

- **Ghostty** — `~/.config/ghostty/config` (or `config.ghostty`) and `~/.config/ghostty/themes`; on macOS also `~/Library/Application Support/com.mitchellh.ghostty` and the themes that ship inside `Ghostty.app`; on Linux also `/usr/share/ghostty/themes`. On Windows also `%LOCALAPPDATA%\ghostty`, unless `XDG_CONFIG_HOME` is set, and `%APPDATA%\ghostty` when no other folder has a config.
- **Kitty** — the first `kitty.conf` found in `$XDG_CONFIG_HOME/kitty`, `~/.config/kitty` and, on macOS, `~/Library/Preferences/kitty`. `KITTY_CONFIG_DIRECTORY` replaces them all. It is not looked for on Windows. A Kitty theme file picked with **Choose a file…** works too.
- **Warp** — `~/.warp/themes` on macOS, `~/.local/share/warp-terminal/themes` on Linux, `%APPDATA%\warp\Warp\data\themes` on Windows.

Your Ghostty config may name its theme by a path, which has to be a file on this machine: a network path such as `\\server\share\…` is refused. A file you pick with **Choose a file…** may name a theme only by its bare name, which is looked up in the theme folders.

What is not carried over:

- The selection is drawn see-through, as Zode draws every selection, so it looks fainter than in Ghostty. The color of selected text is saved but not used.
- A `#` at the start of a theme's name.
- From Ghostty: colors given by name (`black`) instead of as hex, palette entries above 15, and files pulled in with `config-file`.
- From Kitty: colors given by name or as `rgb:` instead of as hex, and color numbers above 15. A relative `include` is looked for beside the file that names it, and is followed only inside the folder of the `kitty.conf` or, in a file an absolute or `~/` include led to, inside that file's folder. Absolute and `~/` ones are followed anywhere on this machine; network paths and URLs are not read. Includes are followed up to five deep. `globinclude`, `envinclude`, `geninclude`, includes with a variable in them and `XDG_CONFIG_DIRS` are not followed.
- From Warp: background images, and gradients, of which only the first color is used (one written on a single line is skipped). Themes past the first 200 in a folder, or more than three folders deep, are not listed, and neither are those in a folder that is only linked into the themes folder.
- An import is refused while the `terminal` section of your settings, or a color scheme already saved in it, cannot be read. The message says which; fix it and import again.

## Scrolling

Navigate terminal history with these keybindings:

| Action           | macOS                          | Linux/Windows    |
| ---------------- | ------------------------------ | ---------------- |
| Scroll page up   | `Shift+PageUp` or `Cmd+Up`     | `Shift+PageUp`   |
| Scroll page down | `Shift+PageDown` or `Cmd+Down` | `Shift+PageDown` |
| Scroll line up   | `Shift+Up`                     | `Shift+Up`       |
| Scroll line down | `Shift+Down`                   | `Shift+Down`     |
| Scroll to top    | `Shift+Home` or `Cmd+Home`     | `Shift+Home`     |
| Scroll to bottom | `Shift+End` or `Cmd+End`       | `Shift+End`      |

While you are scrolled up in the history, a small round down-arrow button appears at the bottom-right of the terminal. Click it to jump to the bottom and focus the terminal; its tooltip shows your current `terminal::ScrollToBottom` keybinding.

Adjust scroll speed with:

```json [settings]
{
  "terminal": {
    "scroll_multiplier": 3.0
  }
}
```

## Copy and Paste

| Action | macOS   | Linux/Windows  |
| ------ | ------- | -------------- |
| Copy   | `Cmd+C` | `Ctrl+Shift+C` |
| Paste  | `Cmd+V` | `Ctrl+Shift+V` |

### Copy on Select

Automatically copy selected text to the clipboard:

```json [settings]
{
  "terminal": {
    "copy_on_select": true
  }
}
```

### Keep Selection After Copy

By default, text stays selected after copying. To clear the selection:

```json [settings]
{
  "terminal": {
    "keep_selection_on_copy": false
  }
}
```

### Send a Selection to an Agent {#send-a-selection-to-an-agent}

Select some text in a terminal or an editor, right-click it and choose **Send Selection to Agent**, or run `agent: send selection to agent` from the command palette. Zode puts the text at the input of the agent running in this project, with the file and lines it is from, and shows its tab. Nothing is sent until you press Enter, so add what you want done with it.

With several agents running, it goes to one you can see. The action has no shortcut of its own; bind one in your [keymap](./key-bindings.md).

## Search

Search terminal content with `Cmd+F` (macOS) or `Ctrl+Shift+F` (Linux/Windows). This opens the same search bar used in the editor.

## Vi Mode

Toggle vi-style navigation in the terminal with `Ctrl+Shift+Space`. This allows you to navigate and select text using vi keybindings.

## Clear Terminal

Clear the terminal screen:

- macOS: `Cmd+K`
- Linux/Windows: `Ctrl+Shift+L`

## Reset Terminal

A program that stops without tidying up can leave the terminal stuck: the mouse types codes, pasting adds `~` marks, the screen stays on the program's own, or `Ctrl+C` prints text instead of interrupting. Right-click the terminal and choose **Reset Terminal**, or run `terminal: reset terminal` from the command palette.

This turns off mouse and focus reports, bracketed paste, the alternate screen and the keyboard modes a program asked for. The program keeps running and the scrollback stays. A program that is still drawing may need a redraw of its own, often `Ctrl+L`.

A [terminal that keeps running](#terminals-that-keep-running) stays reset after you quit and open Zode again. If the process that runs it was started by an earlier version of Zode that cannot record a reset, the tab comes back in the stuck modes, and you reset it again.

## Keyboard Protocol

Zode supports the [kitty keyboard protocol](https://sw.kovidgoyal.net/kitty/keyboard-protocol/). A program that asks for it can tell apart keys that otherwise look the same, such as `Shift+Enter` and `Enter`, or `Ctrl+I` and `Tab`, and, if it asks, hear when a key is held or let go. There is nothing to set up. A program that does not ask gets the same keys as before.

- Keys that Zode's own shortcuts use, including any with `Cmd` or the Windows key, still go to Zode.
- Keys on the numeric keypad are reported as the same keys on the main keyboard.
- Pressing `Shift`, `Ctrl` or `Alt` on its own is not reported.
- For shifted symbols such as `!`, the key is reported by the symbol, not by the key it is on.
- A shortcut in your keymap that sends fixed text (`terminal::SendText`) sends that text as written.

## Option as Meta (macOS)

For Emacs users or applications that use Meta key combinations, enable Option as Meta:

```json [settings]
{
  "terminal": {
    "option_as_meta": true
  }
}
```

This reinterprets the Option key as Meta, allowing sequences like `Alt+X` to work correctly.

## Alternate Scroll Mode

When enabled, mouse scroll events are converted to arrow key presses in applications like `vim` or `less`:

```json [settings]
{
  "terminal": {
    "alternate_scroll": "on"
  }
}
```

## Path Hyperlinks

Zode detects file paths in terminal output and makes them clickable. `Cmd+Click` (macOS) or `Ctrl+Click` (Linux/Windows) opens the file in Zode, jumping to the line number if one is detected.

Common formats recognized:

- `src/main.rs:42` — Opens at line 42
- `src/main.rs:42:10` — Opens at line 42, column 10
- `File "script.py", line 10` — Python tracebacks

## Inline Images

Programs can print pictures straight into the terminal, and Zode draws them in place, between the lines of text. Three protocols are understood:

- **iTerm2 inline images** — `imgcat photo.png`
- **Sixel** — `img2sixel photo.png`, `chafa -f sixel photo.png`
- **Kitty graphics** — `kitten icat photo.png`, `chafa -f kitty photo.png`

A picture takes up whole cells, scrolls with the text around it and is sized in cells, so it grows and shrinks with the terminal font. Text printed over part of a picture takes those cells back. It works the same in a local terminal and in one that runs on another machine.

What is drawn:

- PNG, JPEG, GIF (the first frame), BMP and still WebP files, and the raw pixels Sixel and Kitty send.
- One picture of up to 8 megapixels, with no side longer than 8,192 pixels, sent in up to 8 MiB. iTerm2's parts (`MultipartFile`, `FilePart`, `FileEnd`) together are held to the same size.
- A picture covers at most 1,024 rows. The pictures in one burst of output scroll the terminal by at most 4,096 lines; the ones after that are left out.
- The pictures in one burst of output can cover at most about a million cells (1,048,576), each counted up to one screenful; the ones after that are left out. A picture placed without moving the cursor covers no more rows than the screen has.
- A picture deleted or replaced within the same burst of output that placed it is not drawn. The text there stays, but for one cell, which is left blank.
- Each terminal keeps up to 32 MB of decoded pictures and 1,024 pictures. Past that the oldest go, and where they were is left blank.

What is not: animated WebP files, lossless WebP files whose code tables would take their decoder more than 32 MB (none of the encoders tried writes one), Kitty pictures sent as a file name or through shared memory (use `kitten icat --transfer-mode=stream`), and animations. Kitty's Unicode placeholders are not supported: a program that asks for a picture to be shown through them is answered with an error, so that it can print text instead. A program that asks the terminal what it supports is told about Sixel.

Some agents decide by the terminal's name whether to print pictures, and do not know Zode's. While pictures are on, programs are started with `CLAUDE_CODE_FORCE_TERMINAL_IMAGES=1` for Claude Code, unless you or your environment already set it. A program on another machine does not inherit Zode's environment, so it is given the value Zode itself was started with, if there was one.

Good to know:

- A picture taller than the screen of a full-screen program shows its last rows; the rows that scrolled off the top are gone, as text would be.
- When a program has limited scrolling to part of the screen, a picture taller than that part shows only the rows that fit in it. A program that sets that limit, draws a picture and lifts the limit in one go can still have the picture cover lines outside it.
- Text a program writes on top of a picture in the same burst of output as the picture is covered by it. Text written later takes the cells back, as said above.
- A terminal that runs on another machine sizes a picture by the cells of the window you are looking at. When it is open in two places with different font sizes, the lines after a picture can sit a row or two apart between them.
- A picture that was already on screen when you reopen or join such a terminal is left blank; the ones printed from then on are drawn.
- On Windows, the screen of a local terminal is kept by Windows as well, and Windows does not know that a picture took rows. Resizing the terminal makes Windows draw that screen again, and the pictures on it are gone. The lines a program prints right after a picture can also land under it.
- A program that floods a terminal with pictures, or sends one that is slow to decode, has the next ones skipped for a moment, so that decoding them does not stall the terminal. This holds for local terminals too, so video played as a run of pictures loses frames.

Turn it off to have these sequences ignored, as they were before:

```json [settings]
{
  "terminal": {
    "inline_images": false
  }
}
```

## Predictive Echo

Over a slow connection, such as `ssh` to a far-away machine, every key you type shows up only after it has gone there and back. With predictive echo Zode draws what you type at once, and marks it until the real echo arrives.

```json [settings]
{
  "terminal": {
    "predictive_echo": "auto"
  }
}
```

- `"off"` — nothing is drawn ahead (default)
- `"auto"` — only while the echo is measurably slow (about 30 ms on average, or a single echo of 50 ms), and it stops again once the echo comes back within 30 ms a few times in a row
- `"always"` — on every terminal, slow or not

Printable ASCII characters, `Backspace` and the left and right arrows are drawn ahead. A character that is still a guess is underlined; `predictive_echo_style` changes that to `"dim"` or `"none"`.

Only what you typed is drawn ahead. Whatever follows it on the line, such as a suggestion your shell shows or the rest of a line you are editing in the middle of, is left for the shell to redraw, so for a moment it can be a character off.

Zode draws ahead only on a line where the far side has shown that it echoes your typing. Waiting never counts as proof:

- On every line, the first letter or digit you type is not drawn ahead. Drawing starts once it has come back, so a password prompt that is on the screen, which echoes nothing or only a mask such as `*`, stays blank. After fast typing it can take a few letters more, when the new line begins with the same letters as the one before.
- A line you begin on an empty row, with nothing left of the cursor, is not drawn ahead: that is where you are while a command is still starting, and where a program reads without a prompt (`cat`). It stays so when a prompt appears after your first key.
- A line you begin within a moment of its prompt appearing is not drawn ahead, and neither is the part of a long command that wraps onto the next row.
- After `Tab`, the up or down arrow, a `Ctrl` key, a paste, or a key typed while scrolled back, the rest of that line is not drawn ahead: what the far side prints next is not an echo of your typing. Drawing starts again on the next line, or one line later when you pressed `Enter` before the answer was seen or the key put nothing in at the cursor (`Ctrl-C`, a `Tab` that only lists or beeps).
- In a new terminal, and right after you turn the setting on, the first line or two are not drawn ahead.
- Nothing is drawn in a full-screen program (`vim`, `htop`), while you are scrolled back in the history, or on a line that holds wide characters such as CJK text or emoji.
- Nothing is drawn beside text a program asked to be hidden.
- A guess that turns out wrong, or whose echo does not come within a few seconds, is taken off the screen and the real output shown.
- `Enter` takes the guesses off as well: the line comes back as the far side echoes it.

What is not caught: Zode cannot know that a program is about to stop echoing. Characters you type ahead of a password prompt, before it is on the screen, can show for a moment in these cases:

- a program stops echoing in the middle of a line without printing anything first;
- a question answered with one key is followed at once by a password prompt (`Continue? y`, then the password);
- a program prints text without a line break, such as `Connecting `, and then asks for the password on that row;
- another program prints the very letter you typed at a password prompt.

Such a character shows only while its echo is awaited: it goes when the program prints something that does not fit, and after three seconds at the most. If you type passwords ahead of their prompts, wait for the prompt or leave predictive echo off.

## Panel Configuration

### Dock Position

```json [settings]
{
  "terminal": {
    "dock": "bottom"
  }
}
```

Options: `"bottom"` (default), `"left"`, `"right"`

### Default Size

```json [settings]
{
  "terminal": {
    "default_width": 640,
    "default_height": 320
  }
}
```

When the terminal is docked at the bottom, `default_height` sets the height of the whole bottom dock, not just the terminal — the dock keeps one height across every panel docked there. Switching to the debug panel doesn't move the edge; dragging while the debug panel is active resizes the terminal too.

### Terminal Button

Hide the terminal button in the status bar:

```json [settings]
{
  "terminal": {
    "button": false
  }
}
```

### Toolbar

Show the terminal title in a breadcrumb toolbar:

```json [settings]
{
  "terminal": {
    "toolbar": {
      "breadcrumbs": true
    }
  }
}
```

The title can be set by your shell using the escape sequence `\e]2;Title\007`.

## Quick Commands

The command button in the terminal panel's toolbar lists commands you run often. Picking one types it into the terminal in front. Point at an entry to see what it types.

**Add Quick Command…** at the end of the menu asks for a name and the command, and writes them to your settings. You can also write them yourself:

```json [settings]
{
  "terminal": {
    "quick_commands": [
      { "label": "Run tests", "command": "cargo test" },
      { "label": "Log", "command": "git log --oneline -20", "submit": false },
      {
        "label": "Review",
        "command": "Review the diff and list what could break",
        "agent_prompt": true
      }
    ]
  }
}
```

- A command is entered for you unless it says `"submit": false`.
- With `"agent_prompt": true`, the text goes to the input of the agent running in this project instead of the terminal. It is never sent for you: read it and press Enter.

### Commands of a Project

A project can list its own in `.zode/settings.json`, under the same `terminal.quick_commands` key. Whoever wrote the project chose them, so:

- They are offered only after you [trust the project](./worktree-trust.md).
- The menu lists them apart, under **From This Project**.
- They are only typed. Zode never presses Enter for them, whatever `submit` says, so read the command first. In a terminal that would run each line of a paste as it arrives, several lines are typed as one. A tab in the command is typed as a space, since a shell can run part of a line when you press `Tab`.

Only the settings file at the top of each folder is read, and at most 50 commands from it.

## Integration with Tasks

The terminal integrates with Zode's [task system](./tasks.md). When you run a task, it executes in the terminal. Rerun the last task from a terminal with:

- macOS: `Cmd+Alt+R`
- Linux/Windows: `Ctrl+Shift+R` or `Alt+T`

## Sending Text and Keystrokes

For advanced keybinding customization, you can send raw text or keystrokes to the terminal:

```json [keymap]
{
  "context": "Terminal",
  "bindings": {
    "alt-left": ["terminal::SendText", "\u001bb"],
    "ctrl-c": ["terminal::SendKeystroke", "ctrl-c"]
  }
}
```

## All Terminal Settings

For the complete list of terminal settings, see the [Terminal section in All Settings](./reference/all-settings.md#terminal).

## What's Next

- [Tasks](./tasks.md) — Run commands and scripts from Zode
- [REPL](./repl.md) — Interactive code execution
- [CLI Reference](./reference/cli.md) — Command-line interface for opening files in Zode
