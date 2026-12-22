---
title: Appearance and Visual Customization - Zode
description: Customize Zode's themes, fonts, icons, UI density, and other visual settings to match your preferences.
---

# Appearance

Customize Zode's visual appearance to match your preferences. This guide covers themes, fonts, icons, and other visual settings.

For information on how the settings system works, see [All Settings](./reference/all-settings.md).

## Customize Zode in 5 Minutes

Here's how to make Zode feel like home:

1. **Pick light or dark**: Zode has two themes, Zode Dark and Zode Light, and follows your system by default. Set `theme.mode` to `"light"` or `"dark"` to stop following it.

2. **Toggle light/dark mode quickly**: Press {#kb theme::ToggleMode}. It changes `theme.mode` in your settings file.

3. **Set your font**: Open the Settings Editor with {#kb zode::OpenSettings} and search for `buffer_font_family`. Set it to your preferred coding font.

4. **Adjust font size**: In the same Settings Editor, search for `buffer_font_size` and `ui_font_size` to tweak the editor and interface text sizes.

That's it. You now have a personalized Zode setup.

## Themes

Zode has two built-in themes, Zode Dark and Zode Light. There is no theme selector, and themes from extensions are not loaded. By default Zode switches between them with your system's appearance:

```json [settings]
{
  "theme": {
    "mode": "system",
    "light": "Zode Light",
    "dark": "Zode Dark"
  }
}
```

Colour overrides in `theme_overrides` no longer have any effect; only `background.appearance` and the window effects (opacity, vibrancy, background image) still apply.

→ [Themes documentation](./themes.md)

## Icon Themes

File and folder icons in the Project Panel and tabs are the built-in Zode Icons, tinted by file type and following the theme's appearance, and cannot be changed — there is no Icon Theme Selector, and no other icon theme takes effect.

→ [Icon Themes documentation](./icon-themes.md)

## Fonts

Zode uses four font settings for different contexts:

| Setting                  | Used for                                              |
| ------------------------ | ----------------------------------------------------- |
| `buffer_font_family`     | Editor text                                           |
| `ui_font_family`         | Interface elements                                    |
| `terminal.font_family`   | [Terminal](./terminal.md)                             |
| `data_tools.font_family` | Docker and Database: table cells, Inspect, Stats, SQL |

Zode's defaults are Inter for the interface at 16 pt, and JetBrains Mono for the editor (13 pt, weight 400) and the terminal (12 pt). Both ship with Zode, so they look the same on every platform. Example configuration:

```json [settings]
{
  "buffer_font_family": "JetBrains Mono",
  "buffer_font_size": 14,
  "ui_font_family": "Inter",
  "ui_font_size": 16,
  "terminal": {
    "font_family": "JetBrains Mono",
    "font_size": 14
  }
}
```

`data_tools.font_family` is empty by default, which means the Docker and
Database panels use the terminal's font, and the editor's font if the terminal
has none set. Set it to give those panels a font of their own; it is also under
**Appearance → Database & Docker Font** in the Settings window:

```json [settings]
{
  "data_tools": {
    "font_family": "Berkeley Mono"
  }
}
```

### Font Ligatures

To disable font ligatures:

```json [settings]
{
  "buffer_font_features": {
    "calt": false
  }
}
```

### Line Height

Adjust line spacing with `buffer_line_height`:

- `"comfortable"` — 1.618 ratio
- `"standard"` — 1.3 ratio
- `{ "custom": 1.75 }` — Custom ratio (Zode's default for the editor; the terminal defaults to `{ "custom": 1.6 }`)

## Starting Over

To discard every change you made to your settings, run `zode::ResetAllSettings` or click **Reset All Settings** in the Settings window. Zode saves a backup first. See [Configuring Zode](./configuring-zode.md#reset-all-settings).

## UI Elements

Zode provides extensive control over UI elements including:

- **Tab bar** — Show/hide, navigation buttons, file icons, git status
- **Status bar** — Language selector, cursor position, line endings, [agent usage](./agent-usage.md)
- **Scrollbar** — Visibility, git diff indicators, search results
- **Minimap** — Code overview display
- **Gutter** — Line numbers, fold indicators, breakpoints
- **Panels** — Project Panel sizing; Terminal sizing and docking (Project Panel always docks on the right, opposite the project rail, and cannot be moved)

→ [Visual Customization documentation](./visual-customization.md) for all UI element settings

## The Project Rail

Every open project has a square on the rail down the left edge. Clicking one
switches to that project; right-clicking opens its own menu:

- **Open Project in New Window** — moves the project out of this window. Only
  offered when there is more than one project open, since otherwise the window it
  would move to is this one.
- **Reveal in Finder** / **Copy Project Path** — a project opened over several
  folders copies all of them, one per line.
- **Change Initials…** — the two letters drawn on the square. Useful when two
  projects reduce to the same initials. This changes the square only: the
  project's name, its path and the window title are untouched.
- **Change Colour…** — picks a colour for the square, previewed on the square
  itself while you choose. **Use Default** returns it to the theme's colour. The
  letters switch between light and dark on their own so they stay readable on
  whatever you pick.
- **Remove Project** — takes the project off this window. Nothing on disk is
  touched and the project stays in your recent list.

Squares can be **dragged to reorder** them, and the order is remembered between
sessions. A newly opened project still appears at the top. Dragging a square off
the rail entirely moves that project to a new window — both that and **Remove**
ask for confirmation first, since both take the project off this window.

A number in the top-right corner of a square counts that project's Claude agent
tabs that are waiting on you: a permission dialog on screen, or a finished reply
you have not looked at yet. Focusing the tab clears the second kind. The number
reads **99+** above ninety-nine, and hovering the square names the exact count. Other agents (Codex, OpenCode, Copilot) and tabs Zode
is not tracking are not counted. The dot that shows a project re-indexing after
it wakes sits in the bottom-right corner.

### Agents on the rail

All agents share one **Agents** button. Clicking it opens the agent you used
last. Right-clicking it lists every agent installed on this machine, each with
**New Session** and, for agents that have one, **Without Permission Prompts**.
The menu ends with **Settings**, which opens the two settings below.

`rail_agents` decides what a click opens:

```json [settings]
{
  "rail_agents": {
    "default_agent": "codex",
    "default_mode": "normal"
  }
}
```

- `default_agent` — `"last_used"` (the default), `"claude"`, `"codex"`,
  `"antigravity"`, `"copilot"`, `"opencode"`, `"droid"`, `"pi"`, `"gemini"`,
  `"cursor"`, `"amp"`, `"goose"` or `"qwen_code"`. An agent taken off the rail
  falls back to the one used last, or the first on the rail.
- `default_mode` — `"normal"` (the default) keeps the agent's permission
  prompts. `"without_permission_prompts"` starts a new session without them,
  which lets the agent act without asking; set it only if you mean it. It
  applies only when the click starts a session: an agent that is already open is
  shown as it is, and an agent the click falls back to, because the one in
  `default_agent` is off the rail, keeps its prompts. As from the menu, the
  launch is refused when the installed agent cannot confirm its flag for this.

The bottom of the rail holds only Settings and Account. **Open Project** is the
last row of the project list, and the project list can be shown or hidden from
the rail's right-click menu (or {#kb multi_workspace::ToggleWorkspaceSidebar}).

### Choosing the rail's buttons

Right-click an empty part of the rail, or one of its buttons, to list every
button it can show. Untick a button to take it off the rail and tick it to bring
it back; a block with all its buttons taken off disappears. Project squares and
agent buttons keep their own right-click menus. The choice is saved as
`hidden_rail_buttons`:

```json [settings]
{
  "hidden_rail_buttons": ["containers", "github"]
}
```

## What's Next

- [All Settings](./reference/all-settings.md) — Complete settings reference
- [Key bindings](./key-bindings.md) — Customize keyboard shortcuts
- [Vim Mode](./vim.md) — Enable modal editing
