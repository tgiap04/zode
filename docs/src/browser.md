---
title: Browser
description: Open web pages in a tab beside your code, point an agent at what to change in them, and keep profiles, passwords and extensions.
---

# Browser

Zode has a browser that opens as an editor tab. The globe icon in the left rail, just above the database icon, opens it (`browser: toggle browser` in the command palette). Press the icon again to go back to the tab you were reading.

It uses the web engine your system already has: WebKit on macOS, Microsoft Edge WebView2 on Windows, and an installed Chrome, Chromium, Edge, Brave or Vivaldi on Linux. Nothing is downloaded, and nothing runs until a browser tab is shown.

## Platforms

| Platform | Engine                        | Developer tools        | Profiles       | Chrome extensions |
| -------- | ----------------------------- | ---------------------- | -------------- | ----------------- |
| macOS    | WebKit (as in Safari)         | Safari's Web Inspector | macOS 14 or up | —                 |
| Windows  | WebView2 (Chromium)           | Edge DevTools          | Yes            | Yes               |
| Linux    | An installed Chromium, unseen | —                      | Yes            | Yes               |

On a Windows machine without the WebView2 runtime, and on Linux with none of the browsers above, links open in your default browser, and a browser tab offers **Open in Default Browser**.

Lighthouse is not available. Use **Open in Default Browser** in the toolbar when you need it.

### On Linux

Zode runs the browser it finds with no window of its own, with data kept apart from your own browser's, and draws its pages in the tab. To choose which one, set the path of its program:

```json
{
  "browser": {
    "chromium_path": "/usr/bin/brave-browser"
  }
}
```

Compared with the other systems:

- There are no developer tools and no right-click menu. The console, network and storage panels work.
- A page's own **Copy** buttons do not reach your clipboard. Pressing `ctrl-c` does.
- **Print** saves the page to your Downloads folder as a PDF.
- A page gets ten downloads for each click. A page that closes itself while it is still saving a file keeps its tab until the file is saved.
- Pages get no camera, microphone or location, and a site that asks for a name and password with the browser's own dialog does not open.
- Chromium from the Snap Store cannot read hidden folders in your home folder. Extensions may not load in it, and it may not be able to upload files from such folders. The other browsers have no such limit.

## Opening links

Links in the terminal, in code, in hover popups, in Markdown previews and in agent replies open in the Zode browser when you hold `cmd` (macOS) or `ctrl` (Linux, Windows) and click them. Right-click a link to choose:

- **Open in IDE Browser**
- **Open in Default Browser**
- **Copy Link**

Only `http` and `https` links open inside Zode. Signing in to Zode, GitHub and other services always uses your default browser, because those pages need its saved logins.

To open links in your default browser instead, set:

```json
{
  "browser": {
    "open_links_in": "system"
  }
}
```

### Links from remote projects

In a project opened over SSH, a link to `localhost` points at the remote machine. When you open one, Zode forwards that port over the project's SSH connection and opens the forwarded address, for example `http://localhost:3000` becomes `http://127.0.0.1:3000` on your computer. The forward is in the list behind the **Ports** button, where you can stop it, and lasts until the project disconnects. If the port cannot be forwarded, Zode shows the error with an **Open original URL** button and opens nothing by itself. Docker and other non-SSH connections open the link as written.

To open `localhost` links as written, without forwarding, turn it off:

```json
{
  "browser": {
    "forward_remote_localhost": false
  }
}
```

## Design Mode

Point at what should change in a page instead of describing where it is. Turn on **Design Mode** in the toolbar (`browser: toggle design mode`), click an element, and write what should change. Pick as many as you need, then press **Send to Agent**: the notes are put at the input of an agent tab for you to read over and send. If that agent is still starting, or is asking you something, the notes stay where they are and Zode says why; send them again once the agent is at its prompt.

