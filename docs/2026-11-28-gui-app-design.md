# Alert watcher window (`ipawsClient gui`)

Date: 2026-11-28. Status: design, approved.

## Intent

An operator wants to keep a window open all day that shows the IPAWS alerts in
effect for their grid squares, and to be told, even while working in another
application, when a new one arrives. Today `ipawsClient` is a terminal program:
it prints matching alerts as JSON or XML, and since v0.6.0 its `map` option
opens one map window per alert. Nothing keeps a list, nothing survives a
restart, and nothing gets the operator's attention.

## Goals

- One window: a list of the alerts in effect for the configured squares, the
  selected alert's area on a map, and the selected alert's full text.
- A desktop notification and an audible tone for each new alert that matters.
- Alerts survive a restart: on launch, the list shows those still in effect from
  the last session.
- Linux (x86-64 and ARM64), macOS (Apple Silicon and Intel) and Windows, the
  five targets the client already releases.
- Opens like an application (Dock, Start menu, desktop launcher), not only from
  a terminal.

## Non-goals

- Alerts issued while the app was closed. The broker does not retain messages;
  filling that gap needs the relay to keep recent alerts, which is server work
  and out of scope.
- Changing the existing command-line behavior. `ipawsClient` without `gui`
  works exactly as in v0.6.0, including its `map` windows.
- Code signing or notarization. Releases stay unsigned, as now.
- Clicking a notification to focus the app or select the alert (welcome if
  nearly free on a platform, not required).

## Anti-goals (failure even if it works)

- A real alert arriving without a notification and tone. Missing one is worse
  than an extra one.
- Tests ringing the bell. Required Weekly Tests arrive weekly in many counties;
  in the Nov 21-28 sample, 48 of 176 alerts were `RWT`.
- High idle CPU. v0.6.0's development found that sending
  `ViewportCommand::RequestPaintWhileHidden` every pass made eframe repaint at
  ~60 fps (42% CPU); the shipped map windows idle near 1-2%. The watcher window
  must also idle without continuous repainting.
- The GUI stalling the feed, or the feed stalling the GUI.

## Constraints

- Rust, in this repository and this binary (`ipawsClient`), version 0.7.0.
- Reuse what exists: `filter::Square` and `Square::matches` for matching,
  `seen::key` and `seen::references` for CAP keys, `seen::default_path`'s state
  directory, `map::prepare` / `shapes` / `geojson_rings` / `bounds` /
  `fit_zoom` for geometry, the server's `/v1/squares/{code}` and
  `/v1/outlines/{codes}`, and eframe 0.37 + walkers 0.66 (OpenStreetMap tiles
  fetched by the client with its own User-Agent and disk cache).
- The MQTT feed is not retained; alerts are only seen while connected.
- Linux release builds are glibc (Ubuntu 22.04 runners) since v0.6.0.

## Approaches considered

1. **A `gui` mode in the existing program** (chosen). `ipawsClient gui` opens
   the watcher window. Everything it needs (feed, filter, outlines, map drawing,
   eframe/walkers) is already in this binary; one program, one release. Cost:
   the command-line tool carries the GUI code, but it already links the
   windowing libraries since v0.6.0.
2. A second program in the same repository sharing a library crate. Cleaner
   separation, but requires restructuring into a workspace and doubles the
   release artifacts, for little gain once the CLI already links the GUI stack.
3. A separate repository using the client as a library. Most separation, two
   release processes and versions to keep in step.

Sound, two options considered: (a) the notification's own sound, no extra
dependency, but it is the system's default chime and some Linux notification
daemons play nothing; (b) the app plays its own tone with `rodio` 0.23
(chosen): consistent and audible on every platform, at the cost of the ALSA
library on Linux (`libasound2-dev` to build, `libasound` at run time, present
on desktop Linux).

## Decided

### Window (layout A, map shows only the selected alert)

```
┌ IPAWS alerts — CM87 CM88 CM97 CM98 ─────────────────┐
│ 🔔 Tornado Warning      │                           │
│    Sonoma · 14:02       │   map: the selected       │
│ 🔔 Local Area Emergency │   alert's area only,      │
│    Santa Clara · 11:15  │   zoomed to fit           │
│    Required Weekly Test │                           │
│    Marin · 10:13 (grey) │                           │
├─────────────────────────┴───────────────────────────┤
│ Tornado Warning — Sonoma County                     │
│ Take shelter now in a basement or interior room…    │
└─────────────────────────────────────────────────────┘
```

