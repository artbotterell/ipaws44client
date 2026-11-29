//! `map`: show each printed alert's area on OpenStreetMap in a window of its
//! own. The area is the alert's own polygons and circles; an area with
//! neither is drawn from the county and zone outlines the server returns for
//! its SAME and UGC geocodes. The MQTT feed runs on another thread and sends
//! prepared alerts here; closing a window only closes that window.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Color32, Pos2, Shape, Stroke, ViewportBuilder, ViewportCommand, ViewportId};
use serde_json::Value;
use walkers::{HttpOptions, HttpTiles, Map, MapMemory, Tiles, lat_lon, sources::OpenStreetMap};

use crate::filter::{arr, latlon, strings};

const SIZE: [f32; 2] = [900.0, 700.0];
const RED: Color32 = Color32::from_rgb(204, 0, 0);

/// An alert ready to draw: outlines as rings of (lat, lon), circles as
/// (lat, lon, radius km).
pub struct MapAlert {
    pub(crate) title: String,
    pub(crate) label: String,
    pub(crate) rings: Vec<Vec<(f64, f64)>>,
    pub(crate) circles: Vec<(f64, f64, f64)>,
}

/// Rings and circles of the alert's own geometry, and the geocodes of areas
/// that have none.
fn shapes(alert: &Value) -> (Vec<Vec<(f64, f64)>>, Vec<(f64, f64, f64)>, Vec<String>) {
    let (mut rings, mut circles, mut codes) = (Vec::new(), Vec::new(), Vec::new());
    for area in arr(&alert["info"]).iter().flat_map(|i| arr(&i["area"])) {
        let (polygons, circs) = (strings(&area["polygon"]), strings(&area["circle"]));
        for p in &polygons {
            let ring: Option<Vec<(f64, f64)>> = p.split_whitespace().map(latlon).collect();
            if let Some(ring) = ring.filter(|r| r.len() >= 3) {
                rings.push(ring);
            }
        }
        for c in &circs {
            let mut it = c.split_whitespace();
            if let (Some((lat, lon)), Some(Ok(r))) = (it.next().and_then(latlon), it.next().map(str::parse)) {
                circles.push((lat, lon, r));
            }
        }
        if polygons.is_empty() && circs.is_empty() {
            for g in arr(&area["geocode"]) {
                let name = g["valueName"].as_str().unwrap_or("").trim();
                if name.eq_ignore_ascii_case("SAME") || name.eq_ignore_ascii_case("UGC") {
                    if let Some(v) = g["value"].as_str().map(str::trim) {
                        if !v.is_empty() && v.bytes().all(|b| b.is_ascii_alphanumeric()) && !codes.iter().any(|c| c == v) {
                            codes.push(v.to_string());
                        }
                    }
                }
            }
        }
    }
    (rings, circles, codes)
}

/// Every ring of a GeoJSON FeatureCollection of (Multi)Polygons, as (lat, lon).
fn geojson_rings(v: &Value) -> Vec<Vec<(f64, f64)>> {
    let pt = |p: &Value| Some((p[1].as_f64()?, p[0].as_f64()?));
    let ring = |r: &Value| arr(r).iter().map(pt).collect::<Option<Vec<_>>>();
    let mut out = Vec::new();
    for f in arr(&v["features"]) {
        let g = &f["geometry"];
        let polys: Vec<&Value> = match g["type"].as_str() {
            Some("Polygon") => vec![&g["coordinates"]],
            Some("MultiPolygon") => arr(&g["coordinates"]).iter().collect(),
            _ => vec![],
        };
        out.extend(polys.into_iter().flat_map(arr).filter_map(ring).filter(|r| r.len() >= 3));
    }
    out
}

