# Agent Finished Notifications

Zode can ask the operating system to post a real desktop notification -- the
OS's own notification UI, not an in-app toast -- when an agent finishes. This
is for the moment you have switched away to something else and want to know
without watching the tab.

This is on by default:

```json
{
  "agent_finished_notification": {
    "enabled": true,
    "quiet_period_ms": 12000,
    "finished": true,
    "needs_you": true,
    "cli_ended": true,
    "sound": "default",
    "volume": 1.0,
    "dock_badge": true
  }
}
```

The same settings are in the Settings window, on the Agents page under
**Notifications**.

## The triggers

- **The agent finishes answering.** How this is detected depends on the tab;
  see below.
- **The agent is waiting for your approval.** Only for a Claude tab whose
  session Zode is tracking -- see below.
- **The agent's CLI process exits.** Independent of the others -- covers an
  agent that crashes, is killed, or ends its session outright.

Each can fire on its own; none depends on another. Each has its own switch:
`finished`, `needs_you` and `cli_ended`. `"enabled": false` turns all three off
whatever they say.

## Claude tabs: read from the transcript

For a Claude tab whose session Zode is tracking, "finished answering" comes
from Claude's own transcript, which records when a turn ends. Zode waits three
seconds after that line before notifying, so a turn that immediately starts
again does not notify. A turn you interrupted does not notify at all.

A turn that ended while background agents it started are still pending is held
back. When their results start a follow-up turn, that turn notifies when it
ends. If nothing follows, Zode notifies late instead: after about ten minutes
with no subagent activity, or after about thirty minutes if it cannot see the
subagents at all.

`quiet_period_ms` does not apply here, and long tool calls or model waits do
not cause early notifications. The one exception is a Stop hook that runs for
more than about eight seconds on a Claude version that never writes a
turn-duration line: Zode may announce the turn before the hook finishes.

