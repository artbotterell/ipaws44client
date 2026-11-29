# ipawsClient

Command-line client for the **ipaws_on_44** alert relay on 44net (AMPRNet).
Give it one or more Maidenhead grid squares and it prints each public IPAWS
emergency alert that concerns any of them, as it arrives.

## What is IPAWS?

IPAWS (the U.S. Integrated Public Alert and Warning System, operated by the
Federal Emergency Management Agency) is the national master feed of public
warning messages from local, state, and federal agencies. It includes weather
warnings, earthquake notices, missing persons alerts, and local emergency
alerts of all kinds. IPAWS is the primary source for wireless cellphone alerts
and the Emergency Alert System on radio and television. This feed delivers
alerts authenticated by FEMA within seconds of their issuance.

The alerts follow the data structure of the "Common Alerting Protocol" (CAP) as
specified at <https://docs.oasis-open.org/emergency/cap/v1.2/CAP-v1.2-os.html>,
delivered by the relay as JSON; the original CAP XML is also available (`xml`).

The U.S. Public Broadcasting Service (PBS) publishes a realtime map of current
IPAWS alerts nationwide at <https://warn.pbs.org>.

```
ipawsClient [grid square ...] [xml|raw|--xml|--raw] [map|--map] [gui|--gui] [--server [http[s]://]HOST[:PORT]]
```

```bash
ipawsClient CM87vh
```

```bash
ipawsClient CM87 CM88 CM97 CM98
```

```bash
ipawsClient CM87vh raw
```

```bash
ipawsClient CM87 CM88 map
```

```bash
ipawsClient
```

- `[grid square ...]`: one or more, each 4 or 6 characters, e.g. `CM87` or
  `CM87vh`. An alert is printed if it concerns any of them; a repeated square is
  looked up once. Without any square, every alert received is printed,
  unfiltered (as JSON, unless `raw`/`xml` is given).
- `xml`, `raw`, `--xml`, `--raw` (any one, any position): print each alert as
  the original CAP XML, byte for byte, digital signature intact. Without it,
  alerts print as pretty-printed JSON with the signature removed.
- `map`, `--map` (any position): also open a window with a map of each printed
  alert's area, one window per alert, on OpenStreetMap. It draws the alert's
  own polygons and circles; an area with neither is drawn from the county and
  forecast-zone outlines the server returns for its geocodes. Statewide and
  nationwide alerts with no other area are not mapped. Closing a map window
  leaves the client running. Needs a desktop session (on Linux, X11 or
  Wayland).
- `gui`, `--gui`: open the watcher window instead of printing (below). Grid
  squares on the command line are not used; the window has its own.
- `--server`: defaults to `ipaws.kd6o.ampr.org`. The lookup goes to
  `https://HOST[:PORT]`, with the certificate checked, unless `http://` is
  given; the MQTT broker is always `HOST:1883`.

Map windows opened by `map`: an alert whose area is a circle, and one that
names only two counties, drawn from the server's county outlines:

<p>
<img src="docs/map-window.png" width="48%" alt="ipawsClient map window: an alert's circle drawn over OpenStreetMap">
<img src="docs/map-window-counties.png" width="48%" alt="ipawsClient map window: Marion and Polk county outlines drawn over OpenStreetMap">
</p>

The alert feed (MQTT) and the grid-square lookup answer 44net (AMPRNet)
addresses only, so the machine running the client needs a 44net connection;
from any other address the lookup returns HTTP 403 and the broker does not
answer. The service's page, <https://kd6o.ampr.org/ipaws/>, is public; it describes
the alert feed and the grid-square lookup that the client uses, for anyone
who wants to subscribe or query them directly.

## Watcher window (`gui`)

`ipawsClient gui` opens one window for watching alerts all day: the alerts in
effect for your grids on the left, newest first; the selected alert's area on
an OpenStreetMap map on the right; and its full text below.

- **Grids**: type one or more grid squares and press Apply. Leave the field
  empty and press Apply to watch every alert nationwide. The choice is saved.
- **Notifications**: each new alert or update for your grids brings a desktop
  notification and three short beeps, and stays marked unread (bold, with the
  count in the window title) until you select it. Tests and demonstrations
  (SAME event codes `RWT`, `RMT`, `DMO`, `NPT`, or a status other than
  `Actual`) are listed in grey without notifying. On macOS, allow
  notifications when asked.
- **Connection**: the line under the grids shows whether the feed is connected.
  If it stays down for 2 minutes you get a notification (alerts sent meanwhile
  are lost), and another, without beeps, when it comes back.
- **Saved between sessions**: the alerts still in effect, their unread marks
  and your grids, in the same folder as the command-line client's state
  (`~/Library/Application Support/ipawsClient` on macOS, `%LOCALAPPDATA%` on
  Windows, `~/.local/state` on Linux). Expired alerts leave the list on their
  own; a Cancel removes the alert it cancels.

To open it without a terminal: on macOS, `ipawsClient.app` from the macOS
download; on Linux, copy `ipawsClient.desktop` to `~/.local/share/applications`
(with `ipawsClient` on your `PATH`); on Windows, make a shortcut to
`ipawsClient.exe` with the target `ipawsClient.exe gui`.

