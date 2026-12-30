---
description: Zode is a text editor that supports lots of Git features
title: Zode Editor Git integration documentation
---

# Git

Zode has built-in Git support that lets you manage version control without leaving the editor. The Git Panel shows your working tree state, staging area, and branch information. Changes you make on the command line are reflected immediately in Zode.

For operations that Zode doesn't support natively, you can use the integrated terminal.

## Git Panel

The Git Panel shows the state of your working tree and Git's staging area.

You can open the Git Panel using {#action git_panel::ToggleFocus}, or by clicking the Git icon in the status bar.

In the panel you can see the state of your project at a glance: which repository and branch are active, what files have changed and the current staging state of each file.

Zode monitors your repository so that changes you make on the command line are instantly reflected.

### Configuration

Open the Settings Editor (`Cmd+,` on macOS, `Ctrl+,` on Linux/Windows) to customize Git behavior. Settings are spread across two pages:

- **Panels > Git Panel**: Panel position, tree vs flat view, status display style
- **Version Control**: Gutter indicators, inline blame, hunk styles

#### Moving the Git Panel

By default, the Git Panel docks on the left. Go to **Panels > Git Panel** and change **Git Panel Dock** to move it to the right or bottom.

#### Switching to Tree View

The Git Panel shows a flat list of changed files by default. To see files organized by folder hierarchy instead, toggle **Tree View** in the panel's context menu, or enable it in **Panels > Git Panel**.

#### Inline Blame

Zode shows Git blame information on the current line. To turn this off or add a delay before it appears, go to **Version Control > Inline Git Blame**.

#### Hiding the Gutter Indicators

The colored bars in the gutter that show added, modified, and deleted lines can be hidden. Go to **Version Control > Git Gutter** and set **Visibility** to "Hide".

#### Commit Message Line Length

Zode wraps commit messages at 72 characters (a Git convention). To change this, search for "Git Commit" in Settings and adjust **Preferred Line Length**.

## Repositories

The Git Panel's **Repositories** section, above **Changes**, lists one row per Git repository in
the project. It is shown whether the project has one repository or several — for example, several
worktrees opened together. Like the other sections, you can collapse it from its header.

- Click a repository's row to make it the active repository; the active row is highlighted.
- Every row's branch name is a button — click it to open the branch picker for that row's
  repository, not only the active one.
- The fetch/pull/push button (see [Fetch, Push, and Pull](#fetch-push-and-pull)) only appears on
  the active row, since {#action git::Fetch}, {#action git::Push}, and {#action git::Pull} always
  act on the active repository.
- With no repository open, this section shows "No Git repositories" and, if a folder is open, an
  **Initialize Repository** button.
- The section shows up to five repositories before it scrolls.
- The reload button (↻) in the section header rescans every project folder from disk, picking up
  newly created Git repositories that the file watcher missed. See
  [Reloading a project folder](./visual-customization.md#project-panel).

You can also switch the active repository from anywhere in Zode via the {#action git::SelectRepo}
action in the Command Palette.

## Commit Graph

The **Graph** section of the Git Panel and the Git Graph tab (the **Open Git Graph** button in the section header) show the commit history as a graph. The section's **Auto**/**All** button picks the log source: **Auto** follows the checked-out branch, **All** shows every ref.

It also works in WSL and SSH windows: commits are fetched from the host in pages and commit details in batches. See [Remote Development](./remote-development.md#the-git-graph-in-remote-windows).

Instead of rows, the section can show:

| Message                                     | Meaning                                                                                                       |
| ------------------------------------------- | ------------------------------------------------------------------------------------------------------------- |
| "Loading graph…"                            | The commits are still being fetched.                                                                          |
| "No commits"                                | The log has no commits.                                                                                       |
| "No branch checked out"                     | **Auto** with a detached HEAD. Switch to **All** to load the graph anyway.                                    |
| "Could not load the graph: _error_"         | The log failed. It is not retried automatically; reload the panel, or reopen the Git Graph tab, to try again. |
| "Git graph is not supported for collab yet" | Collab guests do not get the graph.                                                                           |

A commit whose details cannot be read shows "Unavailable". A branch name that starts with `-` is refused as a log source.

### Commit Actions

In the Git Graph tab, right-click a commit, on its row or on the lines beside it:

- **Check Out Commit** checks the commit out with HEAD detached. Git refuses if local changes would be overwritten, ignored files included, and Zode never forces it. If HEAD is already detached and holds commits that no branch or tag does, Zode says how many you would leave behind, and offers to create a branch for them first.
- **Cherry-Pick** applies the commit's changes to the current branch as a new commit.
- **Revert** adds a commit that undoes the commit's changes.
- **Copy SHA** copies the full commit hash.
- **Open** opens the commit's diff.

A merge commit can't be cherry-picked or reverted here, and none of the first three runs while a [merge, rebase, cherry-pick or revert is paused](#paused-git-operations). A cherry-pick or revert that hits conflicts stays paused for you to finish. While an agent is running in the checkout, **Check Out Commit**, **Cherry-Pick** and **Revert** ask first.

These work in remote projects too, where they run on the host. A host running an older Zode says so instead; reconnect to update it.

## Project Diff

You can see all of the changes captured by Git in Zode by opening the Project Diff ({#kb git::Diff}), accessible via the {#action git::Diff} action in the Command Palette or the Git Panel.

All of the changes displayed in the Project Diff behave exactly the same as any other multibuffer: they are all editable excerpts of files.

You can stage or unstage each hunk as well as a whole file by hitting the buttons on the tab bar or their corresponding keybindings.

### Comparing with a Branch or Tag

{#action git::BranchDiff} shows what your branch changes, compared with the default branch. The **Base:** button in its header picks any other branch or tag. Zode remembers the choice for each repository while the window is open.

### Images

Changed images are listed above the text of the Project Diff. An image selected in the Git Panel opens in the same view, and in a commit, **View Image** in the file's header does. It shows the version before and the version after, with the size of each in pixels and bytes:

- **Side by Side**: one next to the other.
- **Swipe**: both in one place, with a line you drag to show more of one or the other.
- **Onion Skin**: the new one over the old one, faded as far as you drag.

An added or deleted image has one version. PNG, JPEG, WebP, GIF, SVG, BMP, TIFF, ICO and PNM are shown; an SVG also keeps its text diff. A file over 20 MiB is not loaded, nor is a picture of more than 67 megapixels. A GIF whose frames would take more than 512 MiB of memory plays only the first ones. A version that the repository keeps in Git LFS is not compared: Zode says so in its place.

### Word Diff Highlighting

By default, Zode highlights changed words within modified lines to make it easier to spot exactly what changed. To disable this globally, open the Settings Editor and go to **Languages & Tools > Miscellaneous**, then turn off **Word Diff Enabled**.

To disable word diff for specific languages only, add this to your settings.json:

```json
{
  "languages": {
    "Markdown": {
      "word_diff_enabled": false
    }
  }
}
```

### Diff View Styles

Zode displays diffs in two modes: **split** (side-by-side comparison) or **unified** (inline changes). Split view is the default.

#### Changing the diff view

Open the Settings Editor ({#kb zode::OpenSettings}) and search for "diff view style". Select either **Split** or **Unified**.

To change the default, add this to your `settings.json`:

```json
{
  "diff_view_style": "unified"
}
```

See [Configuring Zode](./configuring-zode.md) for more about the Settings Editor.

#### Split vs unified

- **Split**: Shows the original and modified versions side by side. Useful for comparing file structure or reviewing large changes.
- **Unified**: Shows changes inline with additions and deletions in a single view. Useful for focusing on specific line changes.

You can switch between modes at any time. Your preference applies to [Project Diff](#project-diff), [File History](#file-history), and [Stash Diff View](#stash-diff-view). These diff views function as [multibuffers](./multibuffers.md), allowing you to edit multiple excerpts simultaneously.

## File History

File History shows the commit history for an individual file. Each entry displays the commit's author, timestamp, and message. Selecting a commit opens a diff view filtered to show only the changes made to that file in that commit.

To view File History:

- Right-click on a file in the Project Panel and select "View File History"
- Right-click on a file in the Git Panel and select "View File History"
- Right-click on an editor tab and select "View File History"
- Use the Command Palette and search for "file history"

## Fetch, Push, and Pull

Fetch, push, or pull from your Git repository in Zode via the buttons available on the Git Panel or via the Command Palette by looking at the respective actions: {#action git::Fetch}, {#action git::Push}, and {#action git::Pull}.

### Push Configuration

Zode respects Git's push configuration. When pushing, Zode checks the following in order:

1. `pushRemote` configured for the current branch
2. `remote.pushDefault` in your Git config
3. The branch's tracking remote

This matches Git's standard behavior, so if you've configured `pushRemote` or `pushDefault` in your `.gitconfig` or via `git config`, Zode will use those settings.

When a branch tracks a branch of another name, as a `fix` that tracks `origin/main` does, Zode asks before pushing: to `origin/fix`, which it then tracks, or to `origin/main`. It does not ask when Git's own `push.default` already says where a plain `git push` goes.

## Remotes

When your repository has multiple remotes, Zode shows a remote selector in the Git Panel. Click the remote button next to push/pull to choose which remote to use for that operation.

## Staging Workflow

Zode has two primary staging workflows, using either the Project Diff or the panel directly.

### Using the Project Diff

In the Project Diff view, you can focus on each hunk and stage them individually by clicking on the tab bar buttons or via the keybindings {#action git::StageAndNext} ({#kb git::StageAndNext}).

Similarly, stage all hunks at the same time with the {#action git::StageAll} ({#kb git::StageAll}) keybinding and then immediately commit with {#action git::Commit} ({#kb git::Commit}).

### Using the Git Panel

From the panel, you can simply type a commit message and hit the commit button, or {#action git::Commit}. This will automatically stage all tracked files (indicated by a `[·]` in the entry's checkbox) and commit them.

<!-- Show a set of changes with default staged -->

Entries can be staged using each individual entry's checkbox. All changes can be staged using the stage-all icon that appears when you hover over the **Changes** section header, or {#action git::StageAll}.

<!-- Add media -->

## Committing

Zode offers two commit textareas:

1. The first one is available at the top of the Git Panel, inside the **Changes** section, above the file list. Hitting {#kb git::Commit} immediately commits all of your staged changes.
2. The second is available via the action {#action git::ExpandCommitEditor} or via hitting the {#kb git::ExpandCommitEditor} while focused in the Git Panel commit textarea.

### When a Hook Refuses the Commit

A commit that a hook, or Git itself, refuses leaves a bar above the commit box. **View Log** shows what was printed, and **Fix with Agent** puts a prompt with the end of it at an agent's input. The prompt tells the agent to fix the code, not to get around the hook, and not to commit.

### Committing in Several Repositories

When one task spans several repositories of a project, {#action git::CommitSeveralRepositories}, also in the menu next to the push button, commits them with one message. Tick the repositories, and choose whether to push them and open a pull request for each.

- If anything is staged in one of them, only staged changes are committed, in all of them. Otherwise changed files are, and new files only with **Add new files too**. A repository whose changes are all left out this way is not pushed either.
- For a pull request, each repository must be on a branch of its own. One that is on the default branch is left as it is, with nothing committed or pushed.
- They go one after the other, a repository inside another first. One that fails does not stop the others; its row says why, and **Try Again** takes up what is left. A repository with a failed one inside it is left as it is. When a hook refuses a commit, what Zode staged for it is unstaged again.
- A branch goes to the remote it tracks, or to `origin` under its own name. When your Git configuration sends it elsewhere (`remote.pushDefault`, `pushRemote` or `pushurl`), Zode does not push it and says so.
- When the commit would also finish a merge, cherry-pick or revert that a repository is stopped in, Zode names those repositories and asks first. **Leave Out** unticks them; press **Commit** again for the rest.
- A repository that switches branches after you press **Commit**, while Zode is asking for instance, is left as it is, and its row says so.

### Undoing a Commit

As soon as you commit in Zode, the Git Panel shows the commit's subject line below the commit textarea. Click it to open the commit's details, or hover it for a quick preview.

To undo the commit, open the overflow menu (**⋯**) on the **Changes** section header and choose "Uncommit", which performs the `git reset HEAD^ --soft` command.

### Configuring Commit Line Length

By default, Zode sets the commit line length to `72` but it can be configured in your local `settings.json` file.

Find more information about setting the `preferred-line-length` in the [Configuration](#configuration) section.

## Branch Management

### Creating and Switching Branches

Create a new branch using {#action git::Branch} or switch to an existing branch using {#action git::Switch} or {#action git::CheckoutBranch}.

### Deleting Branches

To delete a branch, open the branch switcher with {#action git::Switch}, find the branch you want to delete, and use the delete option. Zode will confirm before deleting to prevent accidental data loss.

> **Note:** You cannot delete the branch you currently have checked out. Switch to a different branch first.

## Worktrees

Create a worktree from the **Branches** panel: a second checkout of the repository with a branch of its own, where an agent can work without touching your files. In a project with several repositories, tick the ones that get a worktree; each gets one with the same branch name. If you opened a folder that holds the repositories, only the one you asked for is ticked, and the new window shows the worktrees without that folder. **Open in New Worktree** in the menu of an existing branch opens that branch in a worktree, so what you commit there is on it. Git allows a branch in one checkout at a time: one that is open elsewhere is opened at the same commit, without the branch. To make one for a GitHub issue, use [**New worktree…**](./github.md#work-on-an-issue-in-a-worktree) on the issue.

### Where a New Branch Starts

A new branch starts from `HEAD`. To start it from somewhere else, fill in **Base** on the **Name** tab with a local or remote branch, a tag or a commit, or pick one from the list. Zode checks it before making anything. With several repositories ticked, one that lacks the base is named and no worktree is made. The new branch does not track a remote base, so its first push goes to a branch of its own name. Only a remote branch checked out under the same name is tracked, and the branch of a [pull request you check out](./github.md#checking-out-a-pull-request).

### Checking Out Only Some Folders

Turn on **Only these folders** to keep a large repository small in a new worktree: tick the folders you want, out of those the base holds. Files at the top of the repository and next to the folders' parents come along, as with [`git sparse-checkout`](https://git-scm.com/docs/git-sparse-checkout) in cone mode. The last five sets of folders of a repository are offered again. This applies to one repository at a time, and a worktree that cannot be completed is removed again.

### Naming the Branch from the Work

With an agent chosen and the name left empty, Zode makes up a branch name. Once the agent has its first prompt, a notification offers a name made from its words. Nothing is renamed unless you press **Rename**, and nothing is offered for a name you typed or a branch that has an upstream. No model is asked.

### Files Git Ignores in a New Worktree

A new worktree has only what is committed, so files such as `.env` are missing from it. There are two ways to have them there:

- **Copies**: list the files in a `.worktreeinclude` file at the root of the repository, with the syntax of `.gitignore`. Those Git ignores are copied from the main checkout. Commit the file so that everyone has it.
- **Links**: list directories in [`git_worktree_shared_directories`](./reference/all-settings.md#git-worktree-shared-directories), such as `node_modules`. Each worktree shares the main checkout's directory, so nothing is copied, and a change in one shows in all. A directory that Git does not ignore in a repository is passed over there. On Windows, so is one that some commit of the repository has files in, and a notification says so: checking that commit out in the worktree would change the main checkout's files. When your ignore patterns cover a shared directory but not a link to it (`target/`, for example), Zode adds a line for it to the repository's `.git/info/exclude`. The line applies to every checkout of the repository, the main one included, and to every branch. It stays after the worktree is removed; delete it by hand if you no longer want it.

If something could not be brought along, the worktree is still made and a notification says what is missing. In a remote project it is only in the log of the remote server. Removing a worktree removes the links and leaves what they point to.

### Notes and Status

Each worktree's card can carry a status (**To do**, **In progress**, **In review** or **Done**), a note, and the issue it was made for. Set them from the card's menu. An agent with the [orchestration tools](./managing-agents.md#agents-that-start-agents) can set the status and note of its own worktree. They stay on this machine and are not part of the repository.

### Pull Requests on Cards

A card shows the pull request of its branch: its number, whether it is a draft, open or merged, the review decision and whether checks pass. Click it to open it in the [GitHub tab](./github.md).

Nothing is asked of GitHub until you have opened the GitHub tab and signed in there. While that tab is open, Zode asks about each repository when the **Branches** panel is shown, and at most every two minutes while the panel is visible and the window is active. When you close the tab, the cards keep what they last showed; when you sign out or change accounts, they forget it. To turn it off:

```json
{
  "branch_panel": {
    "show_pull_requests": false
  }
}
```

### Removing a Worktree

Deleting a worktree from its card or from the worktree picker asks first. Files Git ignores in it, such as a copied `.env` or local databases, are deleted with the folder. An agent still running in the worktree is stopped before it is removed, including one kept running in the background with no tab. If the worktree is at a detached HEAD whose last commits no branch or tag holds, the question says how many, and **Create Branch** keeps them on a new branch before the worktree goes. When Zode cannot count them, as in a remote project, it says it could not check. "The worktree was not removed" means that an agent in it did not stop or could not be reached, that HEAD moved while the worktree was being deleted, or that a branch with the offered name was made while the question was open: remove the worktree again.

A task with the [`delete_worktree` hook](./tasks.md#worktree-hooks) runs in a worktree before Zode removes it, whether from its card, the worktree picker or the clean-up of finished worktrees. If the task fails, or has not ended after 60 seconds, Zode shows the end of its output and asks whether to remove the worktree anyway. Before the task runs, Zode checks whether Git would refuse the removal, because the worktree has uncommitted changes or untracked files, holds a submodule or is locked. If so, it shows Git's reason, and neither runs the task nor removes anything. When it cannot check, as with an older remote server, it asks first.

The clean-up looks at each worktree again just before it removes it, and keeps one that has been used since the list was shown. It also skips a worktree with an agent tab open in it, an agent kept running in the background in it, or a terminal working in it. A shell on a remote host counts as working in the folder it was started in; one that changes into the worktree later is not seen. While a terminal is open whose folder Zode does not know, nothing is offered. A tab that mirrors a terminal of another computer does not count.

To see what a worktree takes on disk, choose **Show Size** in its card's menu, or **Show Sizes** when the clean-up asks. Links are not followed, and the Git objects that worktrees share are not counted. This is not offered in remote projects.

## Merge Conflicts

When you encounter merge conflicts after a merge, rebase, or pull, Zode highlights the conflicting regions in your files and displays resolution buttons above each conflict.

### Viewing Conflicts

Conflicting files appear in the Git Panel with a warning icon. You can also see conflicts in the Project Diff view, where each conflict region is highlighted:

- Changes from your current branch are highlighted in green
- Changes from the incoming branch are highlighted in blue

### Resolving Conflicts

Each conflict shows three buttons:

- **Use [branch-name]**: Keep the changes from one branch (shows the actual branch name, like "main")
- **Use [other-branch]**: Keep the changes from the other branch (like "feature-branch")
- **Use Both**: Keep both sets of changes, with your branch's changes first

Click a button to resolve that conflict. The conflict markers are removed and replaced with your chosen content. After resolving all conflicts in a file, stage it and commit to complete the merge.

### Resolving Conflicts with an Agent

While files are in conflict, the Git Panel shows **Fix with Agent** above the commit box. It puts a prompt with the names of those files at the input of the agent running in that checkout, or of a new one, and you send it. The prompt asks for a repair only: staging, committing and continuing the merge or rebase stay with you.

> **Tip:** For complex conflicts that need manual editing, you can edit the file directly. Remove the conflict markers (`<<<<<<<`, `=======`, `>>>>>>>`) and keep the content you want.

### Paused Git Operations

While a merge, rebase, cherry-pick or revert is stopped part way, whether Zode or a terminal started it, the Git Panel names it above **Changes**:

- **Continue** takes it on with the message Git prepared; no editor opens. It stays disabled until every conflicted file is resolved and staged.
- **Skip** (rebase, cherry-pick and revert) leaves out the commit Git stopped on. It asks first: resolved conflicts and staged changes are lost, and a rebase drops every change to tracked files.
- **Abort** puts the branch back where it was before the operation started. It asks first: resolved conflicts and staged changes are lost, and a rebase drops every change to tracked files.

The questions of **Skip** and **Abort** name the commit the operation is stopped on. If the operation has moved on by the time you answer, for example because an agent took it further, nothing is run.

If Git refuses a step, **View Log** on the notification shows what it printed.

## Stashing

Git stash allows you to temporarily save your uncommitted changes and revert your working directory to a clean state. This is particularly useful when you need to quickly switch branches or pull updates without committing incomplete work.

### Creating Stashes

To stash all your current changes, use the {#action git::StashAll} action. This will save both staged and unstaged changes to a new stash entry and clean your working directory.

### Managing Stashes

Zode provides a stash picker accessible via {#action git::ViewStash} or from the Git Panel's overflow menu. From the stash picker, you can:

- **View stash list**: Browse all your saved stashes with their descriptions and timestamps
- **Open diffs**: See exactly what changes are stored in each stash
- **Apply stashes**: Apply stash changes to your working directory while keeping the stash entry
- **Pop stashes**: Apply stash changes and remove the stash entry from the list
- **Drop stashes**: Delete unwanted stash entries without applying them

### Quick Stash Operations

For faster workflows, Zode provides direct actions to work with the most recent stash:

- **Apply latest stash**: Use {#action git::StashApply} to apply the most recent stash without removing it
- **Pop latest stash**: Use {#action git::StashPop} to apply and remove the most recent stash

### Stash Diff View

To view a stash's contents, select it in the stash picker and press {#kb stash_picker::ShowStashItem}. From the diff view, you can use these keybindings:

| Action                               | Keybinding                   |
| ------------------------------------ | ---------------------------- |
| Apply stash                          | {#kb git::ApplyCurrentStash} |
| Pop stash (apply and remove)         | {#kb git::PopCurrentStash}   |
| Drop stash (remove without applying) | {#kb git::DropCurrentStash}  |

## Git Integrations

Zode integrates with popular Git hosting services to ensure that Git commit hashes and references to Issues, Pull Requests, and Merge Requests become clickable links.

Zode currently supports links to the hosted versions of
[GitHub](https://github.com),
[GitLab](https://gitlab.com),
[Bitbucket](https://bitbucket.org),
[SourceHut](https://sr.ht) and
[Codeberg](https://codeberg.org).

### Creating a Pull Request

{#action git::CreatePullRequest}, also in the menu next to the push button, opens a form when the remote is on `github.com` and you are [signed in to GitHub in Zode](./github.md#signing-in). Otherwise it opens the host's page in your browser. See [New pull request](./github.md#new-pull-request).

### Self-Hosted Instances

Zode automatically identifies Git hosting providers by checking for keywords in your Git remote URL. For example, if your self-hosted URL contains `gitlab`, `gitea`, or other recognized provider names, Zode will automatically register that hosting provider without any configuration needed.

However, if your self-hosted Git instance URL doesn't contain identifying keywords, you can manually configure Zode to create clickable links to your instance by adding a `git_hosting_providers` setting so commit hashes and permalinks resolve to your domain:

```json [settings]
{
  "git_hosting_providers": [
    {
      "provider": "gitlab",
      "name": "Corp GitLab",
      "base_url": "https://git.example.corp"
    }
  ]
}
```

The `provider` field specifies which type of hosting service you're using. Supported `provider` values are `github`, `gitlab`, `bitbucket`, `gitea`, `forgejo`, and `sourcehut`. The `name` is optional and used as a display name for your instance, and `base_url` is the root URL of your self-hosted server.

You can configure multiple custom providers if you work with several self-hosted instances.

### Permalinks

Zode also has a Copy Permalink feature to create a permanent link to a code snippet on your Git hosting service.
These links are useful for sharing a specific line or range of lines in a file at a specific commit.
Trigger this action via the [Command Palette](./getting-started.md#command-palette) (search for `permalink`),
by creating a [custom key bindings](key-bindings.md#custom-key-bindings) to the
`editor::CopyPermalinkToLine` or `editor::OpenPermalinkToLine` actions
or by simply right clicking and selecting `Copy Permalink` with line(s) selected in your editor.

## Diff Hunk Keyboard Shortcuts

When viewing files with changes, Zode displays diff hunks that can be expanded or collapsed for detailed review:

- **Expand all diff hunks**: {#action editor::ExpandAllDiffHunks} ({#kb editor::ExpandAllDiffHunks})
- **Collapse all diff hunks**: Press `Escape` (bound to {#action editor::Cancel})
- **Toggle selected diff hunks**: {#action editor::ToggleSelectedDiffHunks} ({#kb editor::ToggleSelectedDiffHunks})
- **Navigate between hunks**: {#action editor::GoToHunk} and {#action editor::GoToPreviousHunk}

> **Tip:** The `Escape` key is the quickest way to collapse all expanded diff hunks and return to an overview of your changes.

## Action Reference

| Action                                    | Keybinding                            |
| ----------------------------------------- | ------------------------------------- |
| {#action git::Add}                        | {#kb git::Add}                        |
| {#action git::StageAll}                   | {#kb git::StageAll}                   |
| {#action git::UnstageAll}                 | {#kb git::UnstageAll}                 |
| {#action git::ToggleStaged}               | {#kb git::ToggleStaged}               |
| {#action git::StageAndNext}               | {#kb git::StageAndNext}               |
| {#action git::UnstageAndNext}             | {#kb git::UnstageAndNext}             |
| {#action git::Commit}                     | {#kb git::Commit}                     |
| {#action git::ExpandCommitEditor}         | {#kb git::ExpandCommitEditor}         |
| {#action git::Push}                       | {#kb git::Push}                       |
| {#action git::ForcePush}                  | {#kb git::ForcePush}                  |
| {#action git::Pull}                       | {#kb git::Pull}                       |
| {#action git::PullRebase}                 | {#kb git::PullRebase}                 |
| {#action git::Fetch}                      | {#kb git::Fetch}                      |
| {#action git::CreatePullRequest}          | {#kb git::CreatePullRequest}          |
| {#action git::CommitSeveralRepositories}  | {#kb git::CommitSeveralRepositories}  |
| {#action git::FixConflictsWithAgent}      | {#kb git::FixConflictsWithAgent}      |
| {#action git::FixCommitWithAgent}         | {#kb git::FixCommitWithAgent}         |
| {#action git::Diff}                       | {#kb git::Diff}                       |
| {#action git::Restore}                    | {#kb git::Restore}                    |
| {#action git::RestoreFile}                | {#kb git::RestoreFile}                |
| {#action git::Branch}                     | {#kb git::Branch}                     |
| {#action git::Switch}                     | {#kb git::Switch}                     |
| {#action git::CheckoutBranch}             | {#kb git::CheckoutBranch}             |
| {#action git::SelectRepo}                 | {#kb git::SelectRepo}                 |
| {#action git::Blame}                      | {#kb git::Blame}                      |
| {#action git::StashAll}                   | {#kb git::StashAll}                   |
| {#action git::StashPop}                   | {#kb git::StashPop}                   |
| {#action git::StashApply}                 | {#kb git::StashApply}                 |
| {#action git::ViewStash}                  | {#kb git::ViewStash}                  |
| {#action editor::ToggleGitBlameInline}    | {#kb editor::ToggleGitBlameInline}    |
| {#action editor::ExpandAllDiffHunks}      | {#kb editor::ExpandAllDiffHunks}      |
| {#action editor::ToggleSelectedDiffHunks} | {#kb editor::ToggleSelectedDiffHunks} |

> Not all actions have default keybindings, but can be bound by [customizing your keymap](./key-bindings.md#user-keymaps).

## Git CLI Configuration

If you would like to also use Zode for your [git commit message editor](https://git-scm.com/book/en/v2/Customizing-Git-Git-Configuration#_core_editor) when committing from the command line you can use `zode --wait`:

```sh
git config --global core.editor "zode --wait"
```

Or add the following to your shell environment (in `~/.zshrc`, `~/.bashrc`, etc):

```sh
export GIT_EDITOR="zode --wait"
```
