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
    let viewport = ViewportBuilder::default().with_title(TITLE).with_inner_size([1100.0, 760.0]);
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

    /// Notify off the UI thread (showing one can take a second or two); if
    /// the notification cannot be shown, ask for the window's attention.
    fn notify(&self, title: String, body: String, sound: bool) {
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            if !crate::alerting::notify(&title, &body, sound) {
                ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(UserAttentionType::Critical));
            }
        });
    }

    fn select(&mut self, key: String) {
        self.store.mark_read(&key);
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
                    if self.store.apply(alert.clone(), t) == Outcome::Notify {
                        let (title, body) = summary(&alert);
                        self.notify(title, body, true);
                    }
                }
                FeedEvent::Connected => {
                    self.connected = true;
                    if let Some(d) = self.downtime.up(Instant::now()) {
                        self.notify("IPAWS alert feed back".into(), format!("after {} s", d.as_secs()), false);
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
                        "No connection for 2 minutes; alerts sent meanwhile are lost".into(), true);
        }
        if self.store.expire(t) {
            let keys: Vec<&str> = self.store.entries().iter().map(|e| e.key.as_str()).collect();
            if self.selected.as_deref().is_some_and(|k| !keys.contains(&k)) {
                self.selected = None;
            }
        }
        if let Some((codes, rx)) = &self.lookup {
            if let Ok(result) = rx.try_recv() {
                match result {
                    Ok(squares) => {
                        let _ = self.filters.send(squares);
                        save_squares(codes);
                        self.squares = Some(codes.clone());
                        self.squares_error = None;
                    }
                    Err(e) => self.squares_error = Some(e),
                }
                self.lookup = None;
            }
        }
        let done: Vec<(String, Result<MapAlert, String>)> = self.drawing.iter()
            .filter_map(|(k, rx)| rx.try_recv().ok().map(|r| (k.clone(), r)))
            .collect();
        for (key, result) in done {
            self.drawing.remove(&key);
            let drawn = result.map(|alert| {
                let (s, w, n, e) = map::bounds(&alert);
                let mut memory = MapMemory::default();
                let _ = memory.set_zoom(map::fit_zoom((s, w, n, e), MAP_SIZE));
                Drawn { alert, memory, center: ((s + n) / 2.0, (w + e) / 2.0) }
            });
            self.drawn.insert(key, drawn);
        }
        let unread = self.store.unread();
        let title = if unread == 0 { TITLE.to_string() } else { format!("{TITLE} ({unread} unread)") };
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

fn text_pane(ui: &mut egui::Ui, alert: &Value) {
    let info = &alert["info"][0];
    let text = |v: &Value| v.as_str().unwrap_or("").trim().to_string();
    let (title, area) = summary(alert);
    ui.heading(title);
    ui.label(area);
    ui.weak(format!("Sent {} · expires {}", text(&alert["sent"]), text(&info["expires"])));
    for field in ["senderName", "description", "instruction"] {
        let t = text(&info[field]);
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