/// The alert's drawable area, fetching outlines from the server for areas
/// that have only geocodes.
pub fn prepare(alert: &Value, base: &str) -> Result<MapAlert, String> {
    let (mut rings, circles, codes) = shapes(alert);
    if !codes.is_empty() {
        let (status, body) = crate::http_get(&format!("{base}/v1/outlines/{}", codes.join(",")))?;
        if status != 200 {
            return Err(format!("outlines returned HTTP {status}: {}", body.trim()));
        }
        let v: Value = serde_json::from_str(&body).map_err(|e| format!("outlines: {e}"))?;
        rings.extend(geojson_rings(&v));
    }
    if rings.is_empty() && circles.is_empty() {
        return Err("the alert has no area that can be drawn".into());
    }
    let info = &alert["info"][0];
    let text = |v: &Value| v.as_str().unwrap_or("").trim().to_string();
    let title = [text(&info["headline"]), text(&info["event"])].into_iter().find(|s| !s.is_empty())
        .unwrap_or_else(|| "IPAWS alert".into());
    let areas: Vec<String> = arr(&alert["info"]).iter().flat_map(|i| arr(&i["area"]))
        .map(|a| text(&a["areaDesc"])).filter(|s| !s.is_empty()).collect();
    let label = format!("{}\n{}", areas.join("; "), text(&alert["sent"]));
    Ok(MapAlert { title, label, rings, circles })
}

/// (south, west, north, east) of everything drawn; a circle counts as its
/// bounding square.
pub(crate) fn bounds(a: &MapAlert) -> (f64, f64, f64, f64) {
    let pts = a.rings.iter().flatten().copied().chain(a.circles.iter().flat_map(|&(lat, lon, km)| {
        let (dlat, dlon) = (km / 111.0, km / (111.0 * lat.to_radians().cos().max(0.01)));
        [(lat - dlat, lon - dlon), (lat + dlat, lon + dlon)]
    }));
    pts.fold((f64::MAX, f64::MAX, f64::MIN, f64::MIN), |b, (lat, lon)| {
        (b.0.min(lat), b.1.min(lon), b.2.max(lat), b.3.max(lon))
    })
}

/// Web Mercator zoom at which the bounds fill about 80% of a w x h window of
/// 256-point tiles, capped at 16.
pub(crate) fn fit_zoom((s, w, n, e): (f64, f64, f64, f64), (width, height): (f64, f64)) -> f64 {
    let y = |lat: f64| (1.0 - lat.to_radians().tan().asinh() / std::f64::consts::PI) / 2.0;
    let (fx, fy) = (((e - w) / 360.0).max(1e-9), (y(s) - y(n)).max(1e-9));
    (0.8 * width / (256.0 * fx)).log2().min((0.8 * height / (256.0 * fy)).log2()).clamp(1.0, 16.0)
}

struct Window {
    alert: MapAlert,
    center: (f64, f64),
    memory: Mutex<MapMemory>,
    closed: AtomicBool,
}

impl Window {
    /// Draw this window's map; on close, flag it and wake the root to drop it.
    fn ui(&self, ui: &mut egui::Ui) {
        if ui.input(|i| i.viewport().close_requested()) {
            self.closed.store(true, Ordering::Relaxed);
            ui.ctx().request_repaint_of(ViewportId::ROOT);
        }
        egui::Panel::top("label").show(ui, |ui| {
            ui.strong(&self.alert.title);
            ui.label(&self.alert.label);
        });
        let mut memory = self.memory.lock().unwrap();
        draw(ui, &self.alert, &mut memory, self.center);
    }
}

