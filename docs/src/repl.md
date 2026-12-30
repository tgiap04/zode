---
title: REPL - Jupyter Kernels in Zode
description: Run code interactively in Zode with built-in Jupyter kernel support. Execute Python, TypeScript, R, and more inline.
---

# REPL

## Getting started

Zode's built-in REPL uses [Jupyter kernels](https://docs.jupyter.org/en/latest/projects/kernels.html) so you can run code interactively in regular editor files.

<figure style="width: 100%; margin: 0; overflow: hidden; border-top-left-radius: 2px; border-top-right-radius: 2px;">
    <video loop controls playsinline>
        <source
            src="https://customer-snccc0j9v3kfzkif.cloudflarestream.com/aec66e79f23d6d1a0bee5e388a3f17cc/downloads/default.mp4"
            type='video/webm; codecs="vp8.0, vorbis"'
        />
        <source
            src="https://customer-snccc0j9v3kfzkif.cloudflarestream.com/aec66e79f23d6d1a0bee5e388a3f17cc/downloads/default.mp4"
            type='video/mp4; codecs="avc1.4D401E, mp4a.40.2"'
        />
        <source
          src="https://zed.dev/img/post/repl/typescript-deno-kernel-markdown.png"
          type="image/png"
        />
    </video>
</figure>

## Installation

Zode supports running code in multiple languages. To get started, you need to install a kernel for the language you want to use.

**Currently supported languages:**

