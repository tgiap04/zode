---
title: CSV and Markdown Previews - Zode
description: Edit CSV and TSV files as a table, and edit Markdown in its rendered preview, in Zode.
---

# CSV and Markdown Previews

Two kinds of file can be worked on in a rendered view as well as in the text editor: CSV and TSV files as a table, and Markdown as the page it renders to. In both, what you change goes into the same file as the text editor's, with the same undo history and the same unsaved mark.

## CSV and TSV Tables {#csv-tables}

With a `.csv` or `.tsv` file open, run `csv: open preview` to turn its tab into a table, or `csv: open preview to the side` to have the table beside the text. A `.tsv` file is split at tabs; for a `.csv` file Zode works out whether it uses commas, semicolons or tabs.

Click a cell to select it. Then:

| Input                                                | What it does                                                 |
| ---------------------------------------------------- | ------------------------------------------------------------ |
| Double-click, `Enter`, `F2`                          | Edit the cell                                                |
| Arrow keys                                           | Move the selection; up from the first row reaches the header |
| `Tab` / `Shift-Tab`                                  | Move right or left                                           |
| `Home` / `End`                                       | First or last column of the row                              |
| `Delete`, `Backspace`                                | Empty the cell                                               |
| `Escape`                                             | Drop the selection                                           |
| `Cmd-C` (macOS), `Ctrl-C`                            | Copy the cell's text                                         |
| `Cmd-Z` / `Ctrl-Z`                                   | Undo                                                         |
| `Cmd-Shift-Z` / `Ctrl-Shift-Z`, `Ctrl-Y` (not macOS) | Redo                                                         |

While a cell is being edited:

| Input               | What it does                           |
| ------------------- | -------------------------------------- |
| `Enter`             | Keep the change and move down          |
| `Tab` / `Shift-Tab` | Keep the change and move right or left |
| `Shift-Enter`       | Start a new line inside the cell       |
| `Escape`            | Drop the change                        |
| Clicking elsewhere  | Keep the change                        |

Right-click a cell, a header or a row number to insert a row above or below, delete the row, insert a column to the left or right, or delete the column.

Only the field you change is rewritten, and it is quoted when its new text needs to be: the rest of the file stays byte for byte as it was. Saving from the table does not format the file, so nothing is trimmed and no final newline is added.

Good to know:

- If anything else changes the row you are working on before you finish — another tab, an agent, a reload from disk — your change is not written: the table writes only to a row that still reads as it did when you picked it. A notice says so and holds the text you typed, with a button to copy it. Pick the cell again to carry on. The same goes when the header row was changed.
- For the same reason a cell may not open: when its row or the header was changed before the table had shown it, the table shows the new text and a notice says what changed. Open the cell again.
- The selection is dropped instead of moving to something else: when its row is removed or replaced, when the header or the number of columns changes, and when an undo or redo adds or removes a column.
- An autosave saves what has been kept. The cell still open is not part of it while you are typing; leaving the pane or the window keeps it and, with autosave on focus or window change, saves it.
- In a sorted table the selection stays on its row. When a change moves that row out of view, the next arrow key or `Enter` scrolls to it.
- An undo or redo that adds or removes a column clears the sort.
- A row with a quote that is never closed cannot be changed from the table: its cells cannot be edited, it cannot be deleted, and no row can be added after it. While the file has such a row, columns cannot be added or deleted either. A notice says why. Close the quote in the text editor first.
- A change that would make the file open with another separator next time (a value full of semicolons in a comma-separated file, say) is written in quotes; when that is not enough it is refused, with a notice.
- A file with more than 500 columns shows the first 500, with a notice. From 500 columns on, columns cannot be inserted from the table: open the file as text to add one.
- In a tab-separated file, an empty last field written by the table is saved as `""`.
- On a large file the table shows the old value for a moment after a change.
- Rows and columns cannot be dragged to a new place.
- A file that cannot be edited, such as one in a read-only project, shows the table without the editor and the menu.

## Markdown {#markdown}

With a Markdown file open, run `markdown: open preview` or `markdown: open preview to the side`. Double-click a paragraph, heading, list, table or any other block of the rendered page: the Markdown source of that block opens in an editor in its place, and the rest of the page stays rendered. `Escape`, a click outside it or a move to another tab closes the block and renders it again.

Above the page is a toolbar:

- **Bold**, **Italic**, **Strikethrough**, **Inline Code**, **Link** act on the selected text of the open block. `Cmd-B` and `Cmd-I` (`Ctrl-B` and `Ctrl-I` on Linux and Windows) do the first two.
- **Body Text**, **Heading 1** to **Heading 3**, **Bulleted List**, **Numbered List**, **Task List**, **Quote** change the selected lines.
- **Insert Code Block**, **Insert Table** and **Insert Divider** add a block after the open one, or at the end of the page, and open it.

A task list's checkboxes can be ticked in the rendered page without opening the block. Undo and redo work in the preview with their usual keys.

Good to know:

- A divider, and a paragraph that holds only an image, cannot be opened by double-click. Edit them in the text editor.
- The formatting buttons leave code alone: they do nothing in a code block, or on a selection that includes one.
- In a table, **Bold** and the other text styles work inside one cell at a time. The heading, list and quote buttons do nothing there.
- **Link** does nothing on a reference-style link (`[text][ref]`) or an autolink (`<https://…>`).
- Every button checks its own result before writing it. When the page would then read as something other than what you asked for — a link broken, a line run into its neighbour, a list turned into code — the button does nothing. You will meet this inside a link's address, an HTML tag, a footnote reference or an entity such as `&amp;`, across the edge of inline code, on a divider, on the line that defines a footnote, and on a selection that starts or ends right after a backslash.
- Taking a heading, a list marker or a quote off a line adds a blank line after it where its text would otherwise run into the line below.
- A line that defines a link reference (`[ref]: https://…`) is left as it is by every button.
- A list button moves a list item together with what belongs to it: its sub-items, further paragraphs and code.
- Just after the text has changed, the page takes a moment to catch up. A double-click or a click on a checkbox in that moment does nothing; click again.
- While a block is open, moving between search matches does not scroll the page.
- A preview beside its text editor becomes read-only once that editor's tab is closed.
- From a preview beside its text editor only **Save** works; **Save As** and the save-without-format commands belong to the text editor's tab.
- Autosave does not save what is typed into a preview that replaced its editor's tab; save it yourself.
- While a block is open, a reference-style link or a footnote defined elsewhere on the page shows as plain text.
- A read-only file has no toolbar and its blocks do not open.
