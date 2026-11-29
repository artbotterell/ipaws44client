//! `ipawsClient gui`: one window watching the alerts in effect for the
//! operator's squares. The list is on the left, the selected alert's area on
//! the right, and its text below. New alerts notify with a tone, and the
//! list is saved between sessions. The MQTT feed runs on its own thread and
//! sends `FeedEvent`s here; new squares go back to it.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::{self, Color32, RichText, UserAttentionType, ViewportBuilder, ViewportCommand};
use serde_json::{Value, json};
use walkers::MapMemory;

use crate::map::{self, MapAlert};
use crate::store::{Outcome, Store, state_file};
use crate::{Args, Downtime, FeedEvent, GuiSink, Sink, filter, lookup_squares, run_feed, seen};

const TITLE: &str = "IPAWS alerts";
const WINDOW_TITLE: &str = concat!("IPAWS_on_44 (", env!("CARGO_PKG_VERSION"), ")");
const MAP_SIZE: (f64, f64) = (700.0, 450.0);

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Open the watcher window; returns when it is closed.
pub fn run(args: Args, base: String, host: String) {
    // Windows: started from a shortcut, the program owns a console window of
    // its own; drop it. From a terminal, others share the console; keep it.
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
        let mut ids = [0u32; 2];
        if GetConsoleProcessList(ids.as_mut_ptr(), 2) == 1 {
            FreeConsole();
        }
    }
    let viewport = ViewportBuilder::default().with_title(WINDOW_TITLE).with_inner_size([1100.0, 760.0]);
    let options = eframe::NativeOptions { viewport, ..Default::default() };
    let started = eframe::run_native(TITLE, options, Box::new(move |cc| {
        let (tx, rx) = channel();
        let (filters_tx, filters) = channel();
        let ctx = cc.egui_ctx.clone();
        let sink = Sink::Gui(GuiSink { tx, ctx: ctx.clone(), filters });
        let filtering = Some((Vec::new(), seen::Seen::load(seen::default_path())));
        let (feed_base, feed_host) = (base.clone(), host.clone());
        std::thread::spawn(move || run_feed(&args, &feed_base, &feed_host, filtering, sink));
        Ok(Box::new(Watcher::new(rx, filters_tx, base, host, ctx)))
    }));
    if let Err(e) = started {
        crate::fail(1, format!("cannot open the window: {e}"));
    }
}

/// Saved grids whose lookup failed before they were ever applied: until one
/// succeeds the feed passes nothing, so retry every 30 s.
struct Pending {
    codes: Vec<String>,
    next: Instant,
}

impl Pending {
    const RETRY: Duration = Duration::from_secs(30);

    /// Record a failed lookup; true the first time, to tell the operator.
    fn failed(slot: &mut Option<Pending>, codes: Vec<String>, now: Instant) -> bool {
        let first = slot.is_none();
        *slot = Some(Pending { codes, next: now + Self::RETRY });
        first
    }

    fn due(&self, now: Instant) -> bool {
        now >= self.next
    }
}

/// Drop the selection if its alert has left the list (expired, updated or cancelled).
/// Apply an arriving alert; its key if it notifies, so it can be shown.
fn arrive(store: &mut Store, alert: Value, now: u64) -> Option<String> {
    let key = crate::seen::key(&alert);
    (store.apply(alert, now) == Outcome::Notify).then_some(key)
}

/// The map's original frame for an alert: centred on its area, zoomed to fit.
fn framed(alert: &MapAlert) -> MapMemory {
    let mut memory = MapMemory::default();
    let _ = memory.set_zoom(map::fit_zoom(map::bounds(alert), MAP_SIZE));
    memory
}

fn prune_selection(selected: &mut Option<String>, store: &Store) {
    if selected.as_deref().is_some_and(|k| !store.entries().iter().any(|e| e.key == k)) {
        *selected = None;
    }
}

/// A selected alert's prepared map.
struct Drawn {
    alert: MapAlert,
    memory: MapMemory,
    center: (f64, f64),
}

