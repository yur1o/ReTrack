use crate::{format::write_safely, model::Hotkey};
use serde::{Deserialize, Deserializer, Serialize, de::Error as _};
use serde_json::Value;
use std::{fs, io, path::Path};

pub const HOTKEYS: usize = 5;

/// A file from before a hotkey was added has fewer
fn read_hotkeys<'de, D: Deserializer<'de>>(from: D) -> Result<[Option<Hotkey>; HOTKEYS], D::Error> {
    let mut list = Vec::<Option<Hotkey>>::deserialize(from)?;
    list.extend(Settings::default().hotkeys.into_iter().skip(list.len()));
    list.try_into().map_err(|_| D::Error::custom("too many hotkeys"))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Record, play or stop, pause, auto clicker, add a wait while recording
    #[serde(deserialize_with = "read_hotkeys")]
    pub hotkeys: [Option<Hotkey>; HOTKEYS],
    pub follow_window: bool,
    /// Shrink to the strip while something runs
    pub strip: bool,
    pub on_top: bool,
    /// Small bar with only buttons
    pub compact: bool,
    /// 0 once, 1 times, 2 minutes, 3 until stopped
    pub repeat: i32,
    pub repeat_times: i32,
    pub repeat_minutes: i32,
    pub speed: f32,
    pub click_ms: i32,
    pub click_right: bool,
    pub click_at: Option<(i32, i32)>,
    pub click_fixed: bool,
    /// Discord webhook, empty is off
    pub webhook: String,
    /// Send a picture of the window along
    pub webhook_picture: bool,
    /// Messages while a macro plays: 0 none, 1 after every run, 2 every so many minutes
    pub webhook_when: i32,
    pub webhook_minutes: i32,
    pub last_macro: String,
    pub window: Option<(i32, i32)>,
}

impl Default for Settings {
    fn default() -> Self {
        let f = |vk| Some(Hotkey { vk, ctrl: false, alt: false, shift: false });
        Settings {
            hotkeys: [f(0x71), f(0x72), f(0x73), f(0x77), f(0x75)], // F2 F3 F4 F8 F6
            follow_window: true, strip: true, on_top: true, compact: false,
            repeat: 0, repeat_times: 10, repeat_minutes: 30, speed: 1.0,
            click_ms: 100, click_right: false, click_at: None, click_fixed: false,
            webhook: String::new(), webhook_picture: false,
            webhook_when: 0, webhook_minutes: 30, last_macro: String::new(), window: None,
        }
    }
}

impl Settings {
    /// A damaged file is kept as settings.damaged.json and out of range values are fixed.
    /// Fails if there is a file that cannot be read, because saving would then wipe it.
    pub fn load(path: &Path) -> io::Result<Settings> {
        let mut tries = 0;
        let bytes = loop {
            match fs::read(path) {
                Ok(bytes) => break bytes,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Settings::default()),
                // Another program may have it open for a moment
                Err(_) if tries < 20 => tries += 1,
                Err(e) => return Err(io::Error::new(e.kind(), format!("settings.json could not be read: {e}\nClose the program that uses it, then try again."))),
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        let (mut s, whole) = parse(&bytes);
        if !whole {
            let _ = fs::copy(path, path.with_file_name("settings.damaged.json"));
        }
        s.speed = s.speed.clamp(0.1, 10.0);
        s.repeat = s.repeat.clamp(0, 3);
        s.repeat_times = s.repeat_times.clamp(1, 100_000);
        s.repeat_minutes = s.repeat_minutes.clamp(1, 10_080);
        s.click_ms = s.click_ms.clamp(1, 3_600_000);
        s.webhook_when = s.webhook_when.clamp(0, 2);
        s.webhook_minutes = s.webhook_minutes.clamp(1, 1440);
        for i in 1..s.hotkeys.len() {
            if s.hotkeys[..i].contains(&s.hotkeys[i]) {
                s.hotkeys[i] = None;
            }
        }
        Ok(s)
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        write_safely(path, &serde_json::to_vec_pretty(self)?)
    }
}

/// Takes every field that is readable. False if something was not.
fn parse(bytes: &[u8]) -> (Settings, bool) {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let Ok(Value::Object(fields)) = serde_json::from_slice(bytes) else { return (Settings::default(), false) };
    let mut good = serde_json::Map::new();
    let mut s = Settings::default();
    let mut whole = true;
    for (name, value) in fields {
        let old = good.insert(name.clone(), value);
        match serde_json::from_value(Value::Object(good.clone())) {
            Ok(new) => s = new,
            Err(_) => {
                whole = false;
                good.remove(&name);
                good.extend(old.map(|v| (name, v)));
            }
        }
    }
    (s, whole)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::tests::temp;

    #[test]
    fn load_and_save() {
        let dir = temp("settings");
        let path = dir.join("settings.json");
        let damaged = dir.join("settings.damaged.json");
        assert_eq!(Settings::load(&path).unwrap(), Settings::default());

        let mut s = Settings { speed: 2.5, click_at: Some((-5, 6)), window: Some((1, 2)), last_macro: "\"x\"\n".into(), ..Default::default() };
        s.hotkeys[1] = Some(Hotkey { vk: 65, ctrl: true, alt: false, shift: true });
        s.hotkeys[2] = None;
        s.hotkeys[3] = None;
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path).unwrap(), s);