## Output

Each matching alert is written to standard output followed by a line of 72
hyphens. Status and errors go to standard error, so standard output carries
only alerts:

```bash
ipawsClient CM87vh > alerts.txt
```

Each status or error line on standard error starts with a UTC timestamp. The
first line names the client's version and what it is watching; after that
the client reports each connection, and how long it was down before a
reconnection:

```
2026-10-02T06:20:02Z ipawsClient: v0.7.0 watching CM87 CM98 (9 counties across 2 squares) on ipaws.kd6o.ampr.org:1883 ipaws/cap/json
2026-10-02T06:20:02Z ipawsClient: connected to ipaws.kd6o.ampr.org:1883; subscribing to ipaws/cap/json
2026-10-02T06:23:45Z ipawsClient: connection to ipaws.kd6o.ampr.org:1883: Network timeout; retrying
2026-10-02T06:24:20Z ipawsClient: reconnected to ipaws.kd6o.ampr.org:1883 after 35 s; subscribing to ipaws/cap/json
```

Exit status: `2` for a usage error or malformed square, `1` if the startup
lookup fails. Once running, the client reconnects to the broker on its own.

## Which alerts match

With no grid squares, all of them. Otherwise, at startup the client looks up
each square's counties (FIPS codes), NWS UGC codes, and NWS partial-county
partitions. An arriving alert is kept if any of its areas matches any of the
squares, by these tests:

1. **SAME geocode** naming one of a square's counties, one of their whole
   states (`xx000`), the whole US (`000000`), or one of the partial-county
   partitions the square touches (first digit `1`-`9`). A partition code for
   another part of the county does not match. Only about 20 large or oddly
   shaped counties are partitioned.
2. **Polygon or circle** containing a square's center or any of its four
   corners.
3. **UGC geocode** in a square's UGC list (forecast zones and county-form
   codes), consulted only for an area that has no SAME codes and no geometry.

An alert whose `references` name an alert already printed within the last
seven days is printed too, so Updates and Cancels follow the alerts they
change even when they carry no area. The client remembers printed alerts in
a small file:

| OS | File |
|---|---|
| Windows | `%LOCALAPPDATA%\ipawsClient\seen.txt` |
| macOS | `~/Library/Application Support/ipawsClient/seen.txt` |
| Linux and others | `$XDG_STATE_HOME/ipawsClient/seen.txt`, or `~/.local/state/ipawsClient/seen.txt` |

With any grid square, the same alert delivered twice is printed once, and an
alert concerning more than one of the squares is printed once.

## Download

Prebuilt programs are on the
[Releases](https://github.com/artbotterell/ipaws44client/releases) page:

| File ends in | For |
|---|---|
| `x86_64-unknown-linux-gnu.tar.gz` | Linux, 64-bit Intel/AMD (glibc 2.35 or later, e.g. Ubuntu 22.04+, Debian 12+) |
| `aarch64-unknown-linux-gnu.tar.gz` | Linux, 64-bit ARM, e.g. Raspberry Pi OS 64-bit (glibc 2.35 or later) |
| `aarch64-apple-darwin.tar.gz` | macOS, Apple Silicon |
| `x86_64-apple-darwin.tar.gz` | macOS, Intel |
| `x86_64-pc-windows-msvc.zip` | Windows, 64-bit |

`SHA256SUMS` lists each file's checksum. The macOS builds are not signed:
the first time, remove the quarantine flag or allow the program in System
Settings > Privacy & Security.

```bash
xattr -d com.apple.quarantine ./ipawsClient
```

```bash
xattr -dr com.apple.quarantine ./ipawsClient.app
```

On Linux, the watcher window plays its beeps with `paplay` (PulseAudio or
PipeWire) or, failing that, `aplay` (ALSA), present on desktop installations.

## Building

Needs Rust ([rustup.rs](https://rustup.rs)).

```bash
cargo install --git https://github.com/artbotterell/ipaws44client
```

The JSON conversion comes from [jcap](https://github.com/artbotterell/jcap).

## Releasing

Releases are built by GitHub Actions
([.github/workflows/release.yml](.github/workflows/release.yml)).

1. Set the new version in `Cargo.toml`, run `cargo test` (which updates
   `Cargo.lock`), commit, and push.
2. Tag that commit with the same version and push the tag:

   ```bash
   git tag -a vX.Y.Z -m "ipawsClient X.Y.Z"
   ```

   ```bash
   git push origin vX.Y.Z
   ```

3. The workflow tests and builds the five targets listed under Download. If
   all succeed, it publishes a GitHub Release named after the tag, with the
   five archives, `SHA256SUMS`, and notes generated from the commits. If any
   build fails, nothing is published; fix it, delete the tag
   (`git push --delete origin vX.Y.Z` and `git tag -d vX.Y.Z`), and tag again.

Running the workflow by hand (Actions > release > Run workflow, or
`gh workflow run release.yml`) only builds; the archives are attached to the
run as artifacts and no release is created. The macOS builds are not signed.

## License

MIT; see [LICENSE](LICENSE).