struct Watcher {
    store: Store,
    feed: Receiver<FeedEvent>,
    filters: Sender<Vec<filter::Square>>,
    base: String,
    host: String,
    ctx: egui::Context,
    squares: Option<Vec<String>>, // None until grids are applied; empty = nationwide
    squares_text: String,
    lookup: Option<(Vec<String>, Receiver<Result<Vec<filter::Square>, String>>)>,
    squares_error: Option<String>,
    pending: Option<Pending>,
    connected: bool,
    downtime: Downtime,
    selected: Option<String>,
    drawn: HashMap<String, Result<Drawn, String>>,
    drawing: HashMap<String, Receiver<Result<MapAlert, String>>>,
    title: String,
}

impl Watcher {
    fn new(feed: Receiver<FeedEvent>, filters: Sender<Vec<filter::Square>>, base: String, host: String,
           ctx: egui::Context) -> Self {
        let saved = load_squares();
        let mut downtime = Downtime::default();
        downtime.down(Instant::now()); // not connected yet: a feed that never connects is an outage
        let mut w = Watcher {
            store: Store::load(state_file("alerts.json"), now()),
            feed, filters, base, host, ctx,
            squares_text: saved.as_deref().unwrap_or_default().join(" "),
            squares: None,
            lookup: None,
            squares_error: None,
            pending: None,
            connected: false,
            downtime,
            selected: None,
            drawn: HashMap::new(),
            drawing: HashMap::new(),
            title: String::new(),
        };
        if let Some(codes) = saved {
            w.apply_squares(codes);
        }
        if let Some(key) = w.store.entries().first().map(|e| e.key.clone()) {
            w.show(key); // the newest alert, still unread
        }
        w
    }

    /// Look the squares up in the background; on success they replace the
    /// feed's filter and are saved. No squares: the whole national feed.
    fn apply_squares(&mut self, codes: Vec<String>) {
        let (tx, rx) = channel();
        let (base, ctx, list) = (self.base.clone(), self.ctx.clone(), codes.clone());
        std::thread::spawn(move || {
            let _ = tx.send(lookup_squares(&base, &list).map(|(squares, _)| squares));
            ctx.request_repaint();
        });
        self.lookup = Some((codes, rx));
    }

    /// Notify off the UI thread (showing one can take a second or two). With
    /// `urgent`, also ask for the window's attention (Dock bounce, taskbar
    /// flash): macOS reports a notification as shown even when it is not
    /// displayed, so this cannot wait for a failure.
    fn notify(&self, title: String, body: String, sound: bool, urgent: bool) {
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let shown = crate::alerting::notify(&title, &body, sound);
            if urgent || !shown {
                ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(UserAttentionType::Critical));
            }
        });
    }

    fn select(&mut self, key: String) {
        self.store.mark_read(&key);
        if let Some(Ok(d)) = self.drawn.get_mut(&key) {
            d.memory = framed(&d.alert); // undo any pan or zoom
        }
        self.show(key);
    }

    /// Select the alert and start drawing its map, leaving it unread.
    fn show(&mut self, key: String) {
        if !self.drawn.contains_key(&key) && !self.drawing.contains_key(&key) {
            if let Some(e) = self.store.entries().iter().find(|e| e.key == key) {
                let (tx, rx) = channel();
                let (alert, base, ctx) = (e.alert.clone(), self.base.clone(), self.ctx.clone());
                std::thread::spawn(move || {
                    let _ = tx.send(map::prepare(&alert, &base));
                    ctx.request_repaint();
                });
                self.drawing.insert(key.clone(), rx);
            }
        }
        self.selected = Some(key);
    }
}