If the transcript never shows a turn mark while the CLI writes output for about
a minute, Zode stops trusting it for that tab. It may be somewhere Zode does not
look, or its format may have changed. The tab then falls back to the
[quiet period](#every-other-agent-the-quiet-period), the same as every other
agent, and the "finished answering" notification comes from that. The first
turn mark that does arrive puts the tab back on the transcript. The "session
ended" notification fires either way.

If you run `/clear`, Claude starts a new transcript. The tab follows it, so
turns keep being reported.

### Waiting for your approval

When Claude's permission dialog is on screen and the terminal has been quiet
for a few seconds, Zode posts a separate "Waiting for your approval"
notification. Zode recognises the dialog by reading the terminal, so this can
fail: a dialog it does not recognise only loses that one notification. Nothing
else is affected. The notification is not withdrawn when you answer the
dialog.

## Every other agent: the quiet period

Any other agent, a Claude tab without a tracked session, and a Claude tab whose
transcript Zode has stopped trusting (see above) use the heuristic described
here. An agent tab has an "is producing a response" edge,
and once that edge goes from true to false and stays false for
`quiet_period_ms`, a notification fires.

`quiet_period_ms` (default `12000`, floored at `2000`) exists because there is
no better signal available for these. These agents run as CLIs inside a pty,
not as something Zode speaks a structured protocol to -- there is no
protocol-level "reply finished" event to read. Whether an agent is "still
answering" is inferred from how often its terminal is being written to, and
that same signal goes quiet during a long tool call or while the agent is
waiting on a model response, not only when it is actually done.

**This means a notification can and will fire while the agent is still
working**, whenever it pauses longer than the configured quiet period -- a
slow model response, a long build, a large file read. Raising
`quiet_period_ms` trades promptness for fewer of these early notifications; it
cannot be raised away entirely, because the underlying signal does not carry
more information than this. If you are seeing notifications while an agent is
clearly still going, raise the value rather than filing it as a bug.

## Sound

`sound` takes one of three things:

- `"default"` leaves the sound to the operating system, which is what Zode did
  before this setting. On macOS that is a silent banner.
- `"none"` asks for silence.
- A path to a sound file, such as `"~/Sounds/chime.wav"`. WAV, AIFF, MP3, FLAC
  and Ogg Vorbis are played, up to 10 MB and for at most ten seconds. Zode plays
  it itself and posts the notification without the system's sound. A file that
  is missing or is not a sound falls back to `"default"`, with one warning in
  the log.

`volume` (`0.0` to `1.0`) applies to a sound file only; the operating system's
own sound cannot be adjusted from here. A file is played only when a desktop
notification is posted, and notifications arriving while one is still playing
do not start it again.

On Linux, silence depends on the notification daemon honoring the
`suppress-sound` hint.

## Dock badge

On macOS, the Dock icon shows how many agent tabs are waiting for you: those
with a permission dialog or a question on screen, and those that finished a turn
you have not looked at yet. Looking at a finished tab takes it off the count;
a question stays until it is answered.

Only a tab that reports its turns is counted, which is a tracked Claude tab or an
agent whose hooks report them. A tab on [the quiet
period](#every-other-agent-the-quiet-period) is not.

`"dock_badge": false` removes the badge, and so does `"enabled": false`. It does
not depend on the notification permission. Other platforms have no badge.

## Not suppressed while Zode is focused

Notifications post regardless of window focus, including while a Zode window
is the frontmost app. This is deliberate, not an oversight -- there is no
focus-gating setting. If you only want to be told about a finished agent
while you are elsewhere, put the window in the background yourself; Zode will
not do that judgment for you.

## What a notification carries

The title is the agent tab's own label. The body is a fixed phrase -- never
transcript content, and never anything from the conversation. Notification
history is visible on the lock screen on all three platforms, which is the
reason nothing from the conversation ever reaches the OS layer.

## Platform support

| Platform | Delivery mechanism                                                                               | Verification                                                                                                                                                                                                                                    |
| -------- | ------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| macOS    | `UNUserNotificationCenter`                                                                       | Bundle-identity, bundle-location, and permission-timing behavior measured directly against the real framework (below) via a standalone probe. **No banner has been visually confirmed by a human** -- an API-level accept is not an observation |
| Linux    | `org.freedesktop.Notifications` over the session bus (zbus), the same call under X11 and Wayland | **Compile-verified only.** Type-checked against the real crates for the Linux target and built in CI. No one has run this and watched a notification appear                                                                                     |
| Windows  | WinRT `ToastNotification`                                                                        | **Compile-verified only,** same as Linux. No toast from this feature has been observed by any person building it                                                                                                                                |

No notification from this feature has been observed by a human on any of the three platforms.

A platform with no implementation gets nothing built at all -- no timers, no
subscriptions, nothing watching agent tabs -- the same "build nothing where
the answer is no" rule [Keeping the Display
Awake](./keep-display-awake.md#platform-support) follows.

### macOS: requires a real, correctly-located app bundle

`UNUserNotificationCenter` needs a non-nil bundle identifier. A plain
`cargo run` binary has none, so on macOS this feature is silently inert
outside a bundled build -- and the check that decides this is not a defensive
nicety: calling into the notification center with no bundle identifier
crashes the process outright, in a way no exception handler on either side of
the FFI boundary can catch. Zode checks the bundle identity first,
unconditionally, before anything else touches the notification center.

A bundle also has to live somewhere the OS is willing to trust. An ad-hoc
signature is enough, but a `.app` run from a temporary directory is refused
permission outright; the identical bundle in `~/Applications` is accepted. A
locally bundled build (`script/bundle-mac`) must live in `~/Applications` or
`/Applications`, not a scratch or temp location, or notifications will be
silently denied.

The first time this feature tries to notify, macOS shows its usual
notification-permission prompt. If you dismissed it, or later want to
re-grant it, that's under **System Settings → Notifications → Zode**. The
permission request is asynchronous and is not guaranteed to resolve quickly,
so don't be surprised if the first notification after installing doesn't
appear immediately.

### Windows: requires an installed, shortcut-launched build

Toast notifications key off an AppUserModelID (AUMID), which Zode's installed
build gets from its Start Menu shortcut. An unpackaged or shortcut-less launch
has no registered AUMID, and in that case the Windows toast API returns
success while rendering nothing -- there is no error to catch. API success is
not evidence that a toast appeared.

### Turning it off

```json
{
  "agent_finished_notification": {
    "enabled": false
  }
}
```
