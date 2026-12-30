//! The videos opened lately, for the "Recent" list. One small file beside `settings.json`,
//! shared by all player windows and read again each time the list is opened.

use super::*;

/// How many are remembered. More than are listed, because a video that is not there right
/// now (a drive unplugged, a file moved away for a while) is left out of the list, not lost.
const KEPT: usize = 60;
const LISTED: usize = 20;

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecentVideo {
    pub(crate) path: String,
    /// When it was last opened, in ms since 1970.
    pub(crate) opened_ms: u64,
}

/// Newest first, each file once however its path is spelled.
pub(crate) fn remember(videos: &mut Vec<RecentVideo>, path: &str, opened_ms: u64) {
    let path = path.replace('/', "\\");
    let folded = path.to_lowercase();
    videos.retain(|video| video.path.to_lowercase() != folded);
    videos.insert(0, RecentVideo { path, opened_ms });
    videos.truncate(KEPT);
}

pub(crate) fn listed(
    videos: Vec<RecentVideo>,
    exists: impl Fn(&Path) -> bool,
) -> Vec<RecentVideo> {
    videos.into_iter().filter(|video| exists(Path::new(&video.path))).take(LISTED).collect()
}

/// An unreadable list is an empty one: it is a convenience, not worth an error.
fn load(file: &Path) -> Vec<RecentVideo> {
    fs::read(file).ok().and_then(|data| serde_json::from_slice(&data).ok()).unwrap_or_default()
}

/// Through a second file, so a crash half way cannot leave a broken list.
fn save(file: &Path, videos: &[RecentVideo]) -> Result<(), String> {
    let failed = |error: std::io::Error| format!("Failed to save the recent videos: {error}");
    let data = serde_json::to_vec_pretty(videos).map_err(|error| failed(error.into()))?;
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder).map_err(failed)?;
    }
    let scratch = file.with_extension("json.new");
    fs::write(&scratch, data).map_err(failed)?;
    fs::rename(&scratch, file).map_err(failed)
}

/// Runs `work` on the list's file, one call at a time, off the main thread: looking for a
/// file on a sleeping disk can take seconds. Only borrows the app handle (see `APP`).
async fn with_file<T: Send + 'static>(
    work: impl FnOnce(&Path) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    tauri::async_runtime::spawn_blocking(move || {
        let app = APP.get().ok_or("The app is still starting")?;
        let file = settings_path(app)?.with_file_name("recent.json");
        let _turn = ONE_AT_A_TIME.lock().map_err(|_| "Failed to lock the recent videos")?;
        work(&file)
    })
    .await
    .map_err(|error| format!("Recent videos task failed: {error}"))?
}

#[tauri::command]
pub(crate) async fn recent_add(file_path: String) -> Result<(), String> {
    with_file(move |file| {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let mut videos = load(file);
        remember(&mut videos, &file_path, now.as_millis() as u64);
        save(file, &videos)
    })
    .await
}

#[tauri::command]
pub(crate) async fn recent_list() -> Result<Vec<RecentVideo>, String> {
    with_file(|file| Ok(listed(load(file), |path| path.is_file()))).await
}

#[tauri::command]
pub(crate) async fn recent_clear() -> Result<(), String> {
    with_file(|file| save(file, &[])).await
}
