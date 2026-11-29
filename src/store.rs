//! The watcher window's list of alerts in effect: which alerts are quiet,
//! when each expires, how Updates and Cancels change the list, which are
//! unread, and saving it all between sessions.

use std::path::PathBuf;

use serde_json::{Value, json};

/// SAME event codes of tests and demonstrations: listed, never notified.
const QUIET_CODES: [&str; 4] = ["RWT", "RMT", "DMO", "NPT"];
const DAY: u64 = 86_400;

/// CAP datetime ("2026-11-26T21:46:20-08:00" or "...Z") to Unix seconds.
pub fn cap_time(s: &str) -> Option<u64> {
    let s = s.trim();
    let num = |a: usize, b: usize| -> Option<i64> { s.get(a..b)?.parse().ok() };
    if s.get(4..5)? != "-" || s.get(7..8)? != "-" || s.get(10..11)? != "T" {
        return None;
    }
    let (y, m, d, hh, mm, ss) = (num(0, 4)?, num(5, 7)?, num(8, 10)?, num(11, 13)?, num(14, 16)?, num(17, 19)?);
    let offset = match s.get(19..)? {
        "Z" => 0,
        tz if tz.len() == 6 && (tz.starts_with('+') || tz.starts_with('-')) => {
            let secs = num(20, 22)? * 3600 + num(23, 25)? * 60;
            if tz.starts_with('-') { -secs } else { secs }
        }
        _ => return None,
    };
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    // Days from civil date (H. Hinnant), the inverse of main.rs's utc().
    let yy = if m <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    u64::try_from(days * 86_400 + hh * 3600 + mm * 60 + ss - offset).ok()
}

fn arr(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}

/// A test or demonstration (by SAME event code), or not an Actual message.
pub fn quiet(alert: &Value) -> bool {
    alert["status"].as_str().unwrap_or("Actual").trim() != "Actual"
        || arr(&alert["info"]).iter().flat_map(|i| arr(&i["eventCode"])).any(|c| {
            c["valueName"].as_str().is_some_and(|n| n.trim().eq_ignore_ascii_case("SAME"))
                && c["value"].as_str().is_some_and(|v| QUIET_CODES.contains(&v.trim()))
        })
}

/// The latest <expires> of the alert's <info> blocks; without one, a day
/// after <sent>, or a day after it was received.
pub fn expires_at(alert: &Value, received: u64) -> u64 {
    arr(&alert["info"]).iter().filter_map(|i| cap_time(i["expires"].as_str()?)).max()
        .or_else(|| alert["sent"].as_str().and_then(cap_time).map(|t| t + DAY))
        .unwrap_or(received + DAY)
}

/// A file beside seen.txt in the per-user state directory.
pub fn state_file(name: &str) -> Option<PathBuf> {
    Some(crate::seen::default_path()?.parent()?.join(name))
}

pub struct Entry {
    pub key: String,
    pub alert: Value,
    pub received: u64,
    pub expires: u64,
    pub quiet: bool,
    pub unread: bool,
}

impl Entry {
    fn to_json(&self) -> Value {
        json!({"key": self.key, "alert": self.alert, "received": self.received,
               "expires": self.expires, "quiet": self.quiet, "unread": self.unread})
    }

    fn from_json(v: &Value) -> Option<Entry> {
        Some(Entry {
            key: v["key"].as_str()?.to_string(),
            alert: v["alert"].clone(),
            received: v["received"].as_u64()?,
            expires: v["expires"].as_u64()?,
            quiet: v["quiet"].as_bool()?,
            unread: v["unread"].as_bool()?,
        })
    }
}

/// What apply() did, for the caller to alert on.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Notify,
    Quiet,
    Removed,
    Ignored,
}

pub struct Store {
    path: Option<PathBuf>,
    entries: Vec<Entry>, // newest received first
}