impl eframe::App for Watcher {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let t = now();
        let events: Vec<FeedEvent> = self.feed.try_iter().collect();
        for event in events {
            match event {
                FeedEvent::Alert(alert) => {
                    let (title, body) = summary(&alert);
                    if let Some(key) = arrive(&mut self.store, alert, t) {
                        self.notify(title, body, true, true);
                        self.show(key);
                    }
                }
                FeedEvent::Connected => {
                    self.connected = true;
                    if let Some(d) = self.downtime.up(Instant::now()) {
                        self.notify("IPAWS alert feed back".into(), format!("after {} s", d.as_secs()), false, false);
                    }
                }
                FeedEvent::Down => {
                    self.connected = false;
                    self.downtime.down(Instant::now());
                }
            }
        }
        if !self.connected && self.downtime.due(Instant::now()) {
            self.notify("IPAWS alert feed down".into(),
                        "No connection for 2 minutes; alerts sent meanwhile are lost".into(), true, true);
        }
        self.store.expire(t);
        prune_selection(&mut self.selected, &self.store);
        if let Some((codes, rx)) = &self.lookup {
            if let Ok(result) = rx.try_recv() {
                match result {
                    Ok(squares) => {
                        let _ = self.filters.send(squares);
                        save_squares(codes);
                        self.squares = Some(codes.clone());
                        self.squares_error = None;
                        self.pending = None;
                    }
                    Err(e) => {
                        if self.squares.is_none()
                            && Pending::failed(&mut self.pending, codes.clone(), Instant::now())
                        {
                            self.notify("IPAWS alerts: grids not applied".into(),
                                        format!("Watching nothing until the lookup succeeds; retrying every 30 s. {e}"),
                                        false, true);
                        }
                        self.squares_error = Some(e);
                    }
                }
                self.lookup = None;
            }
        }
        if self.lookup.is_none() {
            if let Some(codes) = self.pending.as_ref().filter(|p| p.due(Instant::now())).map(|p| p.codes.clone()) {
                self.apply_squares(codes);
            }
        }
        let done: Vec<(String, Result<MapAlert, String>)> = self.drawing.iter()
            .filter_map(|(k, rx)| rx.try_recv().ok().map(|r| (k.clone(), r)))
            .collect();
        for (key, result) in done {
            self.drawing.remove(&key);
            let drawn = result.map(|alert| {
                let (s, w, n, e) = map::bounds(&alert);
                Drawn { memory: framed(&alert), alert, center: ((s + n) / 2.0, (w + e) / 2.0) }
            });
            self.drawn.insert(key, drawn);
        }
        let unread = self.store.unread();
        let title = if unread == 0 { WINDOW_TITLE.to_string() } else { format!("{WINDOW_TITLE} ({unread} unread)") };
        if title != self.title {
            ctx.send_viewport_cmd(ViewportCommand::Title(title.clone()));
            self.title = title;
        }
        // Wake for the next expiry, and every second while down (the status
        // line counts, and the 2-minute notice must fire). No other polling.
        if let Some(next) = self.store.next_expiry() {
            ctx.request_repaint_after(Duration::from_secs(next.saturating_sub(t).clamp(1, 60)));
        }
        if !self.connected {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        if let Some(p) = &self.pending {
            ctx.request_repaint_after(p.next.saturating_duration_since(Instant::now()));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::Panel::top("bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("Grids:");
                let edit = ui.text_edit_singleline(&mut self.squares_text);
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (ui.button("Apply").clicked() || enter) && self.lookup.is_none() {
                    let codes: Vec<String> = self.squares_text.split_whitespace().map(String::from).collect();
                    self.apply_squares(codes);
                }
                if self.lookup.is_some() {
                    ui.spinner();
                }
            });
            let status = if let Some(e) = &self.squares_error {
                RichText::new(e).color(Color32::from_rgb(200, 0, 0))
            } else if self.squares.is_none() && self.lookup.is_none() {
                RichText::new("Enter the grids to watch, or leave the field empty for all alerts nationwide, then Apply.")
            } else if self.connected {
                let what = match self.squares.as_deref() {
                    Some([]) => "all alerts nationwide".to_string(),
                    Some(codes) => codes.join(" "),
                    None => "…".to_string(),
                };
                RichText::new(format!("Watching {what} · connected to {}", self.host))
            } else {
                let secs = self.downtime.since().map_or(0, |t| t.elapsed().as_secs());
                RichText::new(format!("Connecting to {} · no connection for {secs} s", self.host))
                    .color(Color32::from_rgb(200, 120, 0))
            };
            ui.label(status);
        });

        egui::Panel::bottom("text").resizable(true).default_size(200.0).show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                let entry = self.selected.as_ref().and_then(|k| self.store.entries().iter().find(|e| &e.key == k));
                match entry {
                    Some(e) => text_pane(ui, &e.alert),
                    None => {
                        ui.weak("Select an alert to see its text.");
                    }
                }
            });
        });

        let mut clicked = None;
        egui::Panel::left("list").resizable(true).default_size(360.0).show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                if self.store.entries().is_empty() {
                    ui.weak("No alerts in effect.");
                }
                for e in self.store.entries() {
                    let (title, area) = summary(&e.alert);
                    let sent = e.alert["sent"].as_str().unwrap_or("");
                    let mark = if e.quiet { "   " } else { "🔔 " };
                    let mut head = RichText::new(format!("{mark}{title}"));
                    if e.quiet {
                        head = head.weak();
                    }
                    if e.unread {
                        head = head.strong();
                    }
                    let selected = self.selected.as_deref() == Some(e.key.as_str());
                    let row = ui.selectable_label(selected, head);
                    ui.weak(format!("    {area} · {}", sent.get(5..16).unwrap_or(sent).replace('T', " ")));
                    if row.clicked() {
                        clicked = Some(e.key.clone());
                    }
                    ui.separator();
                }
            });
        });
        if let Some(key) = clicked {
            self.select(key);
        }

        egui::CentralPanel::default().show(ui, |ui| {
            let Some(key) = self.selected.clone() else {
                ui.weak("Select an alert to see its area.");
                return;
            };
            match self.drawn.get_mut(&key) {
                Some(Ok(d)) => map::draw(ui, &d.alert, &mut d.memory, d.center),
                Some(Err(e)) => {
                    ui.weak(format!("No area to draw: {e}"));
                }
                None => {
                    ui.spinner();
                }
            }
        });
    }
}

