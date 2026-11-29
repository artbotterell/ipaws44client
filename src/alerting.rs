//! Getting the operator's attention: a desktop notification and a tone.

#[cfg(not(target_os = "linux"))]
use std::time::Duration;

#[cfg(not(target_os = "linux"))]
use rodio::{Source, source::SineWave};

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

#[cfg_attr(not(target_os = "linux"), allow(dead_code))] // played this way on Linux only
/// The tone as a 16-bit mono WAV: three 880 Hz beeps of 150 ms with 100 ms gaps.
pub fn tone_wav() -> Vec<u8> {
    const RATE: u32 = 22_050;
    let mut pcm: Vec<i16> = Vec::new();
    for beep in 0..3 {
        if beep > 0 {
            pcm.extend(std::iter::repeat_n(0, RATE as usize / 10));
        }
        let n = RATE as usize * 150 / 1000;
        pcm.extend((0..n).map(|i| {
            let t = i as f32 / RATE as f32;
            (0.3 * 32767.0 * (2.0 * std::f32::consts::PI * 880.0 * t).sin()) as i16
        }));
    }
    let data = (pcm.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + data as usize);
    for chunk in [&b"RIFF"[..], &(36 + data).to_le_bytes(), b"WAVEfmt ", &16u32.to_le_bytes(),
                  &1u16.to_le_bytes(), &1u16.to_le_bytes(), &RATE.to_le_bytes(), &(RATE * 2).to_le_bytes(),
                  &2u16.to_le_bytes(), &16u16.to_le_bytes(), b"data", &data.to_le_bytes()] {
        wav.extend_from_slice(chunk);
    }
    pcm.iter().for_each(|s| wav.extend_from_slice(&s.to_le_bytes()));
    wav
}

/// Linux: play the tone with paplay (PulseAudio/PipeWire), else aplay (ALSA),
/// so the program itself does not link the ALSA library and the plain CLI
/// runs on machines without it. Blocking; errors are noted.
#[cfg(target_os = "linux")]
pub fn tone() {
    let path = std::env::temp_dir().join("ipawsClient-tone.wav");
    if let Err(e) = std::fs::write(&path, tone_wav()) {
        return crate::note(format!("no tone: {e}"));
    }
    let play = |cmd: &str, args: &[&str]| {
        std::process::Command::new(cmd).args(args).arg(&path).status().is_ok_and(|s| s.success())
    };
    if !play("paplay", &[]) && !play("aplay", &["-q"]) {
        crate::note("no tone: neither paplay nor aplay could play it");
    }
}

/// Three 880 Hz beeps of 150 ms with 100 ms gaps on the default output,
/// blocking until played. Errors are noted and otherwise ignored.
#[cfg(not(target_os = "linux"))]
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

#[cfg(test)]
mod tests {
    #[test]
    fn tone_wav_is_three_beeps() {
        let wav = super::tone_wav();
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        let rate = u32::from_le_bytes(wav[24..28].try_into().unwrap()) as usize;
        let data = u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize;
        assert_eq!(data, 2 * (3 * (rate * 150 / 1000) + 2 * (rate / 10)), "16-bit mono, 3 x 150 ms + 2 x 100 ms");
        assert_eq!(wav.len(), 44 + data);
    }
}
