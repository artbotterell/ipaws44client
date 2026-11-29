//! Getting the operator's attention: a desktop notification and a tone.

use std::time::Duration;

use rodio::Source;
use rodio::source::SineWave;

/// Show a desktop notification and, with `sound`, play the tone on its own
/// thread. False if the notification could not be shown, so the caller can
/// ask for the window's attention instead.
pub fn notify(title: &str, body: &str, sound: bool) -> bool {
    #[cfg(target_os = "macos")]
    sender_identity();
    if sound {
        std::thread::spawn(tone);
    }
    match notify_rust::Notification::new().appname("ipawsClient").summary(title).body(body).show() {
        Ok(_) => true,
        Err(e) => {
            crate::note(format!("notification not shown: {e}"));
            false
        }
    }
}

/// macOS posts a notification under an app's identity. notify-rust defaults to
/// Finder's, whose notifications may be off; use the app bundle's own when
/// running inside it, else Terminal's. macOS asks the operator once to allow it.
#[cfg(target_os = "macos")]
fn sender_identity() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let in_bundle = std::env::current_exe()
            .is_ok_and(|p| p.to_string_lossy().contains(".app/Contents/MacOS/"));
        let id = if in_bundle { "net.botterell.ipawsclient" } else { "com.apple.Terminal" };
        if let Err(e) = notify_rust::set_application(id) {
            crate::note(format!("notifications: cannot post as {id}: {e}"));
        }
    });
}

/// Three 880 Hz beeps of 150 ms with 100 ms gaps on the default output,
/// blocking until played. Errors are noted and otherwise ignored.
pub fn tone() {
    let mut sink = match rodio::DeviceSinkBuilder::open_default_sink() {
        Ok(s) => s,
        Err(e) => return crate::note(format!("no sound output: {e}")),
    };
    sink.log_on_drop(false);
    let player = rodio::Player::connect_new(sink.mixer());
    for beep in 0..3 {
        if beep > 0 {
            player.append(SineWave::new(880.0).take_duration(Duration::from_millis(100)).amplify(0.0));
        }
        player.append(SineWave::new(880.0).take_duration(Duration::from_millis(150)).amplify(0.3));
    }
    player.sleep_until_end();
}