/// (headline or event, area descriptions) of an alert's first <info>.
fn summary(alert: &Value) -> (String, String) {
    let info = &alert["info"][0];
    let text = |v: &Value| v.as_str().unwrap_or("").trim().to_string();
    let title = [text(&info["headline"]), text(&info["event"])].into_iter().find(|s| !s.is_empty())
        .unwrap_or_else(|| "IPAWS alert".into());
    let areas: Vec<String> = info["area"].as_array().into_iter().flatten()
        .map(|a| text(&a["areaDesc"])).filter(|s| !s.is_empty()).collect();
    (title, areas.join("; "))
}

/// The trimmed value of the info block's first parameter named `name`, or "".
fn parameter(info: &Value, name: &str) -> String {
    info["parameter"].as_array().into_iter().flatten()
        .find(|p| p["valueName"].as_str().is_some_and(|n| n.trim().eq_ignore_ascii_case(name)))
        .and_then(|p| p["value"].as_str()).unwrap_or("").trim().to_string()
}

fn text_pane(ui: &mut egui::Ui, alert: &Value) {
    let info = &alert["info"][0];
    let text = |v: &Value| v.as_str().unwrap_or("").trim().to_string();
    let (title, area) = summary(alert);
    ui.heading(title);
    ui.label(area);
    ui.weak(format!("Sent {} · expires {}", text(&alert["sent"]), text(&info["expires"])));
    let texts = [text(&info["senderName"]), parameter(info, "CMAMtext"), text(&info["description"]), text(&info["instruction"])];
    for t in texts {
        if !t.is_empty() {
            ui.add_space(6.0);
            ui.label(t);
        }
    }
}

