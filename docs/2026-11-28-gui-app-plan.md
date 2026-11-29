# Alert Watcher Window (`ipawsClient gui`) — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `ipawsClient gui` opens one window listing the IPAWS alerts in effect for the operator's squares, maps and shows the selected one, notifies with a tone for each new or updated alert that matters, and keeps the list across restarts.

**Architecture:** A pure `store` module owns the list rules (quiet, expiry, Update/Cancel, unread) and persistence. `run_feed` gains a GUI sink: instead of printing, it sends `FeedEvent`s (alert, connected, down) to the window and takes new square filters back. A `gui` module draws the window with eframe/walkers, reusing `map.rs`'s geometry and drawing; an `alerting` module shows the notification, plays a synthesized tone, and falls back to window attention.

**Tech Stack:** Rust 2024, eframe 0.37, walkers 0.66, rumqttc 0.25, ureq 3, serde_json, notify-rust 4.19, rodio 0.23.

**Spec:** `docs/2026-11-28-gui-app-design.md`

## Global Constraints

- One binary, `ipawsClient`; `gui` is a new bare word, like `xml`/`map`. Without it, behavior is exactly v0.6.0's.
- Version 0.7.0.
- Quiet SAME event codes: `RWT`, `RMT`, `DMO`, `NPT`. Quiet CAP status: anything other than `Actual`. `ADR` and alerts with no SAME event code notify. Severity is not used.
- Every matching Alert or Update notifies unless quiet; Cancels never notify.
- Feed down 120 s → notification (with tone); reconnect after that notification → notification without tone, giving the downtime.
- Unread: notifying alerts only; cleared on selection; count in the window title as `IPAWS alerts (N unread)`; saved.
- Expired alerts leave the list on their own.
- State files live beside `seen.txt` (`seen::default_path()`'s directory).
- No continuous repainting: idle CPU must stay near v0.6.0's map windows (~1–2% on the dev Mac). Never send `RequestPaintWhileHidden`; schedule repaints with `request_repaint_after`.
- Releases stay unsigned. Linux builds stay glibc on ubuntu-22.04 runners.

## Builder calls already made (from the design's "left to the builder")

- `expires`: the latest `expires` across the alert's `<info>` blocks; none → `sent` + 24 h; neither parseable → received time + 24 h.
- Shapes are prepared when an alert is selected (background thread, `map::prepare`), cached in memory, not saved.
- Squares are typed in one text field in the window's top bar and applied with a button; they are saved to `gui.json`. With no squares saved, the window asks for them and the feed passes nothing.
- The tone is synthesized (no sound file): three 880 Hz beeps of 150 ms with 100 ms gaps.
- The unread count appears in the window title only; no per-platform icon badges.
- `gui` honors `--server`.
- Text pane fields, in order: headline (or event), `areaDesc`, `sent` and `expires`, `senderName`, `description`, `instruction`.

## Review Focus

1. Malformed or missing `expires`/`sent`, and offsets other than the sender's (`Z`, `+01:00`, `-08:00`) — the alert must still be listed and must expire at the right instant (Task 1 tests).
2. A corrupt or truncated `alerts.json` — start with an empty list, never crash, and overwrite it on the next change (Task 1 test).
3. An Update or Cancel referencing an alert not in the list — the Update is added and notifies; the Cancel changes nothing (Task 1 tests).
4. The server unreachable or a bad square while applying squares — keep the previous squares and filter, show the error on the status line (Task 4 manual check).
5. The feed never connecting at startup — the 120 s down notification still fires, measured from launch (Task 2 test of the down-timer logic).

---

### Task 1: `store` — the list rules and persistence

**Files:**
- Create: `src/store.rs`
- Modify: `src/main.rs` (`mod store;`)

**Interfaces:**
- Consumes: `seen::key(&Value) -> String`, `seen::references(&Value) -> Vec<String>`.
- Produces:
  - `pub fn cap_time(s: &str) -> Option<u64>` — CAP datetime (`2026-11-26T21:46:20-08:00`, `…Z`) to Unix seconds.
  - `pub fn quiet(alert: &Value) -> bool`
  - `pub fn expires_at(alert: &Value, received: u64) -> u64`
  - `pub struct Entry { pub key: String, pub alert: Value, pub received: u64, pub expires: u64, pub quiet: bool, pub unread: bool }`
  - `pub enum Outcome { Notify, Quiet, Removed, Ignored }` — what `apply` did, for the caller to alert on.
  - `pub struct Store` with `pub fn load(path: Option<PathBuf>, now: u64) -> Store`, `pub fn apply(&mut self, alert: Value, now: u64) -> Outcome`, `pub fn expire(&mut self, now: u64) -> bool` (true if anything left), `pub fn mark_read(&mut self, key: &str)`, `pub fn unread(&self) -> usize`, `pub fn entries(&self) -> &[Entry]` (newest `received` first), `pub fn next_expiry(&self) -> Option<u64>`.
  - `pub fn state_file(name: &str) -> Option<PathBuf>` — `name` in `seen::default_path()`'s directory.

- [ ] **Step 1: Write the failing tests** in `src/store.rs` `mod tests`:
  - `cap_time_offsets`: `cap_time("2026-11-26T21:46:20-08:00") == Some(1795758380)`; `cap_time("2026-11-27T05:46:20Z")` and `cap_time("2026-11-27T06:46:20+01:00")` equal the same value; `cap_time("garbage") == None`.
  - `quiet_rules`: SAME event code `RWT`/`RMT`/`DMO`/`NPT` → quiet; `ADR` → not quiet; no eventCode → not quiet; status `Test` with event code `TOR` → quiet.
  - `expiry_rules`: two infos with expires `…T10:00:00Z` and `…T12:00:00Z` → the later; no expires, `sent` present → `sent + 86400`; neither → `received + 86400`.
  - `apply_rules` (build alerts with `serde_json::json!`): a new matching Alert → `Notify`, listed, unread; the same key again → `Ignored`; an RWT Alert → `Quiet`, listed, not unread; an Update referencing a listed alert → `Notify`, replaces it (one entry, new key); an Update referencing an unknown key → `Notify`, added; a Cancel referencing a listed alert → `Removed`, gone, not itself listed; a Cancel referencing nothing listed → `Ignored`.
  - `expire_and_read`: an entry whose expires < now is dropped by `expire`; `mark_read` clears unread and `unread()` counts down.
  - `persists_and_survives_corruption`: `apply` then `Store::load` from the same temp path restores entries with unread state; a file containing `{not json` loads as empty.
- [ ] **Step 2: Run** `cargo test store::` — Expected: FAIL (module empty).
- [ ] **Step 3: Implement** the interfaces above. `cap_time` inverts the civil-date algorithm already used by `main.rs`'s `utc()` (days-from-civil), applying the `±HH:MM` offset; no new date crate. Persistence: the whole list as one JSON array, written (temp file + rename) on every change; unknown or broken file → empty.
- [ ] **Step 4: Run** `cargo test` — Expected: all pass, including the 14 existing tests.
- [ ] **Step 5: Commit** — `git commit -m "store: alert list rules and persistence for gui"`

### Task 2: Feed events and the `gui` argument

**Files:**
- Modify: `src/main.rs`

**Interfaces:**
- Consumes: `filter::Square`, `seen::Seen`, existing `run_feed`.
- Produces:
  - `Args.gui: bool`, set by bare word `gui`/`--gui` (any case, any position).
  - `pub enum FeedEvent { Alert(Value), Connected, Down }` — `Down` sent once per outage, at the first error after a connection or at startup.
  - `pub struct GuiSink { pub tx: Sender<FeedEvent>, pub ctx: eframe::egui::Context, pub filters: Receiver<Vec<filter::Square>> }`
  - `run_feed(args, base, host, filtering, sink)` where `sink` is `enum Sink { Print(Maps), Gui(GuiSink) }`. In `Gui` mode nothing goes to stdout; matching alerts (same match + seen logic as today) are sent as `FeedEvent::Alert`, each send followed by `ctx.request_repaint()`; before each event, any new `Vec<Square>` on `filters` replaces the squares (an empty vec or none yet received passes nothing — the CLI's pass-all applies to the CLI only).
  - `pub fn lookup_squares(base: &str, codes: &[String]) -> Result<Vec<filter::Square>, String>` — the existing per-square decode + `/v1/squares` lookup, moved out of `main()` and reused by both modes.
  - `pub struct Downtime { since: Option<Instant>, warned: bool }` with `fn down(&mut self, now: Instant)`, `fn up(&mut self) -> Option<Duration>` (returns the outage length only if `warned`), `fn due(&mut self, now: Instant) -> bool` (true once, at 120 s down).

- [ ] **Step 1: Write the failing tests** in `main.rs` `mod tests`: `arguments` gains `gui`/`--gui`/`GUI` → `gui == true` and `squares` unaffected; `downtime_rules`: `down` at t, `due` false at t+119 s, true at t+120 s, false again at t+121 s; `up` after that returns `Some(≥120 s)`; `up` after a 30 s outage returns `None`.
- [ ] **Step 2: Run** `cargo test` — Expected: FAIL (missing field/type).
- [ ] **Step 3: Implement** the interfaces; CLI paths call `lookup_squares` and `Sink::Print` and behave as before. `main()` with `args.gui` calls `gui::run(args, base, host)` (Task 4) — until then, a stub that returns.
- [ ] **Step 4: Run** `cargo test` and `cargo build --release`, then the CLI smoke check: `./target/release/ipawsClient CM87vh` prints its `watching` line as in v0.6.0. Expected: pass, same output.
- [ ] **Step 5: Commit** — `git commit -m "client: feed events and gui argument"`

### Task 3: `alerting` — notification, tone, attention

**Files:**
- Create: `src/alerting.rs`
- Modify: `Cargo.toml` (`notify-rust = "4.19"`, `rodio = "0.23"`; on Windows also `windows-sys` with the `Win32_System_Console` feature, for Task 5), `.github/workflows/release.yml` (Linux: `sudo apt-get update && sudo apt-get install -y libasound2-dev` before `cargo test`)

**Interfaces:**
- Produces: `pub fn notify(title: &str, body: &str, sound: bool) -> bool` — shows the desktop notification and, if `sound`, plays the tone on its own thread; returns false if the notification could not be shown (the caller then sends `ViewportCommand::RequestUserAttention(UserAttentionType::Critical)`). `pub fn tone()` — the three-beep tone, blocking, on the default output; errors are logged with `note()` and ignored.

- [ ] **Step 1: Build check** — `cargo build` with the new dependencies on this Mac. Expected: builds.
- [ ] **Step 2: Implement** `notify` and `tone` (rodio's sine source for the beeps; no sound file).
- [ ] **Step 3: Manual check** — a temporary `#[test] #[ignore]` calling `notify("ipawsClient test", "tone check", true)`, run with `cargo test alerting -- --ignored`: a notification appears and three beeps play. Remove the test afterwards.
- [ ] **Step 4: Commit and CI** — `git commit -m "alerting: desktop notification and tone"`; push; `gh workflow run release.yml --ref master`. Expected: all five builds pass (proves ALSA and notify-rust build everywhere).

### Task 4: `gui` — the watcher window

**Files:**
- Create: `src/gui.rs`
- Modify: `src/map.rs` (make `MapAlert`'s fields `pub(crate)`; move the drawing in `Window::ui` into `pub fn draw(ui: &mut egui::Ui, alert: &MapAlert, memory: &mut MapMemory, center: (f64, f64))` used by both the map windows and the watcher; export `bounds` and `fit_zoom` as `pub(crate)`), `src/main.rs` (`mod gui;`, replace the Task 2 stub)

**Interfaces:**
- Consumes: Task 1 `Store`/`Outcome`/`state_file`; Task 2 `FeedEvent`, `GuiSink`, `Sink::Gui`, `lookup_squares`, `Downtime`; Task 3 `notify`; `map::prepare`, `map::draw`.
- Produces: `pub fn run(args: Args, base: String, host: String)` — runs eframe with a visible root window titled `IPAWS alerts`, starts `run_feed` on a thread with `Sink::Gui`, and returns when the window is closed.

Behavior (layout A from the design, map of the selected alert only):
- Top bar: squares text field + Apply; status line (connected to HOST / down for N s / squares error).
- Left: `store.entries()`; quiet rows greyed, no bell; unread rows bold with a bell.
- Right: the selected alert's map (`map::draw`), shape prepared on a background thread at selection and cached by key; "no area to draw" text when `prepare` fails.
- Bottom: the text pane fields listed under "Builder calls".
- On `FeedEvent::Alert`: `store.apply`; on `Notify`, `alerting::notify(headline, areaDesc, true)` and attention fallback. On `Down`/`Connected`: `Downtime`; `due` → `notify("IPAWS alert feed down", "No connection for 2 minutes; alerts sent meanwhile are lost", true)`; `up` returning `Some(d)` → `notify("IPAWS alert feed back", "after N s", false)`.
- Selecting a row: `mark_read`, title `IPAWS alerts (N unread)` or `IPAWS alerts` via `ViewportCommand::Title`.
- Repaints: `request_repaint_after` for the next expiry (capped at 60 s), every 1 s only while the feed is down, and 100 ms only while tiles load (as `map.rs` does).

- [ ] **Step 1: Run** `cargo test` — Expected: existing tests still pass after the `map.rs` extraction.
- [ ] **Step 2: Implement** `gui.rs` and the wiring.
- [ ] **Step 3: Manual check against a local broker**, as for v0.6.0: run `mosquitto` on `127.0.0.1:1883`, `gridsquare --listen 127.0.0.1:8797` from ipaws_on_44, and `./target/release/ipawsClient gui --server http://127.0.0.1:8797`; enter `CN84 FN33` (the Oregon and New Hampshire samples), publish both sample XMLs to `ipaws/cap/raw`. Expected: the weekly test is listed greyed and silent; the Acworth alert notifies, beeps, is bold and unread, and the title shows `(1 unread)`; selecting each shows its map and text; quitting and relaunching restores both; stopping the broker shows "down" and, after 120 s, the down notification; restarting it gives the "back" notification without a tone; an invalid square (`ZZ99`) shows an error and keeps the old squares. Idle CPU (`top -pid`) near 1–2%.
- [ ] **Step 4: Commit** — `git commit -m "gui: alert watcher window"`

### Task 5: Launching like an app, docs, release prep

**Files:**
- Modify: `src/gui.rs` (Windows: in `run`, if this process is the only one attached to its console — `GetConsoleProcessList` returns 1 — call `FreeConsole`), `.github/workflows/release.yml`, `README.md`, `Cargo.toml` (version `0.7.0`)
- Create: `packaging/ipawsClient.desktop`, `packaging/Info.plist`

**Interfaces:**
- Release archives gain: macOS `ipawsClient.app` (`Contents/Info.plist`, `Contents/MacOS/ipawsClient` binary, `Contents/MacOS/launch` script running `"$(dirname "$0")/ipawsClient" gui`, `CFBundleExecutable` = `launch`, `CFBundleIdentifier` = `net.botterell.ipawsclient`); Linux `ipawsClient.desktop` (`Exec=ipawsClient gui`, `Terminal=false`). Windows uses the same `.exe`; the README says to make a shortcut with target `ipawsClient.exe gui`.

- [ ] **Step 1: Implement** the packaging files and the workflow's Package step changes; README: a `gui` section (what it shows, notifications, unread, the down notice, where state is saved, how to launch on each platform) and the usage line.
- [ ] **Step 2: Local check** — build the `.app` by hand from the workflow's commands, open it from Finder. Expected: the watcher window opens with no terminal.
- [ ] **Step 3: Commit, push, CI** — `git commit -m "release: version 0.7.0 (gui watcher window)"`; push; `gh workflow run release.yml --ref master`. Expected: all five builds pass and each archive contains its launcher. Tagging `v0.7.0` is left to the operator.
