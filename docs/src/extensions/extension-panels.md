---
title: Extension Panels and File Views
description: "Use the panels and file views that Zode extensions add, and know what they can and cannot do."
---

# Extension Panels and File Views {#extension-panels}

An extension can add its own panel to a dock, and its own way of showing a type
of file. It says what to show; Zode draws it, in the same style as the rest of
the app.

## Panels {#panels}

A panel sits in the left, right or bottom dock. The extension decides which
one. When a dock has several of them, each gets a tab at the top. Point at a tab
to see which extension it comes from.

Click the panel's button, or run one of these from the command palette:

- {#action zode::ToggleLeftExtensionPanels}
- {#action zode::ToggleRightExtensionPanels}
- {#action zode::ToggleBottomExtensionPanels}

The refresh button at the top asks the extension for fresh content.

## File Views {#file-views}

If an extension has a view for a type of file, opening such a file shows that
view instead of the editor. It is read only. Edits made to the file elsewhere
show up in it.

Click `Open as Text` to put the ordinary editor in its place. To get the view
back, close the tab and open the file again.

While a view is open, jumping to a line of its file, for example from search
results, lands on the view. Click `Open as Text` first to see the line.

These files always open in the editor:

- files larger than 1 MB
- files that match your [`private_files`](../reference/all-settings.md#private-files) setting

File views are not reopened when you restart Zode.

## When an Extension Is Slow or Fails {#slow-or-failing}

An extension has 10 seconds to answer. If it takes longer, or if it fails, the
panel says so and shows a `Reload` button, which starts it over. The rest of
Zode, and every other extension, goes on as usual.

## What an Extension Can See {#privacy}

- A panel gets nothing about your project just by being shown.
- A file view gets the text of the file it was opened for. It does not get the
  file's name or any other file.
- Panels and file views add nothing to what an extension may run or download.
  That is still set by its [capabilities](./capabilities.md).
- Links open in your browser. Zode opens only `http` and `https` links, and asks
  first when a link's text names a different site than the one it leads to.

An extension can keep a small amount of data for each project, such as a list of
notes. Zode deletes it when you uninstall the extension.

To make your own, see [Developing Panels and File Views](./developing-panels.md).