/// The saved grids: None if never applied, Some(empty) for nationwide.
fn load_squares() -> Option<Vec<String>> {
    state_file("gui.json")
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["squares"].as_array().cloned())
        .map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect())
}

fn save_squares(squares: &[String]) {
    let Some(path) = state_file("gui.json") else { return };
    let written = path.parent().map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|_| std::fs::write(&path, json!({"squares": squares}).to_string()));
    if let Err(e) = written {
        crate::note(format!("could not save {}: {e}", path.display()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameter_finds_cmamtext() {
        let info = json!({"parameter": [
            {"valueName": "CMAMlongtext", "value": "long"},
            {"valueName": "CMAMtext", "value": " short "},
        ]});
        assert_eq!(parameter(&info, "CMAMtext"), "short");
        assert_eq!(parameter(&json!({}), "CMAMtext"), "");
    }

    #[test]
    fn saved_grids_retry_until_applied() {
        let t = Instant::now();
        let mut p: Option<Pending> = None;
        assert!(Pending::failed(&mut p, vec!["CM87".into()], t), "first failure: tell the operator");
        assert!(!p.as_ref().unwrap().due(t + Duration::from_secs(29)));
        assert!(p.as_ref().unwrap().due(t + Duration::from_secs(30)), "retry after 30 s");
        assert!(!Pending::failed(&mut p, vec!["CM87".into()], t + Duration::from_secs(30)), "told only once");
        assert!(p.as_ref().unwrap().due(t + Duration::from_secs(60)));
    }

    #[test]
    fn framing_undoes_pan_and_zoom() {
        let alert = MapAlert { title: String::new(), label: String::new(),
                               rings: vec![vec![(37.0, -122.0), (37.5, -122.0), (37.5, -121.5)]], circles: vec![] };
        let mut memory = framed(&alert);
        let fitted = memory.zoom();
        memory.center_at(walkers::lat_lon(40.0, -100.0));
        let _ = memory.set_zoom(3.0);
        let memory = framed(&alert);
        assert_eq!(memory.detached(), None, "centred on the alert again");
        assert_eq!(memory.zoom(), fitted);
        assert_eq!(fitted, map::fit_zoom(map::bounds(&alert), MAP_SIZE));
    }

    #[test]
    fn notifying_arrival_is_shown() {
        let mut store = Store::load(None, 0);
        let alert = |id: &str, status: &str| json!({"sender": "s", "identifier": id, "msgType": "Alert",
            "status": status, "sent": "2026-11-27T05:46:20Z", "info": [{"expires": "2099-01-01T00:00:00Z"}]});
        assert_eq!(arrive(&mut store, alert("1", "Actual"), 1_795_758_380).as_deref(), Some("s,1"));
        assert_eq!(arrive(&mut store, alert("2", "Test"), 1_795_758_381), None, "quiet: not shown");
        assert_eq!(arrive(&mut store, alert("1", "Actual"), 1_795_758_382), None, "repeat: not shown");
        assert!(store.entries().iter().find(|e| e.key == "s,1").unwrap().unread, "shown, still unread");
    }

    #[test]
    fn selection_follows_the_list() {
        let mut store = Store::load(None, 0);
        let alert = json!({"sender": "s", "identifier": "1", "msgType": "Alert", "status": "Actual",
                           "sent": "2026-11-27T05:46:20Z", "info": [{"expires": "2099-01-01T00:00:00Z"}]});
        store.apply(alert, 1_795_758_380);
        let mut selected = Some("s,1".to_string());
        prune_selection(&mut selected, &store);
        assert_eq!(selected.as_deref(), Some("s,1"), "still listed");
        let cancel = json!({"sender": "s", "identifier": "2", "msgType": "Cancel", "status": "Actual",
                            "references": "s,1,2026-11-27T05:46:20Z", "info": []});
        store.apply(cancel, 1_795_758_381);
        prune_selection(&mut selected, &store);
        assert_eq!(selected, None, "cancelled: nothing selected");
    }
}
