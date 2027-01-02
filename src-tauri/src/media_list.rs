//! A list of files handed over by Personal Media Viewer: the window it opens steps through exactly those files, in that
//! order, under those names, and follows that app's NSFW view for as long as it is open.
//!
//! THE SOURCE OF THIS FILE IS personal-media-viewer/for-viewers; image-viewer-tauri and video-player-tauri have copies,
//! and `npm test` there says when one differs. media-list.js is the other half.
//!
//! Command line: `<viewer> <file> --media-list <list.json>`. Wiring, in lib.rs:
//!     mod media_list;
//!     media_list::offer(args)      wherever a file is taken from a command line: at start and from a second launch
//!     generate_handler![..., media_list::media_list, media_list::media_live]

use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant, UNIX_EPOCH},
};

const FLAG: &str = "--media-list";
/// A window asks for its list as soon as its page runs. One nobody asked for is not for the next window.
const WAITS: Duration = Duration::from_secs(30);

/// File → the list it came with, until its window asks.
static OFFERED: Mutex<Vec<(String, PathBuf, Instant)>> = Mutex::new(Vec::new());
/// Window → the folder of its list, where `live.json` lies.
static FOLLOWED: Mutex<Option<HashMap<String, PathBuf>>> = Mutex::new(None);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn same(path: &str) -> String {
    path.trim_matches('"').replace('/', "\\").to_lowercase()
}

/// Notes the list if these arguments name one, together with the file that is to be opened with it.
pub fn offer<I: IntoIterator<Item = String>>(args: I) {
    let args: Vec<String> = args.into_iter().collect();
    let Some(at) = args.iter().position(|arg| arg == FLAG) else { return };
    let Some(list) = args.get(at + 1).map(|path| PathBuf::from(path.trim_matches('"'))) else { return };
    let name = list.file_name().and_then(|name| name.to_str()).unwrap_or("");
    if !list.is_absolute() || !name.starts_with("list-") || !name.ends_with(".json") {
        return;
    }
    let mut offered = lock(&OFFERED);
    offered.retain(|(_, _, since)| since.elapsed() < WAITS);
    for file in args[..at].iter().filter(|arg| Path::new(arg.trim_matches('"')).is_absolute()) {
        offered.push((same(file), list.clone(), Instant::now()));
    }
}

fn take(file: &str) -> Option<PathBuf> {
    let mut offered = lock(&OFFERED);
    offered.retain(|(_, _, since)| since.elapsed() < WAITS);
    let at = offered.iter().rposition(|(name, _, _)| *name == same(file))?;
    Some(offered.remove(at).1)
}

fn read(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// The list this window was opened with, if it was. Read once, by the page as it starts.
#[tauri::command]
pub async fn media_list(window: tauri::WebviewWindow, file: String) -> Option<Value> {
    let path = take(&file)?;
    let mut list = read(&path)?;
    let folder = path.parent()?.to_path_buf();
    // What the view is by now, if it changed on the way here.
    if let Some(view) = read(&folder.join("live.json")) {
        list["view"] = view;
    }
    lock(&FOLLOWED).get_or_insert_with(HashMap::new).insert(window.label().to_string(), folder);
    Some(list)
}

/// The NSFW view now, if it was written after `since`; with when that was.
#[tauri::command]
pub async fn media_live(window: tauri::WebviewWindow, since: f64) -> Option<(f64, Value)> {
    let path = lock(&FOLLOWED).as_ref()?.get(window.label())?.join("live.json");
    let at = fs::metadata(&path).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_millis() as f64;
    if at == since {
        return None;
    }
    Some((at, read(&path)?))
}

#[cfg(test)]
mod media_list_tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn a_list_goes_to_the_window_of_its_file_and_only_once() {
        offer(args(&["viewer.exe", r"C:\media-list-test\A b.png", FLAG, r"C:\lists\list-1.json"]));
        assert_eq!(take("C:/media-list-test/other.png"), None);
        assert_eq!(take("c:/media-list-test/a B.png"), Some(PathBuf::from(r"C:\lists\list-1.json")));
        assert_eq!(take(r"C:\media-list-test\A b.png"), None);
    }

    #[test]
    fn other_command_lines_offer_nothing() {
        for odd in [
            &[r"C:\media-list-test\x.png"][..],
            &[r"C:\media-list-test\x.png", FLAG][..],
            &[r"C:\media-list-test\x.png", FLAG, "list-1.json"][..],
            &[r"C:\media-list-test\x.png", FLAG, r"C:\Windows\win.ini"][..],
        ] {
            offer(args(odd));
            assert_eq!(take(r"C:\media-list-test\x.png"), None, "{odd:?}");
        }
    }
}
