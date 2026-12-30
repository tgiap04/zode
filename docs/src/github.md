---
title: GitHub
description: Work with the issues, epics, projects and pull requests of the repository you have open, in a GitHub tab that talks to GitHub straight from your machine.
---

# GitHub

The GitHub tab shows the issues, pull requests and projects of the repository your project's git remote points at. It talks to GitHub straight from your computer with your own account; nothing goes through a zodekit server, and it costs nothing.

## Opening the tab

Click the GitHub icon in the sidebar rail, or run `github: toggle` from the command palette. The tab opens in the middle of the window like a file. Pressing the button again while the tab is in front steps back to the tab you were reading; the GitHub tab stays open and signed in.

The tab is never restored when Zode starts, so opening Zode sends nothing to GitHub. Zode looks for a token only when you open the tab.

## Signing in

There are two ways in, and the tab says which one it is using next to your `@login`.

- **The GitHub CLI.** If `gh` is installed and signed in, Zode asks it for its token (`gh auth token --hostname github.com`) each time the tab opens or reloads. Zode does not store that token. When `gh` holds several accounts, Zode uses the active one; change it with `gh auth switch` and press **Reload**. A `GH_TOKEN` or `GITHUB_TOKEN` variable in Zode's environment wins over `gh`'s login, and the tab says so.
- **Sign in with GitHub.** Zode asks GitHub for a short code; you enter it at `github.com/login/device` and approve. This button only appears in builds that carry zodekit's GitHub app; otherwise use the GitHub CLI.

Sign in with GitHub asks for three scopes:

| Scope      | Why                                                                          |
| ---------- | ---------------------------------------------------------------------------- |
| `repo`     | Read and change issues and pull requests, including in private repositories. |
| `read:org` | Read your organization and team memberships.                                 |
| `project`  | Read and change GitHub Projects.                                             |

The token stays on this machine. Zode keeps it in the system keychain and sends it only to `api.github.com`; it never reaches zodekit's server, and your Zode account does not need to be a GitHub one. Development builds keep it in memory only, so you sign in again after each restart.

**Disconnect** (next to your login, or **GitHub Account** on the Panels page of Settings) forgets the token Zode signed in with, signs out every window using that account, and opens GitHub's page for revoking Zode's access. Zode cannot revoke a token by itself, so revoke the access there to end it for good. A token from the GitHub CLI is left alone; sign out of it with `gh auth logout`. The same page in Settings shows whether you are signed in, and **Sign in with GitHub** there opens the tab and starts signing in.

If GitHub stops accepting the token, the tab says so and waits for you. It never falls back to another token by itself, since that could quietly act as a different account.

### Projects need the `project` scope

The GitHub CLI's usual login does not include it. Without it the Projects section explains what is missing and sends nothing. To add it, run:

```sh
gh auth refresh -s project
```

Then press **Check again**. Signing in with GitHub asks for the scope from the start.

### Organizations with restrictions

- **OAuth App access restrictions.** An organization can block apps its owners have not approved. The tab names the organization and offers **Request access**; an owner then approves the app on GitHub.
- **SAML single sign-on.** The token must be authorized for the organization. The tab offers **Authorize on GitHub**, which opens GitHub's page for it; reload once you are done.

## Picking the repository

Zode reads the `origin` and `upstream` remotes of each git repository in the project and offers every repository on `github.com` it finds, labelled with its remote and whether it is public or private. It never picks upstream over your fork on its own; the first one found is selected, and you switch with the buttons at the top.

- Remotes through an SSH host alias, such as `git@github.com-work:owner/repo`, are not recognised. Use `git@github.com:` or an `https://github.com/` address.
- Only `github.com` is supported, not GitHub Enterprise Server.
- In a remote project, the remotes are read on the remote machine, but `gh`, the keychain and every request to GitHub stay on this machine. On Windows the same holds for WSL: a `gh` signed in only inside a WSL distribution is not found, so sign in with `gh` on Windows or use Sign in with GitHub.
- In a project shared by a collaborator, nothing changes the host's files: checking out a pull request is turned off.

## Issues

The Issues section lists the repository's issues. Each row shows a state icon (open, closed as completed, or closed as not planned, each with its own shape), the number, title and labels, who opened it, the assignees' profile pictures, the comment count and when the issue last changed. Pull requests are left out.

- **Filters**: Open, Closed or All; Assigned to me, Created by me or Mentioning me; a label; a milestone; and an issue type when the repository has types.
- **Search**: typing in the field narrows the issues already loaded. Press Enter to search the whole repository on GitHub. Search has a tighter rate limit, so it only runs on Enter.
- **Load more** fetches the next page; nothing loads on its own as you scroll.

Click an issue to open it in its own tab: title, state, author, labels, assignees, milestone, description and comments, with **Open on GitHub** and **Copy link**.