- Left: the list of alerts in effect, newest first. Each row shows the headline
  (or event), area description and time. Quiet alerts (below) are greyed and
  carry no bell mark.
- Right: a map of the selected alert's area only, drawn as v0.6.0's map windows
  draw it (polygons and circles from the alert; server outlines when the area
  has only geocodes), zoomed to fit.
- Bottom: the selected alert's full text.

### Which alerts notify

A matching Alert or Update notifies, with a desktop notification and the tone,
unless it is quiet. Every Update notifies, including one that refers to an
alert already in the list (an issuer may escalate by Update, e.g. adding an
evacuation order), and one whose referenced alert is not in the list. Cancels
never notify.

Quiet, shown in the list greyed without a bell and never notifying:

- SAME event code `RWT`, `RMT`, `DMO` or `NPT` (tests and demonstrations). The
  quiet codes are one list in the code.
- CAP `status` other than `Actual` (`Exercise`, `System`, `Test`, `Draft`).
  *(My call after the builder check: the operator's rule is that tests do not
  ring, and status is the other field that marks one.)*

`ADR` (administrative message) notifies. Alerts with no SAME event code notify
(30 of 176 in the sample had none). Severity is not used: 20 of the 48 `RWT`
alerts in the sample were marked `Extreme`.

If a platform does not show the notification (an unsigned macOS bundle, a Linux
session without a notification daemon), the tone still plays and the window
requests the operator's attention (Dock bounce, taskbar flash; eframe's
`ViewportCommand::RequestUserAttention`). Signing stays a non-goal. *(My call
after the builder check.)*

### Unread alerts

Each notifying alert stays marked unread until the operator selects it in the
list. The window title shows the unread count, e.g. `IPAWS alerts (2 unread)`,
and the app icon shows it where the platform supports a badge or count.
Unread state is saved with the alerts, so it survives a restart. Quiet alerts
are never unread.

### Connection state

The window shows the feed's state on a status line: connected, or down and for
how long. If the feed stays down for 2 minutes, a notification says so (alerts
sent meanwhile are lost); when it reconnects after that, a quiet notification
(no tone) says how long it was down. Drops shorter than 2 minutes show only on
the status line; the operator's recorded outages lasted 35 s or less.

### Lifetime of an alert in the list

- Kept until its `expires` time passes, then removed from the list on its own,
  while the app is running and at launch.
- An Update replaces the alert(s) it references (`<references>`).
- A Cancel removes the alert(s) it references and is not itself listed.
- *(Proposal, not objected to.)*

### Persistence

Every alert in the list is saved in the per-user state directory the client
already uses (`seen::default_path()`'s directory), so that on launch the list
shows the alerts still in effect from the last session.

### Squares

Entered in the app and saved between sessions. *(Proposal, not objected to.)*
The command line's squares are not used by `gui`.

### Platforms and launching

- Notifications: `notify-rust` 4.19 (macOS `mac-notification-sys`, Windows
  `tauri-winrt-notification`, Linux `zbus`).
- Tone: `rodio` 0.23. Linux CI installs `libasound2-dev`.
- Launching without a terminal: a macOS app bundle that runs `ipawsClient gui`;
  on Windows no console window in `gui` mode; a `.desktop` file for Linux.
  All shipped in the existing release archives.

## Left to the builder

- How squares are entered and edited in the window, and how a change takes
  effect (redo the `/v1/squares` lookups; restart or reconfigure the feed).
- The on-disk format and file name of the saved alerts, and when it is written.
- What "the selected alert's full text" includes and how it is laid out (CAP
  `headline`, `event`, `areaDesc`, `sent`, `expires`, `senderName`,
  `description`, `instruction` are the obvious fields).
- When an alert has several `<info>` blocks, which `expires` governs.
- What happens to an alert with no `expires`.
- Where outline fetching happens (at receipt, or on selection) and whether
  prepared shapes are stored with the alert.
- The tone itself (a synthesized tone avoids shipping and licensing a sound
  file) and its volume.
- The app bundle, Windows console handling and `.desktop` file mechanics, and
  their release-workflow changes.
- Whether `gui` honors `--server` (useful for testing against a local broker).
- Tests: at least the list rules (expiry, Update, Cancel, quiet codes and
  status, which events notify, unread state) as unit tests, in the style of
  the existing ones.
- How the app icon shows the unread count on each platform, where it can.
