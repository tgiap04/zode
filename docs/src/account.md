# Your Zode Account

Signing in is **optional**. Zode is fully usable signed out, and while you are
signed out it makes no network requests at all — not at startup, not on a
timer, not to check anything. Everything below happens only because you asked
for it.

## Signing in

Click the person icon at the bottom of the left rail. Zode shows an eight
character code and offers to open your browser with it already filled in;
approve there and the editor picks up the session within a few seconds.

If there is no browser to open — a remote or SSH session, for example — the
window also prints the address and the code so you can enter them from another
machine. That is why Zode uses this flow rather than a redirect: it is the only
one that works in both places.

Your session is stored in the operating system's keychain (Keychain Access on
macOS, libsecret on Linux, Credential Manager on Windows) and survives a
restart.

## Syncing your settings

**Account → Sync Settings…** in the rail menu. Three things can travel:

|              | What moves                                                            |
| ------------ | --------------------------------------------------------------------- |
| Settings     | your whole `settings.json`, comments and formatting included          |
| Key bindings | your whole `keymap.json`                                              |
| Extensions   | the list of installed extension IDs — never the extensions themselves |

Nothing syncs automatically. There is no background reconciliation and no sync
at startup; every transfer is one button press, and you are shown exactly what
would change before anything is written.

### Your recovery key

Your settings are encrypted **on your machine**, before they leave it. The
server stores ciphertext and has no key — it cannot read your settings, and
neither can anyone who obtains its database.

That is possible only because you hold the key. The first time you sync, Zode
generates a recovery key and shows it to you once:

```
ZODE-XXXXX-XXXXX-XXXXX-XXXXX-XXXXX-XXXXX-XXXXX-XXXXX-XXXXX-XXXXX-XXX
```

**Write it down.** If you lose it, your synced data is unrecoverable. Not
difficult to recover — unrecoverable. There is no support request that undoes
it, because there is nothing on our side to undo it with. That is what
end-to-end encryption means, and it is the reason `settings.json` can be synced
at all: that file can hold `language_models.*.api_key`, `terminal.env`, and
`remote_env`.

You can see it again at any time from **Account → Show Recovery Key**.

On a second machine, sign in and choose **Account → Enter Recovery Key…**.

### When both sides have changed

Pulling never overwrites your file silently. Zode shows the difference and
three choices: **Keep This Machine's Copy**, **Take the Server's Copy**, or
**Cancel**.
Whichever you pick, the file being replaced is copied to `settings_backup.json`
(or `keymap_backup.json`) first.

If two machines push at once, the second one is refused rather than allowed to
destroy the first one's work — you get the same diff and the same choice.

### Extensions are listed, never installed

Pulling the extension list shows you what is installed elsewhere and missing
here. It does not install anything. Installing is a separate button you press
after reading the list; a sync payload that could install code would be a
supply-chain problem with your own account as the key.

## Managing your machines

**Account → Account on the Web** opens the list of editors signed in to your
account, where you can rename or sign out any of them.

Pointing the editor at a different backend with `ZODE_API_URL` moves this link
with it. If the browser app is not simply the API host without its `api.`
prefix, set `ZODE_WEB_URL` as well.

Signing a device out ends its session. It does **not** change your recovery
key, so a machine you no longer control can still read synced data it had
already downloaded. To cut that off, use **Account → Rotate Recovery Key…**,
which replaces the key and re-encrypts everything stored under it. Every other
machine will then ask for the new key.

"Everything" includes the two keys sealed under your recovery key: the `.env`
sync key (`env-key`) and your team sharing key (`sharing-key`). They are
re-sealed as they are, never replaced, so your `.env` files and every team you
belong to stay readable with the new recovery key. Each item is rewritten only
if nobody else changed it since it was read.

The order is chosen so nothing can be stranded:

- Both keys, old and new, are kept in your keychain before anything is
  rewritten, and the old one is forgotten only once everything is under the
  new one.
- The two key slots go first, together. If either cannot be rewritten (the
  network drops, another machine writes at the same moment, or the service
  refuses it), the one already rewritten is put back under the old key and
  this machine keeps using the old key.
- Only once both key slots are under the new key does it become this
  machine's recovery key. Your settings, keymap and extension list follow.

If it stops partway, the window says what is left, and shows the new recovery
key to write down if it is already in use. Choosing **Rotate Recovery Key…**
again continues with that same new key rather than making a third, and
finishes the job.

## Your plan

Sync, `.env` sync, remote control and [share links](./sharing-links.md) run on
Zode's hosted service, and how much of it an account can use depends on its plan.

|                         | Free    | Pro      | Pro Plus | Team     |
| ----------------------- | ------- | -------- | -------- | -------- |
| Synced devices          | 2       | no limit | no limit | no limit |
| `.env` sync             | no      | yes      | yes      | yes      |
| Remote control, per day | 5 GiB   | no limit | no limit | no limit |
| Live share links        | 5       | 100      | 1,000    | 1,000    |
| Longest life of a link  | 30 days | 90 days  | no end   | no end   |
| Largest link            | 1 MiB   | 5 MiB    | 25 MiB   | 25 MiB   |
| Password on a link      | no      | no       | yes      | yes      |
| Links for chosen people | no      | yes      | yes      | yes      |
| Links for teams         | no      | no       | no       | yes      |
| Shared team files       | no      | no       | no       | yes      |

The account menu names the plan — for example _Plan: Free · 2 of 2 synced
devices_ or _Plan: Pro Plus (renews 3 Dec)_ — with **Upgrade…** or
**Manage Plan…** beside it. A tag in the status bar says the same in short:
`FREE`, `PRO`, `PRO+`, `TEAM` or `LIFETIME`. These open the website in your
browser. Paying happens there, through Polar; the editor never sees a card or a
payment.

Where the website offers a free trial, it is for a first subscription to Pro or
Pro Plus, once per account. Cancel before it ends and nothing is charged.

The lifetime plan is no longer sold. An account that bought it keeps what Pro
Plus covers for as long as Zode runs the hosted services, and the editor names
it _Plan: Pro Plus (lifetime)_. It does not include a team.

The editor reads the plan from `api.zodekit.com` at six moments only: when
you sign in, once when the editor starts with a saved sign-in, when you open the
account menu or a sync window (or make a share link before the plan is known), right after you
make or delete a link, right after a request your plan refused, and when sharing
with your team finds that you are no longer in it. Never on a timer, and never on a machine that has not signed in. The answer
holds the tier, its limits and your team's name, and it is kept in memory only.
Nothing about how you use the editor is sent to get it.

When the plan does not cover something, the window says what happened and what
to do instead of failing with a code:

- **A third device on Free** does not sync, and the window says so. Revoke a
  device on the web, or upgrade.
- **`.env` sync on Free** uploads nothing. Files already stored stay readable
  and removable.
- **Remote control** on Free pauses after 5 GiB through the relay in a day. It
  resets at 00:00 UTC; paid plans have no daily limit.
- **Push notifications** from remote control are on every plan, Free included.
- **A share link** past a limit of the plan is not created. Links you already
  have keep working. After Pro Plus or Team ends, those longer than your plan
  allows end [90 days later](./sharing-links.md).
- **Shared team files** are read-only once the team's plan ends. A member past
  the seats the team pays for is told to ask the owner to add one.

Nothing in the editor is switched off because of the plan. The server decides,
so a plan you changed a minute ago takes effect at once.

## What is never sent

- Telemetry. The account crates cannot even reach the telemetry code — it is
  enforced against the dependency graph in CI, not left to review.
- Anything at all while you are signed out.
- Anything you have not pressed a button to send.
