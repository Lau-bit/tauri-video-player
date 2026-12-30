//! A settings file, read and written so that damage to it never costs what was in it.
//!
//! THE SOURCE OF THIS FILE IS app-styles/src/settings_file.rs; `node sync.mjs` there writes
//! the copies (kind `settings` in apps.json): never edit a copy.
//!
//! A reader that falls back to the defaults and a writer that is a plain `fs::write` are
//! harmless apart and wipe everything together: a write cut short (the app ending, Windows
//! restarting) or a stray comma from a hand edit reads as the defaults, and the next save of
//! anything at all writes those over the rest. So here:
//!
//! - no file yet is the defaults; a file that cannot be read right now stops the save;
//! - a file that does not parse is copied to `<name>.damaged.json` first, and the user is told;
//! - a save lands whole or not at all, and one read-change-write runs at a time.
//!
//! Wiring, in lib.rs:
//!     mod settings_file;
//!     settings_file::load(&path)                                   to look something up
//!     settings_file::update(&path, |s: &mut Settings| { ...; Ok(()) })       to change it
//!     settings_file::update_from_page(...)     when the page sends back all it was given
//!
//! Do not call `update` inside an `update`: the second waits for the first for ever.

use serde::{de::DeserializeOwned, Serialize};
use std::{
    fs,
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Mutex, MutexGuard, PoisonError,
    },
    time::Duration,
};

/// Files somebody was given the defaults for because they could not be read.
static UNREAD: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A virus scanner or an indexer can hold the file for a moment.
fn patiently<T>(mut attempt: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for _ in 0..5 {
        match attempt() {
            Err(error) if error.kind() != ErrorKind::NotFound => std::thread::sleep(Duration::from_millis(20)),
            settled => return settled,
        }
    }
    attempt()
}

/// The settings, for looking something up. Whoever saves them uses `update`.
pub fn load<T: DeserializeOwned + Default>(path: &Path) -> T {
    read(path).unwrap_or_else(|error| {
        lock(&UNREAD).push(path.to_path_buf());
        tell(&format!("{error}\n\nThe default settings are in use until the app is restarted. The file has not been changed."));
        T::default()
    })
}

/// Change the settings on disk and leave the rest as it is there. An `Err` from `change`
/// saves nothing.
pub fn update<T, R>(path: &Path, change: impl FnOnce(&mut T) -> Result<R, String>) -> Result<R, String>
where
    T: DeserializeOwned + Default + Serialize,
{
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _turn = lock(&ONE_AT_A_TIME);
    let mut settings = read(path)?;
    let result = change(&mut settings)?;
    let text = serde_json::to_vec_pretty(&settings).map_err(|e| format!("Failed to serialize settings: {e}"))?;
    write_whole(path, &text).map_err(|e| format!("Failed to save settings: {e}"))?;
    Ok(result)
}

/// `update` for a save that sends back everything the page was given by `load`. Refused when
/// that was the defaults for want of a readable file: they would go over the real ones.
#[allow(dead_code)] // not every app has such a save
pub fn update_from_page<T, R>(path: &Path, change: impl FnOnce(&mut T) -> Result<R, String>) -> Result<R, String>
where
    T: DeserializeOwned + Default + Serialize,
{
    if lock(&UNREAD).iter().any(|unread| unread == path) {
        return Err("The settings could not be read earlier, so nothing is saved over them. Restart the app.".into());
    }
    update(path, change)
}

fn read<T: DeserializeOwned + Default>(path: &Path) -> Result<T, String> {
    let bytes = match patiently(|| fs::read(path)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(T::default()),
        Err(error) => return Err(format!("Failed to read settings from {}: {error}", path.display())),
    };
    // Some editors put a byte-order mark in front, which JSON does not allow.
    match serde_json::from_slice(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes)) {
        Ok(settings) => Ok(settings),
        Err(error) => {
            let kept = keep_aside(path, &bytes).map_err(|e| format!("Failed to keep the damaged settings: {e}"))?;
            tell(&format!(
                "The settings file is damaged ({error}), so the default settings are in use.\n\n\
                 The old file is kept as\n{}\n\n\
                 To get the settings back, close the app, repair that file and rename it to {}.",
                kept.display(),
                path.file_name().unwrap_or_default().to_string_lossy()
            ));
            Ok(T::default())
        }
    }
}

/// Copies damaged settings to the first free name, once each: a second accident must not
/// replace the copy from the first, which may be the one with everything in it.
fn keep_aside(path: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    let mut number = 1;
    loop {
        let suffix = if number == 1 { String::new() } else { format!("-{number}") };
        let aside = path.with_file_name(format!("{name}.damaged{suffix}.json"));
        match fs::read(&aside) {
            Ok(kept) if kept == bytes => return Ok(aside),
            Ok(_) => number += 1,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                write_whole(&aside, bytes)?;
                return Ok(aside);
            }
            Err(error) => return Err(error),
        }
    }
}

/// Written beside the file and moved over it, so whoever reads sees the old one or the new one.
fn write_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static DRAFTS: AtomicU32 = AtomicU32::new(0);
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let number = DRAFTS.fetch_add(1, Ordering::Relaxed);
    let draft = path.with_extension(format!("{}-{number}.tmp", std::process::id()));
    let written = fs::File::create(&draft)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            // Without this a power cut can leave the new name on a file full of zeros.
            file.sync_all()
        })
        .and_then(|()| patiently(|| fs::rename(&draft, path)));
    if written.is_err() {
        let _ = fs::remove_file(&draft);
    }
    written
}

