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
| `Alt-Shift-Up` / `Alt-Shift-Down`                    | Move the row up or down                                      |
| `Alt-Shift-Left` / `Alt-Shift-Right`                 | Move the column left or right                                |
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

Right-click a cell, a header or a row number to insert a row above or below, move or delete the row, move the column, insert a column to the left or right, or delete it. Each move is one undo step.

The button at the right of a column header sorts the table by that column: once for ascending, again for descending, a third time to clear. Numbers are compared as numbers, so `2` comes before `10`, and they come before text; empty cells come first. Only a dot marks decimals: `1,000` and `0,5` are not read as numbers and sort as text. Sorting changes only what is shown, never the file.

Type in the **Filter rows** field over the table to show only the rows with a cell that contains the text, whatever its case. Edits and row actions still go to the row you see, and moving a row puts it past the one shown next to it. A row you insert while filtering is shown and selected, and stays shown until you change the filter's text or the delimiter. `Escape` empties the field, and `Enter` returns to the table.

A cell that holds nothing but an `http` or `https` address is a link: `Cmd`-click (macOS) or `Ctrl`-click its text to open it. A plain click selects the cell and a double click edits it, as in any other cell. Nothing opens if the table re-sorts, or otherwise changes, between the press and the release so that another row or another address is under the pointer when you let go.

The line under the table counts the rows (the header is not one of them) and the columns. Its **Delimiter** button splits the file at commas, semicolons, tabs or pipes instead of what Zode worked out; **Auto** goes back to that. The choice is for this view and does not change the file.

Only the field you change is rewritten, and it is quoted when its new text needs to be: the rest of the file stays byte for byte as it was. Saving from the table does not format the file, so nothing is trimmed and no final newline is added.

Good to know:

- If anything else changes the row you are working on before you finish — another tab, an agent, a reload from disk — your change is not written: the table writes only to a row that still reads as it did when you picked it. A notice says so and holds the text you typed, with a button to copy it. Pick the cell again to carry on. The same goes when the header row was changed.
- For the same reason a cell may not open: when its row or the header was changed before the table had shown it, the table shows the new text and a notice says what changed. Open the cell again.
- The selection is dropped instead of moving to something else: when its row is removed or replaced, when the header or the number of columns changes, and when an undo or redo adds or removes a column.
- An autosave saves what has been kept. The cell still open is not part of it while you are typing; leaving the pane or the window keeps it and, with autosave on focus or window change, saves it.
- In a sorted table the selection stays on its row. When a change moves that row out of view, the next arrow key or `Enter` scrolls to it.
- An undo or redo that adds or removes a column, changes the header of the sorted column, or swaps that column with its neighbor, clears the sort.
- Rows cannot be moved while the table is sorted, as the table then does not show the order of the file. Clear the sort first.
- A row that no longer contains the filter's text after a change is hidden, and a hidden row is not selected.
- Picking a delimiter drops the selection and clears the sort.
- A column keeps its place's width when it is moved: widths do not travel with columns.
- A row with a quote that is never closed cannot be changed from the table: its cells cannot be edited, it cannot be deleted or moved, and no row can be added after it. While the file has such a row, columns cannot be added, moved or deleted either. A notice says why. Close the quote in the text editor first.
- A change that would make the file open with another separator next time (a value full of semicolons in a comma-separated file, say) is written in quotes; when that is not enough it is refused, with a notice.
- A file with more than 500 columns shows the first 500, with a notice. From 500 columns on, columns cannot be inserted from the table: open the file as text to add one.
- In a tab-separated file, an empty last field written by the table is saved as `""`.
- A file larger than 1 MiB is read in the background, so the table shows the old value for a moment after a change. A change you make while it is catching up waits and is then made; a move key repeated while a move is still under way is ignored. If the file keeps changing underneath, is reloaded or the table is closed first, what waits is given up and a notice says why: "the file keeps changing", "the file was reloaded first" or "the table was closed first".
- Rows and columns are moved from the menu or with the keys; they cannot be dragged.
- A file that cannot be edited, such as one in a read-only project, shows the table without the editor and the menu.

## Markdown {#markdown}

With a Markdown file open, run `markdown: open preview` or `markdown: open preview to the side`. Click a paragraph, heading, list, table or any other block of the rendered page: that block opens in an editor in its place, with the cursor where you clicked, and the rest of the page stays rendered. Dragging across rendered text selects it and opens nothing. `Escape`, a click outside it or a move to another tab closes the block and renders it again.

