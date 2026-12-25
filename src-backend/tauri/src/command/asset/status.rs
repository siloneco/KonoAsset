use std::sync::Arc;

use tauri::{State, async_runtime::Mutex};

use crate::definitions::entities::LoadResult;

#[tauri::command]
#[specta::specta]
pub async fn get_load_status(status: State<'_, Arc<Mutex<LoadResult>>>) -> LoadResult {
    status.lock().await.clone()
}
