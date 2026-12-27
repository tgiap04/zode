---
title: Jira and Linear
description: Read, change and create Jira and Linear issues in an Issues tab that talks to the tracker straight from your machine.
---

# Jira and Linear

The Issues tab shows issues from Jira and Linear. You can read them, comment, change their status and assignee, edit them and create new ones. It talks to Jira or Linear straight from your computer with your own account; nothing goes through a zodekit server.

## Opening the tab

Run `issue trackers: open issues` from the command palette. The tab opens in the middle of the window like a file. Once a tracker is connected, the rail beside the project list has a button for it too.

The tab is never restored when Zode starts, and nothing is sent to Jira or Linear until you open it. It does not refresh by itself: press **Refresh** (on the list) or **Reload** (on an issue) to read again.

## Connecting

The first time, the tab shows a form. Choose the kind of tracker, give the connection a name, and fill in:

| Kind                          | You need                                                                |
| ----------------------------- | ----------------------------------------------------------------------- |
| **Jira Cloud**                | The site, such as `acme.atlassian.net`, your email and an API token.    |
| **Jira Server / Data Center** | The address of your Jira and a personal access token from your profile. |
| **Linear**                    | A personal API key, created under **Security & access** in Linear.      |

For Jira Cloud, create a token **without scopes**: a scoped token does not work here.

**Connect** reads your account with what you entered and shows whose it is. Nothing is saved when that fails. You can keep several connections and switch between them with the menu at the top; **Add Connection** adds another.

The address must use `https`. Plain `http` is accepted only for a server on this computer (`localhost`).

## Where the secret is kept

The token or key is kept in your system's keychain, tied to the address you saved it for. It is sent only to that address: a redirect to another one is refused. It is not written to settings or logs.

Development builds of Zode are the exception: they keep it as plain text in the `development_credentials` file of the config folder, and the form says so.

The names, addresses, emails and account names of your connections, without any secret, are kept in Zode's local database.

**Disconnect** deletes the saved secret and the connection. It does not revoke the token or key; do that in Jira or Linear to end its access for good.

## Finding issues

- **Lists**: Assigned to Me, Reported by Me, and Recently Updated, which covers the last 30 days.
- **Filter**: pick a Jira project or a Linear team.
- **Search**: type words and press Enter.
- **JQL** (Jira only): turn on **JQL** to send what you typed as a query, exactly as written. The project filter does not apply to it.
- **Load More** fetches the next page.

Each row shows the key, title, status, priority, assignee and when the issue last changed. Click one to open it in its own tab.

## Reading an issue

An issue's tab shows its description and comments, status, assignee, priority, labels, parent and child issues, and **Open in Browser**.

On Jira Server and Data Center, only sub-tasks count as parent and child: the link between an epic and its issues is not shown.

Jira formatting is converted to Markdown. What has no Markdown equivalent is shown as its text, or named as unsupported content; attachments are shown by name. Images are not loaded, only `http` and `https` links open, and Zode asks first when a link's text names a different site from the one it leads to.

## Working on an issue

**New Worktree** on an issue's tab opens the form for a [worktree](./git.md) of the repository in use, with a branch name made from the issue's key and title. Choose an agent there and the issue's text is put at its input, for you to read over and send. The issue is then shown on the worktree's card.

A pull request opened from that worktree refers to the issue by its key, such as `Refs ABC-12`; merging it does not change the issue's status by itself.

## Changing issues

Every change comes from a button you press.

- **Comment** in Markdown. On Jira Server and Data Center, comments and descriptions are written in Jira's own markup and sent as typed.
- **Status**: the menu offers the changes the tracker allows from the current status. A change that asks for more fields opens the issue in your browser.
- **Assignee**: assign to yourself, search for a person, or unassign.
- **Title and description**: edit and **Save**. If someone else changed the text since you started, nothing is saved. When a Jira description uses formatting Zode cannot keep, editing it is not offered; use the browser.
- **New Issue**: choose a project or team (and, for Jira, a type), then enter a title and a description. A project that requires other fields refuses the issue; create it in Jira instead.

If the answer to a change is lost, for example when the connection drops, Zode says it **may have been applied** and does not send it again. Check the issue before you retry. What you typed stays where it is.

When the tracker limits how often you can ask, the message says when to try again.