### Changing issues

Every change comes from a button you press; nothing is written in the background.

- **New issue** opens a dialog with a title, a description in Markdown, labels, assignees, a milestone and, when the repository has issue types, a type. **Create issue** stays off until there is a title, and ⌘↩ (Ctrl-↩ on Linux and Windows) creates the issue from the keyboard. The dialog always shows the account and the repository it will create the issue in, and whether that repository is public or private; if creating fails, everything you entered stays.
- In the issue tab, **Edit** changes the title and description. If someone changed the issue on GitHub after you started editing, Zode says so instead of overwriting it, and keeps your text. The description, here and in **New issue**, and the comment boxes of issues and pull requests have **Write** and **Preview** tabs and a toolbar for headings, bold, italic, quotes, code, links and bulleted, numbered and task lists; a toolbar button applied again takes its formatting off. While typing, ⌘B, ⌘I and ⌘E (Ctrl-B, Ctrl-I and Ctrl-E on Linux and Windows) make the selection bold, italic or code.
- **Close** as completed, not planned or duplicate; **Reopen**.
- Add and remove labels and assignees one at a time (**Assign me** included), and set or clear the milestone. To assign someone, type part of their login or name in the people search, here and in the New issue dialog: once you pause typing, Zode asks GitHub for the people who can be assigned in the repository (the first 20 when the field is empty) and lists each with picture, name and `@login`. ↑ and ↓ move, Enter picks, Esc closes the list, and picking someone already assigned unassigns them. Only that one label or person is sent, so a change someone else made at the same time is kept.
- **Comment** sends a comment; ⌘↩ (Ctrl-↩ on Linux and Windows) sends it from the keyboard.
- Without permission to triage, GitHub ignores labels, assignees and milestones without an error. Zode reads the issue back and tells you what was not applied.

To change several issues at once, tick them in the list and choose **Close…** or **Add label…**. A dialog lists every issue first and asks you to confirm; then a progress bar runs, **Cancel** stops before the next issue, and each issue reports whether it worked.

### Work on an issue in a worktree

**New worktree** in the issue tab, or **New worktree…** in the row's menu, opens the worktree form for an open issue, when the project has a checkout of its repository. The branch is named after the issue. If you choose an agent, it starts in the new worktree with the issue's title and text at its input; you read it and send it. The text is marked as written by someone else, not by you. The worktree's card in the **Branches** panel links back to the issue.

## Epics: sub-issues and issue types

An issue with sub-issues shows its progress, such as _2/5 done_, and opens into its children in the list. In the issue tab, the **Sub-issues** part lists them and lets you add an existing issue, create a new one as a child, move one up or down, or remove one after confirming. **Parent** changes or clears the issue's parent.

GitHub allows at most 100 sub-issues under one parent and 8 levels of nesting; past that, Zode shows GitHub's refusal. The **Type** picker and the type filter appear only when GitHub reports issue types for the repository.

## Projects

The Projects section shows the GitHub Projects linked to the repository. Pick a project and one of its views:

- A **board** view has a column per option of the view's grouping field (Status by default), plus a column for items with no value. Each card shows whether the item is an open or closed issue, a pull request or a draft, its repository and number, title, labels, the assignees' pictures and logins, and the values of the other fields the view shows, such as Priority or an iteration.
- A **table** view shows the view's fields, sorted the way the view sorts them. Roadmap views are shown as a table. Assignees show their pictures and logins, **Linked pull requests** shows how many pull requests are linked (their numbers on hover), and **Sub-issues progress** shows how many sub-issues are done, such as 1/3; cards on a board show the same.

Zode loads the first 500 items of a project and says when there are more; **Load 500 more** fetches the next ones. GitHub does not apply a view's filter for other apps, so Zode shows the filter as text and lists every item. Items you are not allowed to see appear as _Hidden item_.

### Changing a project

- **Move** a card to another column through its right-click menu, by dragging it, or from the keyboard: select a card with ↑ and ↓, then press ⌘↩ (Ctrl-↩ on Linux and Windows) to open the menu. The card moves at once and goes back, with a message, if GitHub refuses.
- **Edit fields** in the table: text, number, date, single select and iteration. Enter saves, Escape cancels. Assignees, labels and milestone belong to the issue, so change them in the issue tab.
- **Add** an existing issue or pull request of the repository, and optionally set its Status.
- **Remove from project…** asks first. It does not delete the issue or pull request; a draft issue lives only in the project and is deleted with it.

Changing a project needs the `project` scope, not just `read:project`; the section says so when the token lacks it.

### Create a project