To mark up what you mean, press the pencil on a note and draw on its picture: freehand lines, rectangles and arrows, all in red. **Undo** (`cmd-z`, `ctrl-z`) takes the last one back, **Done** keeps the drawing and **Cancel** drops what you just did. The agent gets the picture with your drawing on it. Drawing needs an editor window, so a browser in a window of its own does not offer it.

Each note carries the element's HTML, its main styles, where it is on the page and a picture of it. What is typed in a password field is left out, and so are the parts of the page's address that can hold secrets. The page's text is marked as the page's, not yours, because it may try to steer the agent. **Copy Notes** copies the same text for use elsewhere, and is the way to send notes from a browser in a window of its own. The pictures of notes you sent or copied stay in Zode's temporary folder for about a week, for the agent to look at; the others are deleted with their note.

## Browser tools for agents

An agent tab started in a local or WSL project gets Zode's browser tools over MCP, so the agent opens and works pages in a browser tab here instead of starting a separate browser. Its first page opens in a pane beside the agent; later pages reuse that tab unless it asks for a new one.

| Tool                       | What it does                                                                                      |
| -------------------------- | ------------------------------------------------------------------------------------------------- |
| `browser_open`             | Opens an http or https address (or a bare host such as `localhost:3000`) and waits for it to load |
| `browser_snapshot`         | Lists the page's headings, text, links, buttons and fields, each control with a ref such as `e12` |
| `browser_screenshot`       | Takes a picture of what the page shows, of the whole page, or of one element                      |
| `browser_click`            | Clicks an element by its ref                                                                      |
| `browser_type`             | Types into a field by its ref, or picks an option of a select; can press Enter after              |
| `browser_press_key`        | Sends a key such as `Escape` to whatever has focus                                                |
| `browser_eval`             | Runs JavaScript in the page and answers with the result; `await` works                            |
| `browser_wait_for`         | Waits up to 30 seconds for text to appear                                                         |
| `browser_console_messages` | Lists what the page wrote to its console since it last loaded                                     |
| `browser_network_requests` | Lists the page's requests: method, status, type, time and address, without headers or bodies      |
| `browser_tabs`             | Lists the tabs the agent opened, and which one is current                                         |
| `browser_switch_tab`       | Makes another of those tabs the current one                                                       |
| `browser_set_viewport`     | Shows the page at a [device size](#device-sizes)                                                  |
| `browser_close`            | Closes the agent's current tab, unless it holds design notes you have not sent                    |

The two lists keep their newest entries, at most 200 of them, and say when they were cut. With the `browser.devtools_capture` setting off, Zode records neither, and the two tools say so. The addresses in them have their secrets masked, as [the history](#the-toolbar) does.

The tools reach only the tabs the agent opened with `browser_open`; your own tabs are never touched. They use the profile that new tabs in the project use, with its cookies, so a site you signed in to in Zode is signed in for the agent too: an agent running without permission prompts can act on that site as you. Page text the agent reads is the page's, not yours, and may try to steer it. Zode marks text taken from a page as page content when it hands it to the agent.

Claude Code, Codex, Copilot and opencode get the tools; Antigravity has no way to take an MCP server for one session and does not. The agent asks before its first use of each tool, as it does for any MCP tool, unless it runs without permission prompts. Check that the tools are there with `/mcp` in Claude Code, where the server is called `zode`.

In a WSL project the agent reaches the tools by running Zode's Windows executable from inside WSL, so WSL's Windows interop must be on, as it is by default. Projects over SSH and in containers do not get the tools: an agent there has no way to reach this computer.

To turn the tools off for agents started afterwards:

```json
{
  "browser": {
    "agent_browser_tools": false
  }
}
```

## The toolbar

Back, forward, reload (stop while loading), the address bar, the preview size, developer tools and **Open in Default Browser**. Text in the address bar that is not an address is searched for, with the address in `browser.search_url` (`%s` stands for the text); an empty or relative value falls back to DuckDuckGo. `localhost` and IP addresses open over `http`, other addresses over `https`.

As you type, the address bar suggests up to eight pages your tab's [profile](#profiles) has been to, by their title and address, those visited most and most lately first. Press `up` or `down` to pick one and `enter` to go there, or click it. `escape` closes the list. With nothing picked, `enter` goes by what you typed.

A page counts as visited once the tab has stayed on it for a second. A page that then changes its address without loading anew adds one more entry, at its latest address. Each profile keeps its last 2,000 pages in a file on your computer, at most 200 of them from one site. Pages in a tab an agent opened are not kept. **Clear browsing data** deletes the history. An address is kept without its secrets. A user name and password in front of the host are removed. The values of parameters that only ever hold secrets, such as a token, a password, a secret or a signature, become `***`. The values of `code`, `key`, `state`, `nonce`, `auth`, `session`, `sessionid` and `sid` do so only when they are 16 characters or longer. The same holds after a `#`, hash routes included. A page title that is itself an address, as a page with no title of its own may be given, is masked the same way. A suggestion that had such a value opens with `***` in its place. Addresses kept by an earlier version are masked the same way when the history is read, and are saved masked at the next change.

| Action                | macOS                                 | Linux, Windows               |
| --------------------- | ------------------------------------- | ---------------------------- |
| Focus the address bar | `cmd-l`                               | `ctrl-l`                     |
| Reload                | `cmd-r`                               | `ctrl-r`, `f5`               |
| Back / forward        | `cmd-[` / `cmd-]`                     | `alt-left` / `alt-right`     |
| Developer tools       | `cmd-alt-i`                           | `ctrl-shift-i`, `f12`        |
| Find in page          | `cmd-f`, then `enter` / `shift-enter` | `ctrl-f`, `f3` / `shift-f3`  |
| Zoom                  | `cmd-=`, `cmd--`, `cmd-0`             | `ctrl-=`, `ctrl--`, `ctrl-0` |
| New browser tab       | `cmd-t`                               | `ctrl-t`                     |

Printing and clearing browsing data are in the command palette (`browser: print`, `browser: clear browsing data`).

**Open in a Floating Window** in the toolbar opens the page in a window of its own that stays above other windows, with its own page; the tab stays where it was. Links that ask for a new window open in that window's page. The browser is also on the `+` menu of the floating dock.

Developer tools always open in a window of their own, including from **Inspect Element** in the page's right-click menu. The pin button next to developer tools keeps their window above Zode's, so it stays in view while you click around the page. It applies to every browser tab and lasts until Zode quits. Tools opened from the floating window always sit above it, pinned or not.

A page can only ask for new windows with web addresses (`http`, `https`, or a blank page); requests for `file:`, `javascript:` and other addresses are ignored. The address bar and the saved tab address always come from the browser itself, never from the page.

## Device sizes

The size menu in the toolbar shows the page at a phone, tablet or laptop size, centered in the tab. Phone and iPad sizes also send a mobile user agent, so sites that check it serve their mobile pages; switching to or from one reloads the page. The rotate button turns the device.

## Profiles

A profile keeps its own cookies, site data, history, passwords and extensions, so one tab can be signed in to your work account and another to your own. The profile button in the toolbar moves the tab to another profile, which loads its page again, and picks the one that new tabs in this project use.

**Manage Profiles…** in the same menu (`browser: manage browser`) opens a window to add, rename and remove profiles and to choose the one new tabs use elsewhere. Removing a profile deletes everything it kept. The **Default** profile cannot be removed.

### Bringing your logins along

**Import Cookies** in that window copies cookies into a profile, so that sites you are signed in to elsewhere are signed in there too. They come from:

- **A browser on this computer:** Chrome, Edge, Brave, Vivaldi, Chromium or Firefox. Your system may ask you to let Zode read the browser's key.
- **A file** in the `cookies.txt` format, or JSON as cookie extensions export it.

Name the sites you need rather than taking them all: a cookie is as good as a password for as long as it lasts, and agents use the profile too.

Recent Chrome and Edge on Windows lock their cookies to the browser itself. Zode does not work around that; it says how many it could not read, and a file is the way to bring those. Safari's cookies are not read.

### Passwords

Zode can offer to save the passwords you sign in with, and fill them in from the button in the address bar. It is off until you turn it on:

```json
{
  "browser": {
    "password_manager": true
  }
}
```

Passwords are kept encrypted on this computer, each profile apart, with the key in your system's keychain. A password is filled in only when you pick it, and only on the site it was saved for. Agents have no tool to read the saved ones, but one can read what is on a page it opened, a filled-in field included. A copied password is cleared from the clipboard after a minute, or when you quit Zode, unless you have copied something else since. On Windows it is also kept out of the clipboard history and is not sent to your other devices.

**Passwords** in the manager window lists them, copies one, adds one by hand, and imports the CSV file that browsers and password managers export. Delete that file afterwards: it is not encrypted.

### Extensions

On Windows and Linux a profile can have Chrome extensions, such as React DevTools. In **Extensions**, paste a link to one in the Chrome Web Store, or choose the folder of one you are building. Zode lists every site it can read, what else it can do and what it may ask for later before you add it. When adding it would replace an extension already installed in the profile, the offer names that one and its version, and the new one takes over what the old one kept.

The extensions button in the toolbar lists the ones in use and opens their page or options. Extensions do not update by themselves; add one again to get its newest version. Parts of Chrome that Zode does not have, such as an extension's own toolbar popup, open as a page, and an extension that depends on them may not work.

## PDF, audio and video files

Opening one of these files from the project panel or the file finder shows it in a browser tab, in place of the unreadable text it used to open as:

- **PDF** — `.pdf`
- **Audio** — `.mp3`, `.wav`, `.m4a`, `.aac`, `.ogg`, `.oga`, `.flac`, `.opus`
- **Video** — `.mp4`, `.m4v`, `.mov`, `.webm`

The tab carries the file's name, and opening the file again goes back to its tab. The file is shown by the same engine as web pages, so what it can play is what that engine can play.

Good to know:

- Audio and video start playing as soon as their tab is shown.
- A tab that plays audio or video is not [released while hidden](#memory), so that it does not stop.
- A file the engine cannot show stays in its tab with a message saying so. It is not saved to your downloads folder.
- A file's tab shows that file only: a link or a dropped file does not take it to another file on your machine.
- In a remote project the file is copied to your machine first, which takes a moment. Files over 100 MiB are refused, and so is a fourth file while three are still being copied. The limit also stops a file that grew after the project listed it. The copy is deleted when the tab is closed, and such a tab is not reopened after a restart.
- If the connection to the remote machine is lost, a copy that is under way stops and the tab says why. Open the file again once you are reconnected.
- A guest in a shared project gets the file as before, not in a browser tab.
- Renaming or moving the file leaves its tab on the old path.

## Cookies, downloads and permissions

Cookies and site data are shared by every browser tab of a [profile](#profiles), in every project, and kept when you quit. **Clear browsing data** deletes those of the tab's profile, and its history.

Downloads go to your Downloads folder (made if it is missing), never over an existing file. Names a file system would refuse, such as `CON`, trailing dots or `?`, are changed. A bar under the page shows progress and **Show in Folder**.

On macOS and Windows, when a page asks for the camera or microphone, the system asks you first. On Linux such a request is refused.

## Memory

A browser tab costs nothing until it is shown. A tab you have not looked at for 10 minutes releases its page and reloads it when you come back; a tab that is still downloading keeps its page until the download ends. Change the time, or turn it off with `0`:

```json
{
  "browser": {
    "unload_hidden_tabs_after_minutes": 10
  }
}
```

Browser tabs are restored when you reopen a project, as addresses only; each page loads when you first show its tab.