/// Says it once per run, in a message box of its own thread: the page may not be up yet, and
/// not every app has a place for it.
fn tell(text: &str) {
    static TOLD: AtomicBool = AtomicBool::new(false);
    eprintln!("{text}");
    if cfg!(test) || TOLD.swap(true, Ordering::Relaxed) {
        return;
    }
    #[cfg(windows)]
    {
        let text = text.to_string();
        std::thread::spawn(move || message_box(&text));
    }
}

#[cfg(windows)]
fn message_box(text: &str) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(owner: isize, text: *const u16, title: *const u16, kind: u32) -> i32;
    }
    const ICON_WARNING: u32 = 0x30;
    const TOPMOST: u32 = 0x4_0000; // or it opens behind the app's own window
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let app = std::env::current_exe().unwrap_or_default();
    let title = wide(&app.file_stem().unwrap_or_default().to_string_lossy());
    let text = wide(text);
    unsafe { MessageBoxW(0, text.as_ptr(), title.as_ptr(), ICON_WARNING | TOPMOST) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Map, Value};

    type Settings = Map<String, Value>;

    /// A folder of its own per test, gone when the test ends.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let folder = std::env::temp_dir().join(format!("settings-file-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&folder);
            fs::create_dir_all(&folder).unwrap();
            Scratch(folder)
        }
        fn settings(&self) -> PathBuf {
            self.0.join("settings.json")
        }
        fn names(&self) -> Vec<String> {
            let entries = fs::read_dir(&self.0).unwrap();
            let mut names: Vec<_> = entries.map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            names.sort();
            names
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn set(path: &Path, key: &str, value: Value) -> Result<(), String> {
        update(path, |settings: &mut Settings| {
            settings.insert(key.into(), value);
            Ok(())
        })
    }

    #[test]
    fn damaged_settings_are_kept_aside_before_a_save_replaces_them() {
        let scratch = Scratch::new("damaged");
        let path = scratch.settings();
        let cut_short = r#"{ "folder": "D:\\mine", "recent": ["a", "b""#;
        fs::write(&path, cut_short).unwrap();

        assert!(load::<Settings>(&path).is_empty());
        set(&path, "dark", json!(true)).unwrap();
        assert_eq!(Value::Object(load(&path)), json!({ "dark": true }));
        assert_eq!(fs::read_to_string(scratch.0.join("settings.damaged.json")).unwrap(), cut_short);

        // Another accident later takes the next name.
        fs::write(&path, "{,}").unwrap();
        set(&path, "dark", json!(false)).unwrap();
        assert_eq!(fs::read_to_string(scratch.0.join("settings.damaged.json")).unwrap(), cut_short);
        assert_eq!(fs::read_to_string(scratch.0.join("settings.damaged-2.json")).unwrap(), "{,}");
        assert_eq!(scratch.names(), ["settings.damaged-2.json", "settings.damaged.json", "settings.json"]);
    }

    #[test]
    fn a_first_start_has_the_defaults_and_nothing_to_keep() {
        let scratch = Scratch::new("first");
        let path = scratch.0.join("not made yet").join("settings.json");
        assert!(load::<Settings>(&path).is_empty());
        set(&path, "dark", json!(true)).unwrap();
        assert_eq!(Value::Object(load(&path)), json!({ "dark": true }));
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn a_byte_order_mark_is_not_damage() {
        let scratch = Scratch::new("bom");
        fs::write(scratch.settings(), "\u{feff}{ \"folder\": \"mine\" }").unwrap();
        set(&scratch.settings(), "dark", json!(true)).unwrap();
        assert_eq!(Value::Object(load(&scratch.settings())), json!({ "folder": "mine", "dark": true }));
        assert_eq!(scratch.names(), ["settings.json"]);
    }

    #[test]
    fn settings_that_cannot_be_read_are_not_written_over() {
        let scratch = Scratch::new("unreadable");
        let path = scratch.settings();
        // Windows answers "access denied" for a folder, as it does for a file somebody holds.
        fs::create_dir(&path).unwrap();
        assert!(set(&path, "dark", json!(true)).is_err());
        assert!(load::<Settings>(&path).is_empty());

        // Readable again, but the page still has the defaults it was given above.
        fs::remove_dir(&path).unwrap();
        fs::write(&path, r#"{ "folder": "mine" }"#).unwrap();
        let from_page = |settings: &mut Settings| {
            *settings = Settings::new();
            Ok(())
        };
        assert!(update_from_page(&path, from_page).is_err());
        assert_eq!(Value::Object(load(&path)), json!({ "folder": "mine" }));
    }

    #[test]
    fn a_change_that_fails_saves_nothing() {
        let scratch = Scratch::new("refused");
        set(&scratch.settings(), "folder", json!("mine")).unwrap();
        let refused: Result<(), String> = update(&scratch.settings(), |settings: &mut Settings| {
            settings.clear();
            Err("no such folder".into())
        });
        assert_eq!(refused, Err("no such folder".into()));
        assert_eq!(Value::Object(load(&scratch.settings())), json!({ "folder": "mine" }));
    }

    #[test]
    fn saves_at_the_same_time_all_land_and_are_never_seen_half_done() {
        let scratch = Scratch::new("together");
        let path = scratch.settings();
        set(&path, "padding", json!("x".repeat(200_000))).unwrap();
        std::thread::scope(|scope| {
            for writer in 0..4 {
                let path = &path;
                scope.spawn(move || {
                    for n in 0..10 {
                        set(path, &format!("{writer}-{n}"), json!(n)).unwrap();
                    }
                });
            }
            for _ in 0..60 {
                assert!(load::<Settings>(&path).contains_key("padding"));
            }
        });
        assert_eq!(load::<Settings>(&path).len(), 41);
        assert_eq!(scratch.names(), ["settings.json"]);
    }
}