        fs::write(&path, r#"{"repeat": 3, "new_thing": [1]}"#).unwrap();
        assert_eq!(Settings::load(&path).unwrap(), Settings { repeat: 3, ..Default::default() });

        fs::write(&path, r#"{"speed": 1e30, "repeat": -1, "repeat_times": 0, "repeat_minutes": 99999, "click_ms": 0}"#).unwrap();
        let fixed = Settings { speed: 10.0, repeat: 0, repeat_times: 1, repeat_minutes: 10_080, click_ms: 1, ..Default::default() };
        assert_eq!(Settings::load(&path).unwrap(), fixed);
        assert!(!damaged.exists());

        // One wrong field does not lose the others
        let wrong = r#"{"strip": false, "speed": "fast", "webhook": "w", "repeat_times": 99999999999}"#;
        fs::write(&path, wrong).unwrap();
        assert_eq!(Settings::load(&path).unwrap(), Settings { strip: false, webhook: "w".into(), ..Default::default() });
        assert_eq!(fs::read_to_string(&damaged).unwrap(), wrong);

        fs::write(&path, b"{\"speed\": 2, \xff").unwrap();
        assert_eq!(Settings::load(&path).unwrap(), Settings::default());
        assert_eq!(fs::read(&damaged).unwrap(), fs::read(&path).unwrap());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn same_hotkey_twice() {
        let dir = temp("settings-hotkeys");
        let path = dir.join("settings.json");
        let mut s = Settings::default();
        s.hotkeys[3] = s.hotkeys[0];
        s.hotkeys[2] = None;
        s.save(&path).unwrap();
        let got = Settings::load(&path).unwrap().hotkeys;
        assert_eq!(got, [s.hotkeys[0], s.hotkeys[1], None, None, s.hotkeys[4]]);

        // From version 0.1.0, once with F6 already in use
        let f = |vk| Some(Hotkey { vk, ctrl: false, alt: false, shift: false });
        for (keys, added) in [([f(0x71), f(0x7a), None, f(0x77)], f(0x75)), ([f(0x75), f(0x72), None, f(0x77)], None)] {
            fs::write(&path, format!(r#"{{"hotkeys": {}, "webhook": "w"}}"#, serde_json::to_string(&keys).unwrap())).unwrap();
            let got = Settings::load(&path).unwrap();
            assert_eq!((got.hotkeys, got.webhook.as_str()), ([keys[0], keys[1], keys[2], keys[3], added], "w"));
        }
        assert!(!dir.join("settings.damaged.json").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