/// The alert's area over OpenStreetMap tiles, filling `ui`: outlines and
/// circles in red, with the tile attribution.
pub fn draw(ui: &mut egui::Ui, alert: &MapAlert, memory: &mut MapMemory, (lat, lon): (f64, f64)) {
    TILES.with_borrow_mut(|tiles| {
        let tiles = tiles.get_or_insert_with(|| HttpTiles::with_options(OpenStreetMap, http_options(), ui.ctx().clone()));
        Map::new(Some(tiles), memory, lat_lon(lat, lon)).zoom_with_ctrl(false).show(ui,|ui, _, projector, _| {
            let p = |lat: f64, lon: f64| -> Pos2 { projector.project(lat_lon(lat, lon)).to_pos2() };
            let painter = ui.painter();
            for ring in &alert.rings {
                let pts: Vec<Pos2> = ring.iter().map(|&(lat, lon)| p(lat, lon)).collect();
                painter.add(Shape::mesh(fill(&pts, RED.gamma_multiply(0.10))));
                painter.add(Shape::closed_line(pts, Stroke::new(2.0, RED)));
            }
            for &(lat, lon, km) in &alert.circles {
                let r = (km * 1000.0) as f32 * projector.scale_pixel_per_meter(lat_lon(lat, lon));
                painter.circle(p(lat, lon), r, RED.gamma_multiply(0.10), Stroke::new(2.0, RED));
            }
            let rect = ui.max_rect();
            painter.text(rect.right_bottom() + egui::vec2(-6.0, -4.0), egui::Align2::RIGHT_BOTTOM,
                "© OpenStreetMap contributors", egui::FontId::proportional(12.0), Color32::BLACK);
        });
        // A finished download wakes only the root, so poll while tiles load.
        if tiles.stats().in_progress > 0 {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
        }
    });
}

/// A mesh filling the ring (which may be concave) with `color`.
fn fill(ring: &[Pos2], color: Color32) -> egui::Mesh {
    let mut m = egui::Mesh::default();
    for &p in ring {
        m.colored_vertex(p, color);
    }
    earcut::Earcut::new().earcut(ring.iter().map(|p| [p.x, p.y]), &[] as &[u32], &mut m.indices);
    m
}

thread_local! {
    // One tile cache for all windows. HttpTiles is not Send, and eframe runs
    // every viewport's ui on the main thread.
    static TILES: std::cell::RefCell<Option<HttpTiles>> = const { std::cell::RefCell::new(None) };
}

fn http_options() -> HttpOptions {
    HttpOptions {
        cache: Some(std::env::temp_dir().join("ipawsClient-tiles")),
        user_agent: concat!("ipawsClient/", env!("CARGO_PKG_VERSION"), " (+https://github.com/artbotterell/ipaws44client)")
            .parse().ok(),
        ..Default::default()
    }
}

/// The root window is only a host: eframe shows it after its first frame,
/// so it is hidden again, and it runs a pass (RequestPaintWhileHidden) only
/// when an alert arrives or a window closes. Sending that on every call keeps
/// the app repainting continuously. Alert windows are deferred viewports,
/// which repaint on their own.
pub struct App {
    rx: Receiver<MapAlert>,
    windows: Vec<(ViewportId, Arc<Window>)>,
    next: u64,
    passes: u8,
}