- [Python (ipykernel)](#python)
- [TypeScript (Deno)](#typescript-deno)
- [R (Ark)](#r-ark)
- [R (Xeus)](#r-xeus)
- [Julia](#julia)
- [Scala (Almond)](#scala)

Once installed, you can start using the REPL in the respective language files, or other places those languages are supported, such as Markdown. If you recently added the kernels, run the `repl: refresh kernelspecs` command to make them available in the editor.

## Using the REPL

To start the REPL, open a file with the language you want to use and use the `repl: run` command (defaults to `ctrl-shift-enter` on macOS) to run a block, selection, or line. You can also click on the REPL icon in the toolbar.

The `repl: run` command will be executed on your selection(s), and the result will be displayed below the selection.

Outputs can be cleared with the `repl: clear outputs` command, or from the REPL menu in the toolbar.

The buttons beside a text output copy it and open it in a tab. As in a [notebook](#notebooks), that tab holds what had been printed when it was opened: what the cell prints afterwards is not added to it.

### Cell mode

Zode supports [notebooks as scripts](https://jupytext.readthedocs.io/en/latest/formats-scripts.html) using the `# %%` cell separator in Python and `// %%` in TypeScript. This allows you to write code in a single file and run it as if it were a notebook, cell by cell.

The `repl: run` command will run each block of code between the `# %%` markers as a separate cell.

```python
# %% Cell 1
import time
import numpy as np

# %% Cell 2
import matplotlib.pyplot as plt
import matplotlib.pyplot as plt
from matplotlib import style
style.use('ggplot')
```

## Notebooks {#notebooks}

An `.ipynb` file opens as a notebook: a column of code and Markdown cells, each code cell with the output saved in the file. A notebook uses the same kernels as the REPL, so the installation steps above apply to it too.

Opening a notebook runs nothing. A kernel starts the first time you run a cell: the one the notebook names if you have it, otherwise one for the notebook's language, otherwise Zode asks you to pick one. It runs in the notebook's own folder and is stopped when the notebook is closed. If a kernel cannot start, or stops by itself, a notice says why.

As in Jupyter there are two modes. In **command mode** keys act on whole cells; `Enter` puts the cursor into the selected cell, which is **edit mode**, and `Escape` leaves it again. Only what you do leaves edit mode: `Escape`, running the cell with `shift-enter`, or a click beside the cells. Answering a prompt, switching tabs, or leaving the window and coming back keeps you typing in the same cell, and a Markdown cell you are editing stays open until then.

| Key (macOS)           | Key (Linux, Windows)  | What it does                      |
| --------------------- | --------------------- | --------------------------------- |
| `shift-enter`         | `shift-enter`         | Run the cell and move to the next |
| `cmd-enter`           | `ctrl-enter`          | Run the cell                      |
| `cmd-shift-enter`     | `ctrl-shift-enter`    | Run every cell                    |
| `alt-up` / `alt-down` | `alt-up` / `alt-down` | Move the cell up or down          |
| `cmd-m`               | `ctrl-m`              | Add a code cell below             |
| `cmd-shift-m`         | `ctrl-shift-m`        | Add a Markdown cell below         |
| `cmd-shift-r`         | `ctrl-shift-r`        | Restart the kernel                |

In command mode only:

| Key                       | What it does                                            |
| ------------------------- | ------------------------------------------------------- |
| `up` / `down`             | Select the cell above or below                          |
| `a` / `b`                 | Add a code cell above or below, and start typing in it  |
| `d d`                     | Delete the cell                                         |
| `m` / `y`                 | Turn the cell into Markdown or into code                |
| `z`, `cmd-z`, `ctrl-z`    | Undo the last delete or conversion of a cell            |
| `shift-z`                 | Redo it                                                 |
| `cmd-shift-z`, `cmd-y`    | The same, on macOS                                      |
| `ctrl-shift-z`, `ctrl-y`  | The same, on Linux and Windows                          |
| `cmd-c` (macOS), `ctrl-c` | Interrupt the kernel; inside a cell the same key copies |

With Vim mode on, `a` enters edit mode instead, `o` and `shift-o` add a cell below and above, and `u` and `ctrl-r` also undo and redo deletes and conversions. The buttons beside the cells do the same things, and `notebook: clear outputs` empties every output.

Saving writes the `.ipynb` file back with the outputs it has. A notebook you did not change is left byte for byte as it was. The file keeps its indentation and line endings, and an output you did not run again is written back exactly as the file had it. If the file changes on disk while the notebook has unsaved changes, Zode asks before overwriting it, and a notebook without unsaved changes reloads. A reload leaves the keyboard where it was: when you were typing in a cell you go on typing in it (or, if that cell is gone, in the cell now in its place), and in command mode you stay in command mode. A file that is not the one the notebook was read from is not overwritten unasked, also when Zode has not noticed the change yet: the save is refused, and saving again asks which version to keep. One gap remains: a change that reaches the file in the instant between Zode's last look at it and the write is overwritten. Closing a notebook you did not change asks nothing.

When another tab holds unsaved changes to the same file, saving the notebook asks first and autosave waits. **Overwrite Them** writes the notebook over that text. **Discard Mine** drops the notebook's own changes and shows the other tab's text, which stays unsaved there. When the file has changed on disk as well, the prompt says so and the first button is **Overwrite Both**.

What to know before relying on it:

- The undo keys above take back deletes and conversions of cells, in command mode; inside a cell they undo its text. Undoing a conversion keeps what you typed in the cell since. Once the converted cell has been run, the conversion is no longer undone, as that would throw the run away: the key goes on to the change before it. The last 50 changes can be taken back. A reload of the file forgets what could be undone, and a cell that was deleted while running comes back without the rest of that run.
- Once you have changed a notebook, a save sorts the keys of the file's JSON, leaves out fields that are not part of the notebook format, and upgrades an old notebook (nbformat 3, and 4.0 to 4.4) to the current format. The first save after a change can therefore show a large diff.
- A read-only file opens as a read-only notebook: its cells cannot be edited, added, moved or deleted. They can still be run, which marks the notebook as changed, and saving then offers to save a copy. The lock on the tab makes it editable.
- A raw cell can be turned into code or Markdown, and only undo turns it back.
- A text output shows its last lines: 32 by default, set by `repl.max_lines`. Turn the wheel over it to go back through up to 10,000 lines of its last 1 MiB. The buttons beside an output copy all of its text, however long, and open it in a tab, without its colours and without what a progress bar wrote over or erased on a line; redraws that move the cursor up are not replayed, so each of their drafts is kept. The tab holds what had been printed when it was opened. An output that is shown as too large, or not shown, has no buttons.
- A running cell keeps at most 8 MiB of printed text per output. Beyond that the beginning is dropped, under the line "The beginning of this output was dropped, as it is too long to keep.", and saving writes only what is kept.
- What a notebook's file holds is drawn within limits, so that a large or damaged file cannot stall Zode. What a kernel sends while a cell runs is shown as before, without them, apart from the 8 MiB above. Saving writes every output the file held back unchanged, whether it was shown or not.
  - A text output longer than 1 MiB shows its end, under the line "The beginning of this output is left out. It is kept in the file."
  - An output too large to draw in its richest form is shown in a smaller one, usually its plain text, under the line "A richer form of this output is not shown. It is kept in the file." This is what happens to HTML with more than about 8,000 tags and to images over 16,384 pixels a side or 128 MiB once decoded. When no form fits, the line is "This output is too large to show. It is kept in the file."
  - A cell draws a bounded amount, and then one line says how many more of its outputs are not shown. As a guide, one cell has room for about a hundred full text outputs, a Markdown list of 2,500 items, a data table of 10 columns and 590 rows, or 3,400 lines of a JSON tree. A pandas table of 100 rows and 20 columns fits; a second one of that size in the same cell is shown as text.
  - Saved text keeps its colours, and the carriage returns and line erasing of progress bars. Other terminal sequences, such as cursor movement, clearing the screen and window titles, are dropped.
  - An SVG output is not drawn when a notebook opens. In its place there is a line with its size and a **Draw SVG** button, above the output's Markdown or plain text form if it has one. An SVG longer than 8 MiB has no button and is never drawn. An SVG can be written to use up all memory or to crash what draws it, so Zode does not look into one from a file until you ask: a notebook you were sent cannot take Zode down by being opened, nor again each time Zode starts and brings its tabs back. `notebook: draw svg outputs` in the command palette draws all of a notebook's SVG outputs. The choice is not remembered, so the button is back when the file is opened again. An output that also has a PNG or JPEG form shows that one, and has no button, even when that picture is damaged or too large to show: its SVG is then not offered either.
  - An SVG that a kernel sends, to a notebook or to the REPL, is drawn at once.
  - SVGs are drawn in the background, one at a time, and within limits. One that is refused is shown as its Markdown or plain text form, if it has one, under a line that says why: "The picture is not shown: …". That happens to an SVG that uses a pattern, a filter, a mask, a marker or text along a path; that names a file or an address to load an image from; that refers to itself in a circle, gives two elements one id, or holds a reference that cannot be read; that declares XML entities or does not give its size; or whose style sheet has comments, refers to other elements or selects elements by their neighbours. It also happens to one that costs too much: longer than 8 MiB, nested more than 128 elements deep, more than 100,000 elements once `use` has copied them, a canvas or layers that take too much memory, far more painting than a plot needs, or more than 10 seconds to draw. All the SVG pictures that have been drawn and are still kept, on screen or not, share 512 MiB of pixels. These limits lower the cost of an SVG; they do not make one from someone you do not trust safe to draw: an SVG written for the purpose can still use up memory or keep the drawing busy, and while one is being drawn the others wait.
  - An animated GIF or WebP written into Markdown as a `data:` address shows its alt text.
  - A Markdown cell that is too large is shown as its text with a line above it. Once you change its text, all of it is drawn as Markdown again. Markdown nested more than 64 levels deep is always shown as it is written.
- A file that is not valid notebook JSON, for example one with merge conflict markers in it, shows the error instead of its cells. Fix it in another editor.
- Notebook tabs come back after a restart and read their file again; a tab whose file is gone or is not a notebook any more does not come back. Unsaved changes are not carried over: Zode asks about them when you close or quit.
- Closing a notebook, its window or Zode stops the notebook's kernel. A kernel on a Jupyter server or an SSH host can still be left running when Zode quits while that kernel is being started, or when the server or host does not answer in time.
- When a kernel dies, or the connection to it is lost, the cells that were running stop with a message. The variables of that kernel are gone: run the cells again to rebuild them. Two cases are not noticed on an SSH host: a kernel that dies while the connection to the host stays up, and, on macOS and Linux, a connection to the host that is lost while the kernel runs (the project itself shows that its connection is gone). The cells go on showing as running until you interrupt or restart the kernel.
- On an SSH host the first run waits up to two minutes for the kernel to start. A host without `ipykernel` says so within about a second, and a working directory that does not exist on the host is named in the error.
- From a Jupyter server, Zode refuses a redirect when a kernel is started or deleted (a login page, for example) and any message over 64 MiB. A message that cannot be read ends that kernel with a notice and deletes it on the server. An `https` server is checked against the system's trusted certificates.

## Language specific instructions

### Python {#python}

#### Global environment

<div class="warning">

On macOS, your system Python will _not_ work. Either set up [pyenv](https://github.com/pyenv/pyenv?tab=readme-ov-file#installation) or use a virtual environment.

</div>

To setup your current Python to have an available kernel, run:

```sh
pip install ipykernel
python -m ipykernel install --user
```

#### Conda Environment

```sh
source activate myenv
conda install ipykernel
python -m ipykernel install --user --name myenv --display-name "Python (myenv)"
```

#### Virtualenv with pip

```sh
source activate myenv
pip install ipykernel
python -m ipykernel install --user --name myenv --display-name "Python (myenv)"
```

### R (Ark Kernel) {#r-ark}

Install [Ark](https://github.com/posit-dev/ark/releases) by downloading the release for your operating system. For example, for macOS just unpack `ark` binary and put it into `/usr/local/bin`. Then run:

```sh
ark --install
```

### R (Xeus Kernel) {#r-xeus}

- Install [Xeus-R](https://github.com/jupyter-xeus/xeus-r)
- Install the R Extension for Zode (search for `R` in Zode Extensions)

<!--
TBD: Improve R REPL (Ark Kernel) instructions
-->

### TypeScript: Deno {#typescript-deno}

- [Install Deno](https://docs.deno.com/runtime/manual/getting_started/installation/) and then install the Deno jupyter kernel:

```sh
deno jupyter --install
```

<!--
TBD: Improve R REPL (Ark Kernel) instructions
-->

### Julia

- Download and install Julia from the [official website](https://julialang.org/downloads/).
- Install the Julia Extension for Zode (search for `Julia` in Zode Extensions)

<!--
TBD: Improve Julia REPL instructions
-->

### Scala

- [Install Scala](https://www.scala-lang.org/download/) with `cs setup` (Coursier):
  - `brew install coursier/formulas/coursier && cs setup`
- REPL (Almond) [setup instructions](https://almond.sh/docs/quick-start-install):
  - `brew install --cask temurin` (Eclipse foundation official OpenJDK binaries)
  - `brew install coursier/formulas/coursier && cs setup`
  - `coursier launch --use-bootstrap almond -- --install`

## Changing which kernel is used per language {#changing-kernels}

Zode automatically detects available kernels and organizes them in the kernel picker:

- **Recommended**: The Python environment matching your active toolchain (if detected)
- **Python Environments**: Virtual environments (venv, virtualenv, Poetry, Pipenv, Conda, uv, etc.)
- **Jupyter Kernels**: Installed Jupyter kernelspecs
- **Remote Servers**: Connected remote Jupyter servers

### Installing ipykernel

Python environments appear in the picker even if ipykernel is not installed. Environments missing ipykernel are dimmed and labeled "ipykernel not installed." When you select one, Zode automatically runs `pip install ipykernel` in that environment and activates it once installation completes.

### How Zode Recommends Kernels

When you run code, Zode selects a kernel automatically:

1. **Active toolchain match**: If a Python environment matches your active toolchain and has ipykernel, Zode uses it
2. **First available Python env**: Otherwise, the first Python environment with ipykernel
3. **Language-based fallback**: If no Python envs are ready, Zode picks a Jupyter kernel matching the code block's language

You can override this by explicitly selecting a kernel from the picker.

### Setting Default Kernels

To configure a different default kernel for a language, you can assign a kernel for any supported language in your `settings.json`:

```json [settings]
{
  "jupyter": {
    "kernel_selections": {
      "python": "conda-env",
      "typescript": "deno",
      "javascript": "deno",
      "r": "ark"
    }
  }
}
```

## Interactive Input

When code execution requires user input (such as Python's `input()` function), the REPL displays an input prompt below the cell output.

Type your response in the text field and press `Enter` to submit. The kernel receives your input and continues execution.

For password inputs, characters appear masked with asterisks for security.

If execution is interrupted while an input prompt is active, the prompt automatically clears when the kernel returns to idle state.

## Debugging Kernelspecs

Available kernels are shown via the `repl: sessions` command. To refresh the kernels you can run, use the `repl: refresh kernelspecs` command.

If you have `jupyter` installed, you can run `jupyter kernelspec list` to see the available kernels.

```sh
$ jupyter kernelspec list
Available kernels:
  ark                   /Users/z/Library/Jupyter/kernels/ark
  conda-base            /Users/z/Library/Jupyter/kernels/conda-base
  deno                  /Users/z/Library/Jupyter/kernels/deno
  python-chatlab-dev    /Users/z/Library/Jupyter/kernels/python-chatlab-dev
  python3               /Users/z/Library/Jupyter/kernels/python3
  ruby                  /Users/z/Library/Jupyter/kernels/ruby
  rust                  /Users/z/Library/Jupyter/kernels/rust
```

> Note: Zode makes best effort usage of `sys.prefix` and `CONDA_PREFIX` to find kernels in Python environments. If you want explicitly control run `python -m ipykernel install --user --name myenv --display-name "Python (myenv)"` to install the kernel directly while in the environment.
