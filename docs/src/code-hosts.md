---
title: GitLab, Bitbucket, Azure DevOps and Gitea
description: Read, review, merge and open merge requests and pull requests of GitLab, Bitbucket Cloud, Azure DevOps, Gitea and Forgejo in a Reviews tab.
---

# GitLab, Bitbucket, Azure DevOps and Gitea

The Reviews tab shows the merge requests and pull requests of GitLab, Bitbucket Cloud, Azure DevOps and Gitea (and Forgejo). You can read them with their diffs and checks, comment, approve, merge, close and open new ones. It talks to the host straight from your computer with your own account; nothing goes through a zodekit server. GitHub has [its own tab](./github.md).

## Opening the tab

Run `code hosts: open reviews` from the command palette. The tab opens in the middle of the window like a file. Once a host is connected, the rail beside the project list has a button for it too.

The tab is never restored when Zode starts, and nothing is sent to a host until you open it. It does not refresh by itself: press **Refresh** (on the list) or **Reload** (on a review) to read again.

## Connecting

The first time, the tab shows a form. Choose the kind of host, give the connection a name, and fill in:

| Kind                | Address                                                      | Token                     | What the token must be allowed to do                                     |
| ------------------- | ------------------------------------------------------------ | ------------------------- | ------------------------------------------------------------------------ |
| **GitLab**          | Your server, or empty for `gitlab.com`.                      | A personal access token.  | `api`. With `read_api` you can read but not change anything.             |
| **Bitbucket**       | None: Bitbucket Cloud only. Enter the email of your account. | An API token with scopes. | `read:user`, `read:repository`, `read:pullrequest`, `write:pullrequest`. |
| **Azure DevOps**    | Your organization, such as `dev.azure.com/acme`.             | A personal access token.  | **Code (Read & write)**.                                                 |
| **Gitea / Forgejo** | Your server, such as `codeberg.org`.                         | An access token.          | `read:user`, `write:repository`, `write:issue`.                          |

**Connect** reads your account with what you entered and shows whose it is. Nothing is saved when that fails. You can keep several connections and switch between them with the menu at the top; **Add Connection** adds another.

The address must use `https`. Plain `http` is accepted only for a server on this computer (`localhost`).

## Where the token is kept

The token is kept in your system's keychain, tied to the address you saved it for. It is sent only to that address: a redirect to another one is refused. It is not written to settings or logs.

Development builds of Zode are the exception: they keep it as plain text in the `development_credentials` file of the config folder, and the form says so.

**Disconnect** deletes the saved token and the connection. It does not revoke the token; do that on the host to end its access for good.

## Choosing a project

The tab looks at the remotes of the repositories in your workspace and offers the projects that are on the selected connection. A remote over SSH is matched by the server's name. In a fork, the project of the `upstream` remote comes first.

When a remote points at a host you have not connected, the tab offers **Connect** with its address filled in. This works for hosts that can be told by their name, such as `gitlab.com`, `bitbucket.org`, `codeberg.org` or a server with `gitlab` or `gitea` in its name. An address that is not one of the public services comes with a warning: it was written by whoever made the repository, and your token would be sent there.

You can also type another project and press Enter: `group/project` on GitLab, `workspace/repository` on Bitbucket, `project/repository` on Azure DevOps and `owner/repository` on Gitea.

## Reading and acting on a review

The list shows open, merged or closed reviews: everyone's, those you wrote, or those waiting for your review. **Load More** fetches the next page.

A review's tab shows its description and comments, state, branches, reviewers and approvals, checks or pipeline with links, and the changed files with their diffs. On Gitea and Forgejo, Zode reads up to 300 reviews, and the line comments of 30 of them; when there are more, the tab says that comments, reviewers or approvals may be missing. On Bitbucket, Gitea and Forgejo, the list of checks says when there are more checks than it shows.

- **Approve** and **Merge** apply to the commit you are looking at. When new commits have arrived since, nothing is sent: press **Reload**, read them and try again.
- **Merge** offers only the ways the project allows, and asks before it merges. **Close** asks too.
- **Comment** in Markdown.

If the answer to a change is lost, for example when the connection drops, Zode says it **may have been applied** and does not send it again. Check the review before you retry.

## Opening a new one

**New Merge Request** or **New Pull Request** opens a form for the branch that is checked out. Zode pushes the branch first when it has commits that are not pushed, and asks for a password if git does. It never pushes a repository's default branch for this. When a review is already open for the two branches, it is shown instead.

## What each host supports

|                                | GitLab                                  | Bitbucket Cloud                    | Azure DevOps                                             | Gitea / Forgejo                                                        |
| ------------------------------ | --------------------------------------- | ---------------------------------- | -------------------------------------------------------- | ---------------------------------------------------------------------- |
| List, read, comment            | Yes                                     | Yes                                | Yes                                                      | Yes                                                                    |
| Reviewers and approvals        | Yes                                     | Yes                                | Yes, as votes                                            | Yes                                                                    |
| Checks                         | Pipeline and commit statuses            | Build statuses                     | Statuses and branch policies                             | Commit statuses                                                        |
| File diffs                     | Sent by GitLab, very large ones are not | Sent by Bitbucket                  | Made by Zode from both versions when you open a file     | Sent by the server                                                     |
| Comment on a line              | Yes                                     | In the browser                     | In the browser                                           | Yes                                                                    |
| Approve and take approval back | Yes                                     | Yes                                | Yes                                                      | Yes                                                                    |
| Ways to merge                  | As the project is set, or squash        | Merge commit, squash, fast-forward | Merge commit, squash, rebase, rebase with a merge commit | Merge commit, rebase, rebase with a merge commit, squash, fast-forward |
| Open a new one from a fork     | Yes                                     | Yes                                | In the browser                                           | Yes                                                                    |

GitLab servers older than 15.7 do not list the changed files.
