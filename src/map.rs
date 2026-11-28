//! `map`: draw an alert's area on an OpenStreetMap page (Leaflet) and open it
//! in the default browser, one page per alert. The area is the alert's own
//! polygons and circles; an area with neither is drawn from the county and
//! zone outlines the server returns for its SAME and UGC geocodes.

use std::path::PathBuf;

use serde_json::{json, Value};

use crate::filter::{arr, latlon, strings};

/// GeoJSON polygon features, circles as (lat, lon, radius km), and the
/// geocodes of areas that have no geometry of their own.
fn shapes(alert: &Value) -> (Vec<Value>, Vec<(f64, f64, f64)>, Vec<String>) {
    let (mut features, mut circles, mut codes) = (Vec::new(), Vec::new(), Vec::new());
    for area in arr(&alert["info"]).iter().flat_map(|i| arr(&i["area"])) {
        let (polygons, circs) = (strings(&area["polygon"]), strings(&area["circle"]));
        for p in &polygons {
            let ring: Option<Vec<[f64; 2]>> =
                p.split_whitespace().map(|pt| latlon(pt).map(|(lat, lon)| [lon, lat])).collect();
            if let Some(ring) = ring.filter(|r| r.len() >= 3) {
                features.push(json!({"type": "Feature", "properties": {},
                    "geometry": {"type": "Polygon", "coordinates": [ring]}}));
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
    (features, circles, codes)
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn page(alert: &Value, features: &[Value], circles: &[(f64, f64, f64)]) -> String {
    let info = &alert["info"][0];
    let text = |v: &Value| v.as_str().unwrap_or("").trim().to_string();
    let title = [text(&info["headline"]), text(&info["event"])].into_iter().find(|s| !s.is_empty())
        .unwrap_or_else(|| "IPAWS alert".into());
    let areas: Vec<String> = arr(&alert["info"]).iter().flat_map(|i| arr(&i["area"]))
        .map(|a| text(&a["areaDesc"])).filter(|s| !s.is_empty()).collect();
    let data = json!({
        "features": features,
        "circles": circles.iter().map(|&(lat, lon, r)| [lat, lon, r]).collect::<Vec<_>>(),
        "label": format!("{title}\n{}\n{}", areas.join("; "), text(&alert["sent"])),
    });
    // "</" inside a <script> would end it early.
    let data = data.to_string().replace("</", "<\\/");
    format!(r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title}</title>
<link rel="stylesheet" href="https://unpkg.com/leaflet@1.9.4/dist/leaflet.css">
<script src="https://unpkg.com/leaflet@1.9.4/dist/leaflet.js"></script>
<style>
  html, body, #map {{ height: 100%; margin: 0; }}
  #label {{ position: absolute; z-index: 1000; top: 10px; left: 50px; right: 10px; max-width: 40rem;
           background: #fff; color: #111; padding: .5rem .75rem; border-radius: 4px;
           font: 14px/1.4 system-ui, sans-serif; white-space: pre-wrap; box-shadow: 0 1px 4px #0006; }}
</style></head>
<body><div id="map"></div><div id="label"></div>
<script>
const d = {data};
document.getElementById('label').textContent = d.label;
const map = L.map('map');
L.tileLayer('https://tile.openstreetmap.org/{{z}}/{{x}}/{{y}}.png', {{
  maxZoom: 19,
  attribution: '&copy; <a href="https://www.openstreetmap.org/copyright">OpenStreetMap</a> contributors'
}}).addTo(map);
const style = {{ color: '#c00', weight: 2, fillOpacity: 0.15 }};
const area = L.featureGroup().addTo(map);
L.geoJSON({{ type: 'FeatureCollection', features: d.features }}, {{ style }}).addTo(area);
d.circles.forEach(c => L.circle([c[0], c[1]], {{ ...style, radius: c[2] * 1000 }}).addTo(area));
map.fitBounds(area.getBounds(), {{ padding: [30, 30] }});
</script></body></html>
"#, title = html_escape(&title))
}

fn open(path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    let mut cmd = std::process::Command::new("open");
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", ""]);
        c
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let mut cmd = std::process::Command::new("xdg-open");
    cmd.arg(path).spawn().map(|_| ())
}

/// Write the alert's map page and open it; the page's path.
pub fn show(alert: &Value, base: &str) -> Result<PathBuf, String> {
    let (mut features, circles, codes) = shapes(alert);
    if !codes.is_empty() {
        let url = format!("{base}/v1/outlines/{}", codes.join(","));
        let (status, body) = crate::http_get(&url)?;
        if status != 200 {
            return Err(format!("outlines returned HTTP {status}: {}", body.trim()));
        }
        let v: Value = serde_json::from_str(&body).map_err(|e| format!("outlines: {e}"))?;
        features.extend(arr(&v["features"]).iter().cloned());
    }
    if features.is_empty() && circles.is_empty() {
        return Err("the alert has no area that can be drawn".into());
    }
    let id: String = alert["identifier"].as_str().unwrap_or("alert").chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' { c } else { '_' }).take(100).collect();
    let dir = std::env::temp_dir().join("ipawsClient-maps");
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(format!("{id}.html"));
    std::fs::write(&path, page(alert, &features, &circles)).map_err(|e| format!("{}: {e}", path.display()))?;
    open(&path).map_err(|e| format!("opening {}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn geometry_and_fallback_codes() {
        let alert = json!({"identifier": "x", "info": [{"headline": "Flood <Warning>", "area": [
            {"areaDesc": "A", "polygon": ["37.0,-122.0 37.5,-122.0 37.5,-121.5 37.0,-122.0"],
             "geocode": [{"valueName": "SAME", "value": "006085"}]},
            {"areaDesc": "B", "circle": ["38.0,-121.0 10"]},
            {"areaDesc": "C", "geocode": [{"valueName": "SAME", "value": "006081"},
                {"valueName": "UGC", "value": "CAZ512"}, {"valueName": "UGC", "value": "CAZ512"},
                {"valueName": "FIPS6", "value": "006001"}, {"valueName": "UGC", "value": "CA/Z1"}]},
        ]}]});
        let (features, circles, codes) = shapes(&alert);
        assert_eq!(features.len(), 1);
        assert_eq!(features[0]["geometry"]["coordinates"][0][0], json!([-122.0, 37.0]), "[lon, lat]");
        assert_eq!(circles, [(38.0, -121.0, 10.0)]);
        assert_eq!(codes, ["006081", "CAZ512"], "only areas without geometry; SAME and UGC; deduped; URL-safe");

        let html = page(&alert, &features, &circles);
        assert!(html.contains("<title>Flood &lt;Warning&gt;</title>"));
        assert!(html.contains(".textContent = d.label"), "alert text is shown as text, never parsed as HTML");
        assert!(html.contains(r#""circles":[[38.0,-121.0,10.0]]"#));
    }

    #[test]
    fn script_cannot_be_closed_by_alert_text() {
        let alert = json!({"info": [{"headline": "</script><b>x", "area": [{"circle": ["1,1 1"]}]}]});
        let (f, c, _) = shapes(&alert);
        let html = page(&alert, &f, &c);
        assert_eq!(html.matches("</script>").count(), 2, "only the page's own two");
    }
}
