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
use walkers::{HttpOptions, HttpTiles, Map, MapMemory, Tile, TileId, Tiles, lat_lon, sources::OpenStreetMap};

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
    let (mut s, mut n, mut lons) = (f64::MAX, f64::MIN, Vec::new());
    for (lat, lon) in pts {
        (s, n) = (s.min(lat), n.max(lat));
        lons.push(lon);
    }
    // The narrowest span covering every longitude starts after the widest gap
    // between them; if that gap is not the one across 180, east passes 180.
    lons.sort_by(f64::total_cmp);
    let (Some(&first), Some(&last)) = (lons.first(), lons.last()) else { return (s, f64::MAX, n, f64::MIN) };
    let (_, i) = lons.windows(2).enumerate().map(|(i, p)| (p[1] - p[0], Some(i)))
        .fold((first + 360.0 - last, None), |a, b| if b.0 > a.0 { b } else { a });
    match i {
        None => (s, first, n, last),
        Some(i) => (s, lons[i + 1], n, lons[i] + 360.0),
    }
}

/// The (lat, lon) centre of bounds, its longitude within -180..180.
pub(crate) fn center((s, w, n, e): (f64, f64, f64, f64)) -> (f64, f64) {
    let lon = (w + e) / 2.0;
    ((s + n) / 2.0, if lon > 180.0 { lon - 360.0 } else { lon })
}

/// The tiles at `zoom` covering longitudes w..e (either may lie past 180) and
/// latitudes n..s: each with its x wrapped onto the grid, and its unwrapped column.
fn tiles_in(w: f64, e: f64, n: f64, s: f64, zoom: u8) -> Vec<(TileId, i64)> {
    let count = 2f64.powi(zoom as i32);
    let col = |lon: f64| ((lon + 180.0) / 360.0 * count).floor() as i64;
    let row = |lat: f64| {
        let y = (1.0 - lat.to_radians().tan().asinh() / std::f64::consts::PI) / 2.0;
        ((y * count).floor() as i64).clamp(0, count as i64 - 1)
    };
    let (rows, cols) = (row(n)..=row(s), col(w)..=col(e));
    rows.flat_map(|y| cols.clone().map(move |c| {
        (TileId { x: c.rem_euclid(count as i64) as u32, y: y as u32, zoom }, c)
    })).collect()
}

/// (lat, lon) of the north-west corner of column `col`, row `row` at `zoom`.
fn tile_corner(col: i64, row: i64, zoom: u8) -> (f64, f64) {
    let count = 2f64.powi(zoom as i32);
    let lat = (std::f64::consts::PI * (1.0 - 2.0 * row as f64 / count)).sinh().atan().to_degrees();
    (lat, col as f64 / count * 360.0 - 180.0)
}

/// Draw the base map's tiles, repeating the world across 180 so an area
/// spanning it has map on both sides (walkers' own tiles stop at the edge).
fn draw_tiles(painter: &egui::Painter, projector: &walkers::Projector, tiles: &mut HttpTiles) {
    let rect = projector.map_rect();
    let (nw, se) = (projector.unproject(rect.left_top().to_vec2()), projector.unproject(rect.right_bottom().to_vec2()));
    let zoom = projector.zoom().round().max(0.0) as u8;
    let screen = |(lat, lon): (f64, f64)| projector.project(lat_lon(lat, lon)).to_pos2();
    for (id, col) in tiles_in(nw.x(), se.x(), nw.y(), se.y(), zoom) {
        if let Some(piece) = tiles.at(id) {
            let Tile::Raster(texture) = piece.tile;
            let r = egui::Rect::from_two_pos(screen(tile_corner(col, id.y as i64, zoom)),
                screen(tile_corner(col + 1, id.y as i64 + 1, zoom)));
            painter.image(texture.id(), r, piece.uv, Color32::WHITE);
        }
    }
}

/// `lon` moved by whole turns to lie within 180 degrees of `center`.
fn near(lon: f64, center: f64) -> f64 {
    lon + 360.0 * ((center - lon) / 360.0).round()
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
        Map::new(None, memory, lat_lon(lat, lon)).zoom_with_ctrl(false).show(ui,|ui, _, projector, _| {
            let p = |lat: f64, x: f64| -> Pos2 { projector.project(lat_lon(lat, near(x, lon))).to_pos2() };
            let painter = ui.painter();
            draw_tiles(painter, projector, tiles);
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
            let center = center((s, w, n, e));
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

    #[test]
    fn bounds_span_the_date_line() {
        // Aleutian zones either side of 180: Attu at +172..+179.8, Adak..Pribilofs at -179.2..-169.5.
        let aleutians = MapAlert { title: String::new(), label: String::new(), circles: vec![], rings: vec![
            vec![(52.5, 172.4), (53.0, 179.8), (52.5, 179.8)],
            vec![(51.5, -179.2), (57.5, -169.5), (51.5, -169.5)],
        ]};
        let b = bounds(&aleutians);
        assert_eq!(b, (51.5, 172.4, 57.5, -169.5 + 360.0), "west edge at Attu, east edge past 180");
        let (lat, lon) = center(b);
        assert!((lat - 54.5).abs() < 1e-9 && (lon - -178.55).abs() < 1e-9, "centred on the line, got {lon}");
        assert!(fit_zoom(b, (900.0, 620.0)) > 3.0, "about 18 degrees wide, not the whole world");
        assert_eq!(near(175.0, -178.55), -185.0, "far-side points move next to the centre");
        assert_eq!(near(-170.0, -178.55), -170.0);
    }

    #[test]
    fn tiles_wrap_across_the_date_line() {
        let t = |x, y| TileId { x, y, zoom: 3 };
        // Zoom 3: 8 columns of 45 degrees; 50-60N is row 2.
        assert_eq!(tiles_in(170.0, 190.0, 60.0, 50.0, 3), vec![(t(7, 2), 7), (t(0, 2), 8)], "east past 180");
        assert_eq!(tiles_in(-190.0, -170.0, 60.0, 50.0, 3), vec![(t(7, 2), -1), (t(0, 2), 0)], "west past -180");
        assert_eq!(tiles_in(-10.0, 10.0, 89.0, -89.0, 0), vec![(TileId { x: 0, y: 0, zoom: 0 }, 0)], "poles clamp");
    }
}
