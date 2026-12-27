---
title: Developing Panels and File Views
description: "Add a dock panel or a view for a file type to a Zode extension, drawn from plain parts."
---

# Developing Panels and File Views {#developing-panels}

An extension can add panels to a dock and views for types of files. It never
draws anything itself: it returns a tree of plain parts, such as text, buttons
and tables, and Zode draws them. There is no HTML, no script and no access to the
window.

A complete example is in
[`extensions/panels-example`](https://github.com/tgiap04/zode/tree/develop/extensions/panels-example).

## Requirements {#requirements}

Panels need version 0.9.0 of the extension API, which is not on crates.io. Take
it from Zode's repository:

```toml
[dependencies]
zed_extension_api = { git = "https://github.com/tgiap04/zode" }
```

An older Zode refuses an extension built with this version. An extension that
uses it cannot be offered in the extension gallery yet: install it with
{#action zode::InstallDevExtension}. Extensions built for earlier versions of the
API keep working and need no change.

## Declaring Them {#manifest}

List each panel and file view in `extension.toml`:

```toml
[panels.todo]
name = "To Do"
icon = "list_todo"
side = "right"

[file_views.tally]
name = "Tally"
suffixes = ["tally"]
```

- `todo` and `tally` are the IDs your code is given.
- `icon` is the name of one of
  [Zode's icons](https://github.com/tgiap04/zode/tree/develop/assets/icons),
  without `.svg`. It is optional.
- `side` is `left`, `right` or `bottom`. The default is `right`.
- `suffixes` are the ends of the file names the view is for. If several views fit
  a file, the longest suffix wins.

An extension can have up to 8 panels and 16 file views.

## Drawing a Panel {#drawing}

Implement `draw_panel`. Zode calls it when the panel is first shown and after
each event, and draws the tree you return:

```rust
use zed_extension_api::panels::{Button, Element, Event, TextField};
use zed_extension_api::{self as zed, ProjectStorage, Result};

struct Notes;

impl zed::Extension for Notes {
    fn new() -> Self {
        Self
    }

    fn draw_panel(
        &mut self,
        _panel_id: String,
        event: Option<Event>,
        storage: &ProjectStorage,
    ) -> Result<Element> {
        match event {
            Some(Event::Submitted(change)) => storage.set("note", &change.value)?,
            Some(Event::Pressed(_)) => storage.remove("note"),
            _ => {}
        }
        let note = storage.get("note").unwrap_or_default();
        Ok(Element::column([
            Element::heading("Note"),
            Element::text(note),
            Element::row([
                TextField::new("note").placeholder("New note").into(),
                Button::new("clear", "Clear").into(),
            ]),
        ]))
    }
}

zed::register_extension!(Notes);
```

If you return an error, the panel shows it with a `Reload` button.

### Parts {#parts}

| Part                                 | What it draws                                   |
| ------------------------------------ | ----------------------------------------------- |
| `Element::column`, `Element::row`    | Its children below or beside each other         |
| `Element::list`, `numbered_list`     | Its children as a list                          |
| `Element::text`, `heading`           | Plain text                                      |
| `Element::styled_text`               | Text that is muted, a success, warning or error |
| `Element::markdown`                  | Markdown, without HTML or images                |
| `Element::code`                      | A code block, highlighted by language           |
| `Element::table`                     | A table; every row needs a cell for each column |
| `Element::progress`                  | How far along something is, from 0 to 1         |
| `Element::separator`                 | A line                                          |
| `Button`, `TextField` and `Checkbox` | Something to press, fill in or check            |

Buttons, text fields and checkboxes need an ID that no other part of the tree
has. Events carry it.

### Events {#events}

| Event       | When it is sent                                      |
| ----------- | ---------------------------------------------------- |
| `Pressed`   | A button was pressed                                 |
| `Changed`   | The text of a field changed                          |
| `Submitted` | Enter was pressed in a field                         |
| `Toggled`   | A checkbox was changed                               |
| `Refresh`   | The refresh button was pressed                       |
| `None`      | The panel is drawn for the first time, or once again |

Events arrive one at a time and in order. While your code is busy, changes to
one field are joined, and only the latest text is sent.

A text field keeps what the user typed unless you return a different `value` than
the last time. After `Submitted`, the field always takes the `value` you return,
so return an empty one to clear it.

### Drawing Again {#redraw}

To show something that changes by itself, ask for another call:

```rust
zed::panels::request_redraw("todo", 1000)?;
```

The second argument is the number of milliseconds to wait. Zode redraws a panel
this way at most twice a second, and only while it is on screen.

## Drawing a File {#file-views}

Implement `draw_file_view`. It gets the text of the file and works like
`draw_panel` otherwise:

```rust
fn draw_file_view(
    &mut self,
    _view_id: String,
    text: String,
    _event: Option<Event>,
    _storage: &ProjectStorage,
) -> Result<Element> {
    Ok(Element::text(format!("{} lines", text.lines().count())))
}
```

It is called again when the text changes. A view cannot change the file. It is
not given the name of the file either.

## Keeping State {#state}

`ProjectStorage` keeps text by key, separately for each project and extension. A
project is known by its first folder, so you can add folders to it later. It has `get`, `set`, `remove` and `keys`. Zode deletes it when the extension is
uninstalled.

Keep there everything you need later. Zode starts an extension anew after a crash
or a call that took too long, and what was in its memory is then gone.

## Limits {#limits}

| What                               | Limit               |
| ---------------------------------- | ------------------- |
| Time to answer a call              | 10 seconds          |
| Calls                              | 20 a second         |
| Parts in a tree, with table cells  | 2,000               |
| Parts inside each other            | 16                  |
| Text in one part, except a table   | 64 KB               |
| Text in a tree                     | 512 KB              |
| Text sent from a field             | 16 KB               |
| Size of a file for a view          | 1 MB                |
| `ProjectStorage`, for each project | 256 KB, 1,000 keys  |
| A key and a value in the storage   | 256 bytes and 64 KB |

A tree over a limit is not drawn: the panel shows which limit it was. `set`
returns an error when the storage is full, or when what was kept could not be
read.