The page is set in the interface font: its text follows `ui_font_family`, `ui_font_size` and `ui_font_weight`, and `buffer_font_size` does not change it. Code keeps the family and weight of the buffer font, and a code block opened for editing is shown at the editor's own size. Zooming the editor for the session, as `Cmd-+` and `Cmd--` (`Ctrl-+` and `Ctrl--` on Linux and Windows) do by default, zooms the page too; a zoom that is saved to `buffer_font_size` does not.

Above the page is a toolbar:

- **Bold**, **Italic**, **Strikethrough**, **Inline Code**, **Link** act on the selected text of the open block. `Cmd-B` and `Cmd-I` (`Ctrl-B` and `Ctrl-I` on Linux and Windows) do the first two.
- **Body Text**, **Heading 1** to **Heading 3**, **Bulleted List**, **Numbered List**, **Task List**, **Quote** change the selected lines.
- **Insert Code Block**, **Insert Table** and **Insert Divider** add a block after the open one, or at the end of the page, and open it.
- **Insert Image** asks for an image file and links it where the cursor is (see [Images](#markdown-images)).

A task list's checkboxes can be ticked in the rendered page without opening the block. Undo and redo work in the preview with their usual keys.

### Slash menu {#markdown-slash-menu}

Type `/` on an empty line of the open block for a menu of what can go there: **Paragraph**, **Heading 1** to **Heading 5**, **Bullet List**, **Numbered List**, **Task List**, **Quote**, **Bold**, **Italic**, **Strikethrough**, **Inline Code**, **Link**, **Code Block**, **Table**, **Divider**, **Mermaid Diagram** and **Image**. Go on typing to filter it by name or by another word for it, such as `/h4`, `/todo` or `/flow`. Move with `Up` and `Down`, and choose with `Enter`, `Tab` or a click. What you choose takes the place of the `/` and the filter, and one undo takes it back. `Escape` closes the menu and leaves the text as you typed it. A list chosen directly under a line of text gets a blank line before it. A choice the line cannot take, such as bold inside a link's address, leaves what you typed. The menu does not open after other text, in code, or in a table.

### Tables {#markdown-tables}

Click a cell of a table to edit it: the table opens as a grid rather than as Markdown, with the cursor in that cell. Each change is written to the file as you make it, and rewrites only the cell you are in. One case changes more: in a table written without the outer `|`, a row whose new text could not be read without them gains them, and every row does if that is not enough.

- `Tab` and `Shift-Tab` go to the next and the previous cell and select its text. `Tab` in the last cell adds a row; `Shift-Tab` in the first goes to the block above.
- `Enter` goes to the cell below. In the last row it starts a new block under the table.
- The arrow keys cross into the next cell at the edge of one, and into the block above or below at the edge of the table.
- `Shift-Enter` breaks the line inside a cell. It is written as `<br>`, which the rendered page shows as a line break, as it does `<br/>` and `<br />`. The grid breaks a line only at `<br>` and shows the other two as they are written.
- A `|` you type is written as `\|`, so it stays in its cell.
- `Backspace` in an empty cell goes back a cell. When the whole row is empty, with no text past the last column either, it deletes the row, unless it is the row of titles; when the table is nothing but an empty row of titles it deletes the table.
- `Escape` closes the table.

Right-click a cell to insert a row above or below it or a column to either side, or to delete its row, its column or the table. The row of titles cannot be deleted, and neither can the last column. Each of these is one step to undo, as is what you type in one cell. Column alignment (`:---`, `:--:`, `---:`) is kept, and a new column has none.

A row can hold more cells than the table has titles. The grid does not show them: **Delete Column** leaves them out of sight, where they were, and **Delete Row** and **Delete Table** take them along.

When the file changes while a cell is open, because another editor or an agent wrote to it, the cursor stays in the same cell wherever that cell has gone. When it cannot be told where that is, as when its row or column was deleted or the lines around it were rewritten, the table closes. A table that such a change makes too large for the grid (see below) closes too, and a notice says why. A menu opened before such a change does its work on the row and column it was opened on, or nothing. When a change cannot be written, a notice says so and the file is left as it is.

The slash menu and images are not available in a cell. A table inside a list or a quote opens as its Markdown source, and so does one of more than 2,000 cells or 64 KB, which the grid would be too slow for.

### Images {#markdown-images}

Paste a picture or a copied image file, drop image files onto the preview, or use **Insert Image** or `/image`. The image is saved in the same folder as the document and linked with its relative path, as `![](name.png)`, with spaces and other special characters escaped.

- A picked or dropped file keeps its name; a pasted picture is called `zode-paste-` followed by a number made from the time. A bitmap or TIFF from the clipboard is saved as PNG.
- Nothing is ever overwritten: a taken name becomes `name copy.png`, then `name copy 2.png`, and so on.
- The link goes where the cursor of the open block is, or at the end of the page when no block is open. It goes after a code block rather than into it, and is refused where the code block or HTML above is not closed. Undo takes the link out and leaves the file.
- Files larger than 18 MB are refused, and so is anything that is not a regular file, such as a folder, a pipe or a device.
- Images cannot be added inside a table cell.
- When the clipboard also holds text, as after copying cells of a spreadsheet, the text is pasted.
- Images cannot be added in a remote project (SSH, WSL or a shared project you joined), or to a document that has not been saved to a file yet.

### Front matter and callouts

A block of metadata between `---` or `+++` lines at the very top of a file is shown as a quiet **Front Matter** box. It is read-only in the preview, so edit it with **Source**.

A `---` opens metadata only when what follows reads as YAML: a `key:` line or a list item, or the closing line at once. `#` comment lines may stand above the first key, with blank lines between them; after a blank line only a `key:` line counts, so a heading over a list stays a slide. Otherwise it is a divider, so a file of slides that starts with `---` and `# Title` stays editable.

A quote whose first line is `> [!NOTE]`, `> [!TIP]`, `> [!IMPORTANT]`, `> [!WARNING]` or `> [!CAUTION]` is drawn as a coloured box with that label. Click it to edit it like any quote.

### What the open block shows

The open block is your Markdown source, drawn in the page's font, with these formatting characters hidden and their effect shown:

- the `**` or `__` of bold, the `*` or `_` of italic and the `~~` of strikethrough;
- the backticks of inline code;
- the `#`s of a heading, which is drawn at the heading's size;
- the `[` and `](address)` of a link.

When the cursor moves into or next to one of these, or a selection reaches it, its characters come back so that you can edit them; they are hidden again when the cursor leaves. Hiding changes nothing in the file.

Everything else stays as source:

- A block that is or contains a code block, HTML or a divider is shown entirely as source, in the editor's font. This includes a list or a quote holding one, or holding a [table](#markdown-tables).
- Images, list markers, task boxes, the `>` of a quote, reference-style links, autolinks, footnotes, the line under a `===` or `---` heading, and backslashes are always visible.

### Moving between blocks

The keys carry on into the block next door:

- `Up` on the first line and `Down` on the last line go to the block above or below; `Left` at the very start and `Right` at the very end do the same.
- `Enter` at the end of a paragraph, heading, divider or closed code block starts a new block below. In a list or a quote it carries on as usual, and on an empty item it leaves the list or quote for a new block.
- `Backspace` at the start of a block removes the block if it is empty, or joins a paragraph onto the block above. Where joining would break the Markdown, such as below a code block, a table or a callout that is only its `[!NOTE]` line, the cursor only moves up.

### Source and preview

**Source**, at the left of the toolbar, goes to the text editor of the file, with the cursor where it was in the open block. Come back with the editor's preview button, or `Cmd-Shift-V` (`Ctrl-Shift-V` on Linux and Windows).

Good to know:

- A divider, and a paragraph that holds only an image, cannot be opened by a click. Reach them with the arrow keys from the block next to them, or edit them in the text editor.
- The formatting buttons leave code alone: they do nothing in a code block, or on a selection that includes one.
- In a table, **Bold** and the other text styles work inside one cell at a time. The heading, list and quote buttons are turned off in the grid, and do nothing in a table shown as source.
- **Link** does nothing on a reference-style link (`[text][ref]`) or an autolink (`<https://…>`).
- Every button checks its own result before writing it. When the page would then read as something other than what you asked for — a link broken, a line run into its neighbour, a list turned into code — the button does nothing. You will meet this inside a link's address, an HTML tag, a footnote reference or an entity such as `&amp;`, across the edge of inline code, on a divider, on the line that defines a footnote, and on a selection that starts or ends right after a backslash.
- Taking a heading, a list marker or a quote off a line adds a blank line after it where its text would otherwise run into the line below.
- A line that defines a link reference (`[ref]: https://…`) is left as it is by every button.
- A list button moves a list item together with what belongs to it: its sub-items, further paragraphs and code.
- Just after the text has changed, the page takes a moment to catch up. A click on a block or on a checkbox in that moment does nothing; click again.
- While a block is open, moving between search matches does not scroll the page.
- A preview beside its text editor becomes read-only once that editor's tab is closed.
- From a preview beside its text editor only **Save** works; **Save As** and the save-without-format commands belong to the text editor's tab.
- Autosave does not save what is typed into a preview that replaced its editor's tab; save it yourself.
- While a block is open, a reference-style link or a footnote defined elsewhere on the page shows as plain text.
- A read-only file has only the **Source** and **Preview** buttons in its toolbar, and its blocks do not open. Double-click its text to put the text editor's cursor there.