impl Store {
    /// The saved list, without what has expired; empty if missing or unreadable.
    pub fn load(path: Option<PathBuf>, now: u64) -> Store {
        let saved: Value = path.as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null);
        let mut entries: Vec<Entry> = arr(&saved).iter().filter_map(Entry::from_json).collect();
        entries.retain(|e| e.expires > now);
        entries.sort_by(|a, b| b.received.cmp(&a.received));
        Store { path, entries }
    }

    /// Add an Alert, replace what an Update references, remove what a Cancel
    /// references. Updates notify like Alerts; Cancels never do.
    pub fn apply(&mut self, alert: Value, now: u64) -> Outcome {
        let key = crate::seen::key(&alert);
        if self.entries.iter().any(|e| e.key == key) {
            return Outcome::Ignored;
        }
        let refs = crate::seen::references(&alert);
        let before = self.entries.len();
        let msg_type = alert["msgType"].as_str().unwrap_or("").trim().to_string();
        if msg_type == "Update" || msg_type == "Cancel" {
            self.entries.retain(|e| !refs.contains(&e.key));
        }
        if msg_type == "Cancel" {
            let removed = self.entries.len() < before;
            if removed {
                self.save();
            }
            return if removed { Outcome::Removed } else { Outcome::Ignored };
        }
        let expires = expires_at(&alert, now);
        if expires <= now {
            return Outcome::Ignored; // already over: neither listed nor notified
        }
        let quiet = quiet(&alert);
        self.entries.insert(0, Entry { key, alert, received: now, expires, quiet, unread: !quiet });
        self.entries.sort_by(|a, b| b.received.cmp(&a.received));
        self.save();
        if quiet { Outcome::Quiet } else { Outcome::Notify }
    }

    /// Drop expired alerts; true if any were dropped.
    pub fn expire(&mut self, now: u64) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.expires > now);
        let changed = self.entries.len() < before;
        if changed {
            self.save();
        }
        changed
    }

    pub fn mark_read(&mut self, key: &str) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.key == key && e.unread) {
            e.unread = false;
            self.save();
        }
    }

    pub fn unread(&self) -> usize {
        self.entries.iter().filter(|e| e.unread).count()
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn next_expiry(&self) -> Option<u64> {
        self.entries.iter().map(|e| e.expires).min()
    }

    /// The whole list, written to a temporary file and renamed into place.
    fn save(&self) {
        let Some(path) = &self.path else { return };
        let text = Value::Array(self.entries.iter().map(Entry::to_json).collect()).to_string();
        let tmp = path.with_extension("tmp");
        let written = path.parent().map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|_| std::fs::write(&tmp, text))
            .and_then(|_| std::fs::rename(&tmp, path));
        if let Err(e) = written {
            crate::note(format!("could not save {}: {e}", path.display()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const T: u64 = 1_795_758_380; // 2026-11-27T05:46:20Z

    fn alert(id: &str, msg_type: &str, code: Option<&str>, references: Option<&str>) -> Value {
        let mut info = json!({"event": "Test Event", "expires": "2026-11-30T00:00:00Z"});
        if let Some(c) = code {
            info["eventCode"] = json!([{"valueName": "SAME", "value": c}]);
        }
        let mut a = json!({"sender": "s@x", "identifier": id, "sent": "2026-11-27T05:46:20Z",
                           "status": "Actual", "msgType": msg_type, "info": [info]});
        if let Some(r) = references {
            a["references"] = json!(r);
        }
        a
    }

    fn temp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("ipawsClient-store-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_file(&p);
        p
    }

    #[test]
    fn cap_time_offsets() {
        assert_eq!(cap_time("2026-11-26T21:46:20-08:00"), Some(1795758380));
        assert_eq!(cap_time("2026-11-27T05:46:20Z"), Some(1795758380));
        assert_eq!(cap_time("2026-11-27T06:46:20+01:00"), Some(1795758380));
        assert_eq!(cap_time("garbage"), None);
    }

    #[test]
    fn quiet_rules() {
        for c in ["RWT", "RMT", "DMO", "NPT"] {
            assert!(quiet(&alert("a", "Alert", Some(c), None)), "{c}");
        }
        assert!(!quiet(&alert("a", "Alert", Some("ADR"), None)), "ADR notifies");
        assert!(!quiet(&alert("a", "Alert", None, None)), "no event code notifies");
        let mut test = alert("a", "Alert", Some("TOR"), None);
        test["status"] = json!("Test");
        assert!(quiet(&test), "status Test is quiet whatever the code");
    }

    #[test]
    fn expiry_rules() {
        let a = json!({"sent": "2026-11-27T05:46:20Z", "info": [
            {"expires": "2026-11-28T10:00:00Z"}, {"expires": "2026-11-28T12:00:00Z"}]});
        assert_eq!(expires_at(&a, 0), cap_time("2026-11-28T12:00:00Z").unwrap(), "latest expires");
        let a = json!({"sent": "2026-11-27T05:46:20Z", "info": [{}]});
        assert_eq!(expires_at(&a, 0), T + 86400, "sent + 24 h");
        let a = json!({"info": [{}]});
        assert_eq!(expires_at(&a, 5), 5 + 86400, "received + 24 h");
    }

    #[test]
    fn apply_rules() {
        let mut s = Store::load(None, T);
        assert_eq!(s.apply(alert("1", "Alert", Some("TOR"), None), T), Outcome::Notify);
        assert_eq!(s.entries().len(), 1);
        assert!(s.entries()[0].unread);
        assert_eq!(s.apply(alert("1", "Alert", Some("TOR"), None), T), Outcome::Ignored, "same key");

        assert_eq!(s.apply(alert("2", "Alert", Some("RWT"), None), T + 1), Outcome::Quiet);
        let rwt = s.entries().iter().find(|e| e.key == "s@x,2").unwrap();
        assert!(rwt.quiet && !rwt.unread);

        let up = alert("3", "Update", Some("TOR"), Some("s@x,1,2026-11-27T05:46:20Z"));
        assert_eq!(s.apply(up, T + 2), Outcome::Notify, "updates notify");
        let keys: Vec<&str> = s.entries().iter().map(|e| e.key.as_str()).collect();
        assert_eq!(keys, ["s@x,3", "s@x,2"], "update replaced 1; newest first");

        let orphan = alert("4", "Update", Some("TOR"), Some("s@x,99,2026-11-27T05:46:20Z"));
        assert_eq!(s.apply(orphan, T + 3), Outcome::Notify, "update of an unknown alert is added");
        assert_eq!(s.entries().len(), 3);

        let cancel = alert("5", "Cancel", Some("TOR"), Some("s@x,3,2026-11-27T05:46:20Z"));
        assert_eq!(s.apply(cancel, T + 4), Outcome::Removed);
        assert!(s.entries().iter().all(|e| e.key != "s@x,3" && e.key != "s@x,5"));

        let mut stale = alert("7", "Alert", Some("TOR"), None);
        stale["info"][0]["expires"] = json!("2026-11-27T05:00:00Z");
        assert_eq!(s.apply(stale, T + 5), Outcome::Ignored, "already expired: not listed or notified");

        let stray = alert("6", "Cancel", Some("TOR"), Some("s@x,77,2026-11-27T05:46:20Z"));
        assert_eq!(s.apply(stray, T + 5), Outcome::Ignored);
        assert_eq!(s.entries().len(), 2);
    }

    #[test]
    fn expire_and_read() {
        let mut s = Store::load(None, T);
        let mut short = alert("1", "Alert", Some("TOR"), None);
        short["info"][0]["expires"] = json!("2026-11-27T06:00:00Z");
        s.apply(short, T);
        s.apply(alert("2", "Alert", Some("TOR"), None), T);
        assert_eq!(s.unread(), 2);
        assert_eq!(s.next_expiry(), cap_time("2026-11-27T06:00:00Z"));
        assert!(s.expire(T + 3600), "one removed");
        assert_eq!(s.entries().len(), 1);
        assert!(!s.expire(T + 3600), "nothing more to remove");
        s.mark_read("s@x,2");
        assert_eq!(s.unread(), 0);
    }

    #[test]
    fn persists_and_survives_corruption() {
        let p = temp("alerts.json");
        let mut s = Store::load(Some(p.clone()), T);
        s.apply(alert("1", "Alert", Some("TOR"), None), T);
        s.apply(alert("2", "Alert", Some("RWT"), None), T);
        let back = Store::load(Some(p.clone()), T);
        assert_eq!(back.entries().len(), 2);
        assert_eq!(back.unread(), 1);
        assert!(back.entries().iter().any(|e| e.key == "s@x,2" && e.quiet));

        std::fs::write(&p, "{not json").unwrap();
        assert!(Store::load(Some(p.clone()), T).entries().is_empty());
        let _ = std::fs::remove_file(&p);
    }
}
