# Sharing Links

A share link puts a database query result in front of someone who does not have
Zode. The result is encrypted **on your machine** and uploaded; the person you
send the link to opens it in a browser. They need no account, unless you choose
who can open it. You need to be signed in to [your Zode account](./account.md)
to make one.

## Making a link

Run a query, then press the link button above the result grid (**Share Result as
Link**), or run `database: share result as link` from the command palette. You
can also right-click the selected rows and choose **Share Row as Link…** or
**Share Rows as Link…**, which shares the selected rows.

What goes into the link is what the grid shows: the current page, or only the
rows you selected. Changes you have not saved are not included. The window that
opens says how many rows there are, how large the upload is and how many links
your plan has left, and asks five things:

- **Name (optional)** — up to 100 characters, to tell your links apart later.
  Only you see it, in **My links**. It is not encrypted, unlike the result.
- **Who can open it** — anyone with the link, or only the people and teams you
  choose; see [below](#who-can-read-it).
- **Include the SQL statement** — off unless you tick it.
- **Link expires after** — 1, 7, 30 or 90 days, or **Longest**, which means as
  long as your plan allows. 30 days is preselected.
- **Password (optional)** — see below.

**Create Link** copies the link to your clipboard and shows it in the window,
with a button to copy it again and one to open it. Once you close the window,
Zode cannot show the link again.

## Who can read it

You choose one of two when you make the link:

- **Anyone with the link** — whoever has the whole link can read what you
  shared. This is preselected, except on the Team plan.
- **Only people and teams I choose** — needs Pro or above. The reader has to
  sign in to Zode first. On the Team plan this is preselected, with your own
  team already added.

Add people by email and teams by username, such as `@core-sun`, in the same box.
Several can be pasted at once. Zode looks a team up and shows its name before you
make the link. Adding a team needs the Team plan, and one link can be for up to
50 people and 10 teams.

- People sign in with exactly the address you added. Somebody without an account
  can make one for free with that address.
- Everybody with a seat in a team can open the link, including those who join
  later. Whoever leaves the team, or loses their seat, no longer can. A team
  whose plan ends keeps the links it has until they end or are deleted.
- You can always open your own links.
- Zode does not write to the people you add. Send them the link yourself.
- A chat app may open links in a browser of its own where signing in fails. The
  reader should then open the link in their usual browser.

The service stores the addresses and teams readable, because it has to check
them. Only you are shown the list.

The key that opens the content is part of the link itself, after the `#`.
Browsers do not send that part to a server, so the service stores content it
cannot read.

The same is why the full link cannot be shown to you again: we never had the
key. Keep the copy you made, and send it only to people who may see the data.
Before sharing, check the rows for passwords, tokens and personal data.

With a password, the reader needs the password as well as the link, and has to
be one of those you chose if you chose any. Send the
password another way, not beside the link. The password itself is never sent to
the service. After five wrong tries the link is locked for 15 minutes.

## What the reader sees

A page with the result as a table, the statement if you included it, when the
link expires and a button to download the rows as CSV. They can also report a
link that should not be there.

## Managing and deleting

Open **Shared Links…** in the account menu, or run `database: manage shared links`.
The list shows each link's name, date, expiry, size, view count and who can open
it, and lets you rename or delete it, or change who can open it. **My links** on the website shows the same list. Neither can
show a full link again: only the copy you made has its key.

Adding or removing somebody counts from the next time the link is opened. Removing
everybody leaves the link to you alone. Letting anyone open it erases the list,
so Zode asks first. On a plan that cannot choose people you can still remove
them, or open the link to anyone.

**Delete** ends a link at once and erases what was stored for it. It cannot be
undone. It cannot take back what somebody has already opened or downloaded, and neither can
removing them from a link.

An expired link loses its content by itself. Deleting your account deletes its links.

If Zode closes while a link is still being created, the link may exist without
you having it. Zode says so the next time it starts, so that you can delete it.

## Limits

One link holds at most 10,000 rows, on every plan. A cell longer than 64 KiB is
cut and says so, and a binary value is shown as its size only.

|                        | Free    | Pro     | Pro Plus | Team   |
| ---------------------- | ------- | ------- | -------- | ------ |
| Live links             | 5       | 100     | 1,000    | 1,000  |
| Longest life of a link | 30 days | 90 days | no end   | no end |
| Largest link           | 1 MiB   | 5 MiB   | 25 MiB   | 25 MiB |
| Password               | no      | no      | yes      | yes    |
| For chosen people      | no      | yes     | yes      | yes    |
| For teams              | no      | no      | no       | yes    |

Moving to a smaller plan ends no link at once. It limits new ones, and a link
that lasts longer than the new plan allows ends 90 days later. We email you when
that date is set and again in the last week. Go back to Pro Plus or Team before
then and your links stay as they were.
