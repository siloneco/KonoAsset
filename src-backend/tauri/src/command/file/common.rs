use std::{collections::HashMap, path::PathBuf, sync::Arc};

use booth::PximgResolver;
use model::preference::PreferenceStore;
use storage::{
    asset_storage::{AssetStorage, MigrateResult},
    find::{FileInfo, find_unitypackage},
};
use task::TaskContainer;
use tauri::{AppHandle, Manager, State, async_runtime::Mutex};
use tauri_specta::Event;
use uuid::Uuid;

use crate::definitions::entities::{LoadResult, ProgressEvent};

#[tauri::command]
#[specta::specta]
pub async fn get_directory_path(
    basic_store: State<'_, Arc<Mutex<AssetStorage>>>,
    id: Uuid,
) -> Result<String, String> {
    let mut app_dir = basic_store.lock().await.data_dir();
    app_dir.push("data");
    app_dir.push(id.to_string());

    match app_dir.to_str() {
        Some(ans) => Ok(ans.to_string()),
        None => {
            let err = format!("Failed to convert path to string (id = {:?})", id);
            log::error!("{}", err);
            Err(err)
        }
    }
}

#[tauri::command]
#[specta::specta]
pub async fn list_unitypackage_files(
    basic_store: State<'_, Arc<Mutex<AssetStorage>>>,
    id: Uuid,
) -> Result<HashMap<String, Vec<FileInfo>>, String> {
    let mut dir = basic_store.lock().await.data_dir();
    dir.push("data");
    dir.push(id.to_string());

    if !dir.exists() {
        let err = format!("Directory does not exist: {}", dir.display());
        log::error!("{}", err);
        return Err(err);
    }

    find_unitypackage(&dir)
}

#[tauri::command]
#[specta::specta]
pub async fn migrate_data_dir(
    preference: State<'_, Arc<Mutex<PreferenceStore>>>,
    task_container: State<'_, Arc<Mutex<TaskContainer>>>,
    pximg_resolver: State<'_, Arc<Mutex<PximgResolver>>>,
    handle: State<'_, AppHandle>,
    new_path: PathBuf,
    migrate_data: bool,
) -> Result<Uuid, String> {
    log::info!(
        "Data directory migration triggered (dest: {})",
        new_path.display()
    );

    if !new_path.is_dir() {
        let err = format!("New path is not a directory: {}", new_path.display());
        log::error!("{}", err);
        return Err(err);
    }

    if migrate_data && new_path.exists() {
        let read_dir = new_path
            .read_dir()
            .map_err(|e| format!("Failed to read directory: {}", e))?;
        let entry_count = read_dir.count();

        if entry_count > 0 {
            let err = format!(
                "Directory is not empty (entry count: {}): {}",
                entry_count,
                new_path.display()
            );
            log::error!("{}", err);
            return Err(err);
        }
    }

    // AssetStorage の初期化に失敗していると state が登録されていない。
    // その場合でもセットアップ画面からデータフォルダを変更できるよう、
    // try_state で取得する。
    let cloned_basic_store: Option<Arc<Mutex<AssetStorage>>> = handle
        .try_state::<Arc<Mutex<AssetStorage>>>()
        .map(|state| (*state).clone());

    if cloned_basic_store.is_none() && !migrate_data {
        // 変更先のデータフォルダで改めて初期化する。失敗した場合は
        // preference を書き換えずにエラーを返し、セットアップ画面で
        // エラーを表示して再度フォルダを選択できるようにする。
        // セットアップ完了前に LoadResult へ反映するため、タスクではなく
        // ここで完了させる。
        let app_local_data_dir = crate::app_paths::local_data_dir(&handle).map_err(|e| {
            let msg = format!("Failed to get app local data directory: {}", e);
            log::error!("{}", msg);
            msg
        })?;
        let store_provider =
            crate::load_store_provider_async(&new_path, &app_local_data_dir).await?;

        let mut preference = preference.lock().await;
        let mut new_preference = preference.clone();
        new_preference.set_data_dir(new_path.clone());
        loader::wrapper::save_preference_store(&new_preference).map_err(|e| e.to_string())?;
        preference.overwrite(&new_preference);
        drop(preference);

        pximg_resolver
            .lock()
            .await
            .change_images_dir(new_path.join("images"));

        if !handle.manage(Arc::new(Mutex::new(store_provider))) {
            log::warn!("AssetStorage state was already managed");
        }
        if let Some(load_result) = handle.try_state::<Arc<Mutex<LoadResult>>>() {
            *load_result.lock().await = LoadResult::success();
        }

        log::info!(
            "Successfully changed data directory to: {}",
            new_path.display()
        );

        return task_container.lock().await.run(async { Ok(()) });
    }

    let cloned_preference = (*preference).clone();
    let cloned_pximg_resolver = (*pximg_resolver).clone();
    let cloned_app_handle = (*handle).clone();

    task_container.lock().await.run(async move {
        let mut basic_store = match &cloned_basic_store {
            Some(store) => Some(store.lock().await),
            None => None,
        };

        if migrate_data {
            let basic_store = basic_store.as_mut().ok_or_else(|| {
                let msg = "Asset storage is not initialized; cannot migrate data".to_string();
                log::error!("{}", msg);
                msg
            })?;
            log::info!("Migrating data to new path: {}", new_path.display());

            let progress_callback = |percentage: f32, filename: String| {
                if let Err(e) = ProgressEvent::new(percentage, filename).emit(&cloned_app_handle) {
                    log::error!("Failed to emit progress event: {:?}", e);
                }
            };

            let result = basic_store
                .migrate_data_dir(&new_path, progress_callback)
                .await
                .map_err(|e| {
                    let msg = format!("Failed to migrate data: {:?}", e);
                    log::error!("{}", msg);
                    msg
                })?;

            if result == MigrateResult::Migrated {
                log::info!("Data migration completed");
            } else if result == MigrateResult::MigratedButFailedToDeleteOldDir {
                log::warn!("Data migration completed, but failed to delete old directory");
            }
        }

        let mut preference = cloned_preference.lock().await;
        let mut new_preference = preference.clone();
        new_preference.set_data_dir(new_path.clone());

        preference.overwrite(&new_preference);
        loader::wrapper::save_preference_store(&preference).map_err(|e| e.to_string())?;

        cloned_pximg_resolver
            .lock()
            .await
            .change_images_dir(new_path.join("images"));

        if !migrate_data
            && let Some(basic_store) = basic_store.as_mut()
            && let Err(e) = basic_store.set_data_dir_and_reload(&new_path).await
        {
            log::error!("Failed to load all assets from files: {}", e);
            return Err(e);
        }

        log::info!(
            "Successfully changed data directory to: {}",
            new_path.display()
        );

        Ok(())
    })
}

#[tauri::command]
#[specta::specta]
pub async fn extract_non_existent_paths(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>, String> {
    let mut non_existent_paths = Vec::new();

    for path in paths {
        if !path.exists() {
            non_existent_paths.push(path);
        }
    }

    Ok(non_existent_paths)
}