**New project**, next to the project picker (or **Create project** when the repository has none yet), opens a dialog. Pick the owner: **@me** (your account) or, when an organization owns the repository, that organization. Type a title (up to 256 characters) and choose **Create project**. The project is linked to the repository and picked in the section; GitHub adds a Status field with Todo, In progress and Done. When GitHub refuses (for example, an organization that does not let members create projects), the dialog shows GitHub's message and keeps the title. Creating a project needs the `project` scope as well.

## Pull requests

The Pull requests section lists pull requests with their checks (passed, failed or running), review state, branches and a _Draft_ label. Filter by Open, Closed, Merged or All, and by Created by me or Review requested. Those last two narrow only the pages already loaded; press **Load more** to look further back.

A pull request opens in its own tab. The header shows who wants to merge how many commits, from which branch into which, and how many checks passed. Below it are four tabs: **Conversation** (description and comments, where you can comment), **Commits**, **Checks** (with how long each took and links to their runs) and **Files changed** (each file's diff, where you [review the changes](#reviewing-the-changes)). The side column holds the merge card, the checks, reviewers, labels and the issues the pull request closes.

**Close pull request** (or **Reopen** on a closed one) sits next to **Comment**. A merged pull request can be neither. **New pull request** in the list opens the [form](#new-pull-request) for the project's checkout of the repository, or GitHub's compare page in your browser when the project has none.

### Review threads and reactions

**Conversation** lists the comments left on lines of the diff, thread by thread: the open ones first, then by the newest reply. Each says which file and line it is about, and whether the line has changed since (**Outdated**).

- **Reply** answers in the thread. When a reply cannot be sent, its text stays in the box.
- **Resolve** closes a thread and folds it; **Unresolve** opens it again. Both are there only when GitHub lets you.
- Add a reaction to the description, a comment or a review comment, or click one that is there to join in or take yours back.

### Reviewing the changes

**Files changed** lists the files with their lines added and removed. Click a file to read its diff; Zode asks GitHub for it at that moment. A diff that is very long (over 1,500 lines), one GitHub leaves out because it is too large, and a binary file say so and offer **Open on GitHub**.

- **Comment on a line**: click its number. The left column is the file before the change, the right one the file after it. Shift-click another number in the same column and the same block of changes to comment on a range. **Add to Review**, or ⌘↩ (Ctrl-↩ on Linux and Windows), keeps the comment in your pending review; nothing is sent yet. **Edit** and **Remove** change it, and it stays while you move between the tab's pages. While you edit one, press **Save Comment** or **Cancel** before you start on another line.
- **Submit**: press **Review Changes**, write a summary if you like, then **Comment**, **Approve** or **Request Changes**. Request Changes needs a summary; Comment needs a summary or a line comment. GitHub does not let you approve or request changes on your own pull request, so those two are off there.
- **Viewed** ticks a file off and folds it. The mark is kept on GitHub, so the website shows it too. **Changed since viewed** means the file changed after you ticked it.

A review is sent for the commit whose diff you were shown. If new commits were pushed meanwhile, Zode sends nothing and tells you; reload to read them, or send your review for the older commit. Comments already written stay with the commit they were written on.

A review is sent once. When GitHub refuses it, the reason is shown and everything you wrote stays. When the answer is lost and Zode cannot tell whether the review arrived, it does not send again until you have looked at the pull request and said whether it is there.

### New pull request

{#action git::CreatePullRequest} opens a form for the branch you have checked out:

- **Into** starts as the default branch. For a fork, choose between the repository it came from and the fork itself.
- **Title** starts as the linked issue's title or the last commit's, and **Description** as the repository's pull request template. **Write with Agent** has the commit box's agent write both from the branch's changes.
- When the worktree was made for an issue, **Close issue #… when it is merged** adds a `Fixes` line, unless the description closes the issue already. GitHub closes issues only once the change is in the default branch.
- **Open as a draft** opens it as a draft.

A branch that is not pushed is pushed first, under its own name and never forced. A repository's default branch is never pushed for this: make a branch for the change. Changes that are not committed are not in it, and the form says how many there are. If the branch already has an open pull request into the same base, the form offers that one. When something fails, what you typed and chose stays, also when you close the form and open it again before Zode restarts. What an agent wrote is written anew.

### Checking out a pull request

**Check out** fetches the pull request's branch from the git remote that points at the selected repository and switches to it, in a local branch named `pr-<number>-<branch>` by default. You can edit the name; names git would refuse, names starting with `-`, and names with hidden characters are rejected. If the branch already exists, Zode asks whether to switch to it, as it is, or use another name. With uncommitted changes, Zode stops and asks you to commit or stash them first.

The local branch tracks the pull request's branch, so a pull brings in what others pushed to it. As the two have different names, Zode asks before a push whether it goes [back to the pull request](./git.md#push-configuration) or to a new branch.

A pull request from a **fork** is fetched from `refs/pull/<number>/head`. GitHub takes no push there, so its local branch tracks nothing. Before the fetch, Zode warns you who wrote it and where it comes from: once checked out, the code runs in a trusted worktree, where its project settings, tasks, build scripts and language servers can run without asking. Check it out only if you trust it. The warning appears every time, and Zode runs nothing for you afterwards.

### Merging

**Merge pull request** opens a dialog that shows your account, the pull request, the base branch and only the merge methods the repository allows. The merge is sent with the head commit you saw; if new commits were pushed meanwhile, nothing is merged and the pull request is reloaded.

- Zode never merges past branch protection, even for administrators. A pull request that is blocked, behind, conflicting or a draft says why.
- When GitHub is still working out whether a pull request can be merged, the tab asks you to reload in a moment.
- **Delete `<branch>` after merging** is offered only for a branch in the same repository that is not the default branch, not protected, and still at the commit that was merged. When the repository deletes merged branches itself, the dialog says so instead.

#### Merge when checks pass

Where GitHub offers auto-merge for a pull request (the repository allows it and something still has to happen), the merge card offers **Merge when checks pass**, with the merge methods the repository allows. GitHub then merges it once its requirements are met. When it can be merged now and GitHub also offers auto-merge, the dialog has a **Merge when checks pass** box instead. It is sent with the head commit you saw, like a merge. Zode does not delete the branch for a merge that happens later.

While auto-merge is on, the header says who turned it on and how it will merge, with **Turn Off** if you may.

#### Merge queue

Where the base branch merges through a merge queue, the card offers **Add to Merge Queue**, after the same kind of dialog. Once in, the card shows the position in the queue and what it is waiting for, with **Remove from Queue**. While the pull request is not ready for the queue and GitHub offers auto-merge, the card offers **Merge when checks pass**, and GitHub adds it to the queue then. When GitHub refuses, for example because required checks have not passed, its reason is shown.

### Drafts

**Ready for Review** takes a draft out of draft, and **Convert to Draft** turns an open pull request back into one. The button is in the header, only when GitHub says you may edit the pull request.

### Stacked pull requests

The **Stack** card names the open pull request this one is based on (the one whose head branch is this one's base) and those based on it, within the same repository. Click one to open it. The default branch and branches of forks do not link pull requests. Only the newest few are asked for, and the card says when there may be more.

### When an answer is lost

Every change to a pull request is sent once. If GitHub's answer is lost and Zode cannot tell whether the change was made, it says so and reads the pull request again; it sends nothing else from the tab's buttons until that read succeeds. Press **Reload** if it did not.

Closing an issue or pull request tab does not cancel a comment or a change that is already being sent. If it then fails, a notification names the repository and the number. Signing in again does not replace a tab while it is still sending something. Replies and comments you have typed are kept when you open it again, along with the warning when one of them may already have been posted.

## Safety

Issue and pull request text is written by other people, so Zode draws it with care:

- Markdown is shown without HTML, and images are never downloaded; their alt text is shown instead. The only pictures the tab loads are profile pictures from `https://avatars.githubusercontent.com/`; for any other address, or a picture that fails to load, it shows the person's initials.
- Only `http` and `https` links work. A link whose text shows one address but leads to another names the real host and asks before opening, even when the text has spaces around the address. A plain `http://` link asks first too, and a link Zode refuses to open (such as `javascript:` or `file:`) says so. A link opens inside Zode only when it is exactly a `github.com` issue or pull request.
- Hidden characters, such as right-to-left overrides and zero-width spaces, are shown as `<U+…>` in titles, labels, names, branch names, file paths and diffs.

Every write comes from a button you press, and merging, bulk changes and removals ask first. Writes go out one at a time.

## Rate limits and reloading

Zode does not poll. It reads when you open the tab or a section, and again when you press **Reload**. An issue list that has not changed is answered from GitHub's cache and does not count against your rate limit. The tab header shows how many REST and GraphQL requests you have left and when the limit resets. If you hit the limit, the tab says so, and writes wait before they continue.

## Limitations

- Only `github.com`; GitHub Enterprise Server is not supported.
- A pending review lives in its pull request's tab. Closing the tab or restarting Zode discards it; signing in again, also as another account, keeps it when you open the pull request again. It is not the pending review of github.com: while you have one there, GitHub refuses a review from Zode.
- **Files changed** lists the first 100 files. Diffs are unified, without syntax highlighting, and review threads are not drawn inside them. You cannot comment on a file as a whole.
- Issue templates are not offered yet; **New issue** starts from an empty form.
- Created by me and Review requested on pull requests filter only the pages loaded so far.
- No notifications and no GitHub Actions.

## Settings

| Setting               | Default | What it does                                 |
| --------------------- | ------- | -------------------------------------------- |
| `github_panel.button` | `true`  | Shows the GitHub button in the sidebar rail. |

See [All Settings](./reference/all-settings.md) for how to change it.