impl App {
    pub fn new(rx: Receiver<MapAlert>) -> Self {
        App { rx, windows: Vec::new(), next: 0, passes: 0 }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let mut changed = false;
        for alert in self.rx.try_iter() {
            let (s, w, n, e) = bounds(&alert);
            let mut memory = MapMemory::default();
            let _ = memory.set_zoom(fit_zoom((s, w, n, e), (SIZE[0] as f64, SIZE[1] as f64 - 80.0)));
            self.next += 1;
            let center = ((s + n) / 2.0, (w + e) / 2.0);
            let win = Window { alert, center, memory: Mutex::new(memory), closed: AtomicBool::new(false) };
            self.windows.push((ViewportId::from_hash_of(("alert", self.next)), Arc::new(win)));
            changed = true;
        }
        changed |= self.windows.iter().any(|(_, w)| w.closed.load(Ordering::Relaxed));
        if changed {
            ctx.send_viewport_cmd(ViewportCommand::RequestPaintWhileHidden);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        if self.passes < 3 {
            // eframe shows the root after its first frame; pass again to hide it.
            self.passes += 1;
            ctx.request_repaint();
        }
        self.windows.retain(|(_, w)| !w.closed.load(Ordering::Relaxed));
        for (id, win) in &self.windows {
            let builder = ViewportBuilder::default().with_title(&win.alert.title).with_inner_size(SIZE);
            let win = win.clone();
            ctx.show_viewport_deferred(*id, builder, move |ui, _| win.ui(ui));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn geometry_and_fallback_codes() {
        let alert = json!({"identifier": "x", "info": [{"headline": "Flood Warning", "area": [
            {"areaDesc": "A", "polygon": ["37.0,-122.0 37.5,-122.0 37.5,-121.5 37.0,-122.0"],
             "geocode": [{"valueName": "SAME", "value": "006085"}]},
            {"areaDesc": "B", "circle": ["38.0,-121.0 10"]},
            {"areaDesc": "C", "geocode": [{"valueName": "SAME", "value": "006081"},
                {"valueName": "UGC", "value": "CAZ512"}, {"valueName": "UGC", "value": "CAZ512"},
                {"valueName": "FIPS6", "value": "006001"}, {"valueName": "UGC", "value": "CA/Z1"}]},
        ]}]});
        let (rings, circles, codes) = shapes(&alert);
        assert_eq!(rings, [vec![(37.0, -122.0), (37.5, -122.0), (37.5, -121.5), (37.0, -122.0)]]);
        assert_eq!(circles, [(38.0, -121.0, 10.0)]);
        assert_eq!(codes, ["006081", "CAZ512"], "only areas without geometry; SAME and UGC; deduped; URL-safe");
    }

    #[test]
    fn outlines_from_geojson() {
        let v = json!({"type": "FeatureCollection", "features": [
            {"geometry": {"type": "MultiPolygon", "coordinates": [[[[-122.0, 37.0], [-121.0, 37.0], [-121.0, 38.0]]],
                                                                  [[[1.0, 2.0], [3.0, 2.0], [3.0, 4.0]]]]}},
            {"geometry": {"type": "Polygon", "coordinates": [[[5.0, 6.0], [7.0, 6.0], [7.0, 8.0]]]}}]});
        let rings = geojson_rings(&v);
        assert_eq!(rings.len(), 3);
        assert_eq!(rings[0][0], (37.0, -122.0), "[lon, lat] becomes (lat, lon)");
    }

    #[test]
    fn fill_covers_concave_ring() {
        // A U of area 5 starting at a tip (a convex fan from there overfills),
        // closed by repeating the first point as CAP does.
        let u = [(0., 2.), (0., 0.), (3., 0.), (3., 2.), (2., 2.), (2., 1.), (1., 1.), (1., 2.), (0., 2.)]
            .map(|(x, y)| Pos2::new(x, y));
        let m = fill(&u, RED);
        let area: f32 = m.indices.chunks(3).map(|t| {
            let [a, b, c] = [0, 1, 2].map(|i| m.vertices[t[i] as usize].pos);
            ((b - a).x * (c - a).y - (b - a).y * (c - a).x).abs() / 2.0
        }).sum();
        assert!((area - 5.0).abs() < 1e-4, "filled area {area}");
    }

    #[test]
    fn zoom_fits_bounds() {
        let a = |rings, circles| MapAlert { title: String::new(), label: String::new(), rings, circles };
        let county = a(vec![vec![(37.0, -122.0), (37.5, -121.5), (37.0, -121.5)]], vec![]);
        let b = bounds(&county);
        assert_eq!(b, (37.0, -122.0, 37.5, -121.5));
        let z = fit_zoom(b, (900.0, 620.0));
        assert!((10.0..11.0).contains(&z), "half a degree at 37N fits at zoom 10.x, got {z}");
        let state = a(vec![vec![(32.0, -124.0), (42.0, -114.0), (32.0, -114.0)]], vec![]);
        assert!(fit_zoom(bounds(&state), (900.0, 620.0)) < 6.0);
        let dot = a(vec![], vec![(40.0, -100.0, 0.001)]);
        assert_eq!(fit_zoom(bounds(&dot), (900.0, 620.0)), 16.0, "capped");
    }
}
