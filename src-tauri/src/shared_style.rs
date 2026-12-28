//! One style for every daily app: keeps the pick in a file all of them read, and
//! tells every open window when any app changes it.
//!
//! THE SOURCE OF THIS FILE IS app-styles/src/shared_style.rs; `node sync.mjs` there
//! writes the copies. themes.js is the other half (`window.appStyle.shared`).
//!
//! Wiring, in lib.rs:
//!     mod shared_style;
//!     .plugin(shared_style::init())
//!     generate_handler![..., shared_style::shared_style_pick]
//!
//! Windows are told through `eval`, not an event: a pop-out whose capability allows no
//! events still gets its colours.

use serde_json::{json, Map, Value};
use std::{fs, path::PathBuf, time::Duration};
use tauri::{
    plugin::{Builder, TauriPlugin},
    Manager, Runtime,
};

const KINDS: [&str; 2] = ["surface", "highlight"];

/// `APP_STYLE_FILE` points a test run at a file of its own, so trying styles in a test
/// copy does not repaint the apps that are open on the desk.
fn style_file() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("APP_STYLE_FILE") {
        return Some(path.into());
    }
    let base = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(base).join("com.slaur.app-styles").join("style.json"))
}

/// Style ids are lower-case words. Anything else is dropped, because these end up in `eval`.
fn is_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 40
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Which colour each category has, which category an app was moved to, and when every app
/// was last called together. A file of its own: a build from before categories rewrites
/// style.json with the two picks only, and would drop them.
fn categories_file() -> Option<PathBuf> {
    style_file().map(|path| path.with_file_name("categories.json"))
}

fn clean_categories(raw: &Value) -> Map<String, Value> {
    let mut kept = Map::new();
    for part in ["colours", "apps"] {
        let Some(ids) = raw.get(part).and_then(Value::as_object) else { continue };
        let ids: Map<String, Value> = ids
            .iter()
            .filter(|(key, id)| is_id(key) && id.as_str().is_some_and(is_id))
            .map(|(key, id)| (key.clone(), id.clone()))
            .collect();
        if !ids.is_empty() {
            kept.insert(part.into(), Value::Object(ids));
        }
    }
    if let Some(moment) = raw.get("together").and_then(Value::as_u64) {
        kept.insert("together".into(), json!(moment));
    }
    kept
}

/// Changes arrive in parts (one colour, one moved app); the rest stays as it is.
fn merge_categories(now: &mut Map<String, Value>, change: Map<String, Value>) {
    for (part, value) in change {
        match (now.get_mut(&part).and_then(Value::as_object_mut), value) {
            (Some(have), Value::Object(ids)) => have.extend(ids),
            (_, value) => {
                now.insert(part, value);
            }
        }
    }
}

fn clean(raw: &Value) -> Map<String, Value> {
    KINDS
        .iter()
        .filter_map(|kind| {
            let id = raw.get(kind)?.as_str().filter(|id| is_id(id))?;
            Some((kind.to_string(), json!(id)))
        })
        .collect()
}

fn parse(path: Option<PathBuf>) -> Value {
    path.and_then(|path| fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Everything the pages are told: the two picks, and `categories` when there are any.
fn read() -> Map<String, Value> {
    let mut all = clean(&parse(style_file()));
    let categories = clean_categories(&parse(categories_file()));
    if !categories.is_empty() {
        all.insert("categories".into(), Value::Object(categories));
    }
    all
}

fn write(path: Option<PathBuf>, pick: Map<String, Value>) -> Result<(), String> {
    let path = path.ok_or("no folder for the shared style")?;
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    }
    // The pid keeps two apps from writing the same temporary file.
    let draft = path.with_extension(format!("{}.tmp", std::process::id()));
    let text = serde_json::to_string_pretty(&Value::Object(pick)).map_err(|e| e.to_string())?;
    fs::write(&draft, text).map_err(|e| e.to_string())?;
    fs::rename(&draft, &path).map_err(|e| {
        let _ = fs::remove_file(&draft);
        e.to_string()
    })
}

/// Only the kind that was picked is sent, so an app that follows the greys but keeps its
/// own highlight cannot overwrite the highlight the other apps share.
#[tauri::command]
pub async fn shared_style_pick(
    surface: Option<String>,
    highlight: Option<String>,
    categories: Option<Value>,
) -> Result<(), String> {
    if let Some(change) = categories {
        let mut now = clean_categories(&parse(categories_file()));
        merge_categories(&mut now, clean_categories(&change));
        write(categories_file(), now)?;
    }
    let picked = clean(&json!({ "surface": surface, "highlight": highlight }));
    if picked.is_empty() {
        return Ok(());
    }
    let mut pick = clean(&parse(style_file()));
    pick.extend(picked);
    write(style_file(), pick)
}

fn tell(pick: &Map<String, Value>) -> String {
    format!(
        "window.appStyle&&window.appStyle.shared&&window.appStyle.shared({})",
        Value::Object(pick.clone())
    )
}

pub fn init<R: Runtime>() -> TauriPlugin<R> {
    let first = read();
    let mut builder = Builder::new("shared-style");
    if !first.is_empty() {
        // Runs before themes.js, so the first paint already has the right colours.
        builder = builder.js_init_script(format!(
            "window.__SHARED_STYLE__={};",
            Value::Object(first.clone())
        ));
    }
    builder
        .setup(move |app, _| {
            // The thread below must never clone or drop a handle: tao's window target sits
            // behind an Rc, and touching its count off the main thread has crashed these
            // apps. So the one clone is made here, leaked, and only borrowed from there;
            // every window is looked up and told on the main thread.
            let app: &'static tauri::AppHandle<R> = Box::leak(Box::new(app.clone()));
            std::thread::spawn(move || {
                let mut known = first;
                loop {
                    std::thread::sleep(Duration::from_secs(1));
                    let now = read();
                    if now.is_empty() || now == known {
                        continue;
                    }
                    let script = tell(&now);
                    known = now;
                    let _ = app.run_on_main_thread(move || {
                        for window in app.webview_windows().values() {
                            let _ = window.eval(&script);
                        }
                    });
                }
            });
            Ok(())
        })
        // The init script is fixed at launch; a window opened later needs today's pick.
        .on_page_load(|webview, _| {
            let now = read();
            if !now.is_empty() {
                let _ = webview.eval(tell(&now));
            }
        })
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_ids_reach_the_page() {
        let kept = clean(&json!({ "surface": "onyx-2", "highlight": "x\"});alert(1)//", "more": "gold" }));
        assert_eq!(Value::Object(kept), json!({ "surface": "onyx-2" }));
        assert!(clean(&json!({ "surface": 7, "highlight": "" })).is_empty());
        assert!(clean(&json!(null)).is_empty());
    }

    #[test]
    fn categories_change_in_parts_and_keep_only_ids() {
        let mut now = clean_categories(&json!({
            "colours": { "infra": "clear-blue", "work": "clear-orange", "x\"": "gold", "media": "a b" },
            "apps": { "weather": 3 }, "more": 1
        }));
        assert_eq!(
            Value::Object(now.clone()),
            json!({ "colours": { "infra": "clear-blue", "work": "clear-orange" } })
        );
        merge_categories(
            &mut now,
            clean_categories(&json!({
                "colours": { "infra": "slate" }, "apps": { "weather": "work" }, "together": 1798000000000u64
            })),
        );
        assert_eq!(
            Value::Object(now),
            json!({
                "colours": { "infra": "slate", "work": "clear-orange" },
                "apps": { "weather": "work" }, "together": 1798000000000u64
            })
        );
    }
}
