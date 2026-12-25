#[cfg(any(test, all(debug_assertions, not(feature = "e2e"))))]
use std::path::PathBuf;
use std::{path::Path, sync::Arc};

use booth::{BoothFetcher, PximgResolver};
use command::generate_tauri_specta_builder;
#[cfg(all(desktop, not(feature = "e2e")))]
use deep_link::execute_deep_links;
use deep_link::{
    definitions::{AddAssetDeepLink, StartupDeepLinkStore},
    parse_args_to_deep_links,
};
use definitions::entities::{InitialSetup, LoadResult, ProgressEvent};
use file::modify_guard::{self, FileTransferGuard};
use language::LocalizationData;
use model::preference::{PreferenceStore, UpdateChannel};
use state::StateHandler;
use statistics::{AssetVolumeEstimatedEvent, AssetVolumeStatisticsCache};
use storage::{asset_storage::AssetStorage, delete::delete_temporary_images};
use task::{TaskContainer, TaskStatusChanged};
use tauri::{AppHandle, Manager, async_runtime::Mutex};
#[cfg(all(any(windows, target_os = "linux"), not(feature = "e2e")))]
use tauri_plugin_deep_link::DeepLinkExt;
use tauri_plugin_window_state::{StateFlags, WindowExt};
use tauri_specta::{Event, collect_events};
use updater::update_handler::{UpdateHandler, UpdateProgress};

#[cfg(any(test, all(debug_assertions, not(feature = "e2e"))))]
use specta_typescript::Typescript;

mod adapter;
mod app_paths;
mod command;
mod deep_link;
mod definitions;
mod image_protocol;
mod importer;
mod statistics;
mod updater;

#[cfg(feature = "e2e")]
mod e2e;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn specta_builder() -> tauri_specta::Builder<tauri::Wry> {
    generate_tauri_specta_builder()
        .events(collect_events![
            ProgressEvent,
            TaskStatusChanged,
            AddAssetDeepLink,
            UpdateProgress,
            AssetVolumeEstimatedEvent,
        ])
        .dangerously_cast_bigints_to_number()
}

#[cfg(any(test, all(debug_assertions, not(feature = "e2e"))))]
fn export_bindings(builder: &tauri_specta::Builder<tauri::Wry>) {
    builder
        .export(
            Typescript::default().header("/* eslint-disable */\n// @ts-nocheck"),
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../src/lib/bindings.ts"),
        )
        .expect("Failed to export typescript bindings");
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = specta_builder();

    #[cfg(all(debug_assertions, not(feature = "e2e")))]
    export_bindings(&builder);

    let tauri_builder = tauri::Builder::default();

    #[cfg(all(desktop, not(feature = "e2e")))]
    let tauri_builder = tauri_builder.plugin(tauri_plugin_single_instance::init(|app, args, _| {
        let window = app.get_webview_window("main").expect("no main window");

        let _ = window.unminimize();
        let _ = window.set_focus();

        let deep_links = parse_args_to_deep_links(&args);
        execute_deep_links(app, &deep_links);
    }));

    let window_state_flags = StateFlags::SIZE | StateFlags::MAXIMIZED | StateFlags::POSITION;
    let window_state = tauri_plugin_window_state::Builder::new()
        .with_state_flags(window_state_flags)
        .skip_initial_state("main");

    #[cfg(feature = "e2e")]
    let window_state = window_state.with_filename(
        e2e::root()
            .join("window-state.json")
            .to_string_lossy()
            .into_owned(),
    );

    let context = tauri::generate_context!();
    #[cfg(feature = "e2e")]
    let context = e2e::configure_context(context);

    #[cfg(feature = "e2e")]
    let dialog_plugin = e2e::dialog_plugin();
    #[cfg(not(feature = "e2e"))]
    let dialog_plugin = tauri_plugin_dialog::init();

    tauri_builder
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(window_state.build())
        .register_asynchronous_uri_scheme_protocol("konoasset-image", image_protocol::handle)
        .plugin(dialog_plugin)
        .plugin(tauri_plugin_deep_link::init())
        .invoke_handler(builder.invoke_handler())
        .manage(Mutex::new(BoothFetcher::new(VERSION)))
        .manage(arc_mutex(LocalizationData::default()))
        .manage(arc_mutex(AssetVolumeStatisticsCache::new()))
        .setup(move |app| {
            logging::initialize_logger(app_paths::log_dir(app.handle()).unwrap());
            builder.mount_events(app);

            #[cfg(feature = "e2e")]
            e2e::create_window(app)?;

            show_main_window(app.handle(), window_state_flags)
                .inspect_err(|e| log::error!("{}", e))?;

            set_window_title(app.handle(), format!("KonoAsset v{}", VERSION));

            app.manage(app.handle().clone());

            let app_handle = app.handle().clone();
            app.manage(arc_mutex(TaskContainer::new(Arc::new(
                move |id, status| {
                    if let Err(e) = TaskStatusChanged::new(id, status).emit(&app_handle) {
                        log::error!("Failed to emit TaskStatusChanged event: {}", e);
                    }
                },
            ))));

            #[cfg(all(any(windows, target_os = "linux"), not(feature = "e2e")))]
            {
                if let Err(e) = app.deep_link().register_all() {
                    log::error!("Failed to register deep links: {}", e);
                }
            }

            let args = std::env::args().collect::<Vec<_>>();
            let deep_links = parse_args_to_deep_links(&args);
            let deep_links = StartupDeepLinkStore::new(deep_links);

            app.manage(arc_mutex(deep_links));

            let app_local_data_dir = match app_paths::local_data_dir(app.handle()) {
                Ok(dir) => dir,
                Err(e) => {
                    let error = format!("Failed to get app local data directory: {}", e);
                    log::error!("{}", error);
                    app.manage(arc_mutex(LoadResult::error(false, error)));

                    // Err を返すとアプリケーションが終了してしまうため Ok を返す
                    return Ok(());
                }
            };

            let preference_file_path = app_local_data_dir.join("preference.json");
            let state_file_path = app_local_data_dir.join("state.json");

            app.manage(arc_mutex(InitialSetup::new(preference_file_path)));

            let pref_store = match load_preference_store(app.handle(), &app_local_data_dir) {
                Ok(pref_store) => pref_store,
                Err(err) => {
                    log::error!("{}", err);
                    app.manage(arc_mutex(LoadResult::error(false, err)));

                    // Err を返すとアプリケーションが終了してしまうため Ok を返す
                    return Ok(());
                }
            };

            let data_dir = pref_store.get_data_dir().clone();
            let update_channel = pref_store.update_channel;
            let state_handler = StateHandler::load_or_default(state_file_path);

            let pximg_resolver = PximgResolver::new(data_dir.join("images"), VERSION);

            app.manage(arc_mutex(pref_store));
            app.manage(arc_mutex(pximg_resolver));
            app.manage(arc_mutex(get_update_handler(
                app.handle().clone(),
                &update_channel,
            )));
            app.manage(arc_mutex(state_handler));

            let store_provider = match load_store_provider(&data_dir, &app_local_data_dir) {
                Ok(store_provider) => store_provider,
                Err(err) => {
                    log::error!("{}", err);
                    app.manage(arc_mutex(LoadResult::error(true, err)));

                    // Err を返すとアプリケーションが終了してしまうため Ok を返す
                    return Ok(());
                }
            };

            app.manage(arc_mutex(store_provider));
            app.manage(arc_mutex(LoadResult::success()));

            cleanup_images_dir(&data_dir);

            Ok(())
        })
        .run(context)
        .expect("error while running tauri application");
}

fn show_main_window(app: &AppHandle, flags: StateFlags) -> tauri::Result<()> {
    let window = app
        .get_webview_window("main")
        .ok_or(tauri::Error::WindowNotFound)?;

    if let Err(err) = window.restore_state(flags) {
        log::warn!("Failed to restore window state: {}", err);
    }
    window.show()?;
    if let Err(err) = window.set_focus() {
        log::warn!("Failed to focus window: {}", err);
    }

    Ok(())
}

fn set_window_title<S>(app: &AppHandle, title: S)
where
    S: AsRef<str>,
{
    if let Some(window) = app.get_webview_window("main") {
        let result = window.set_title(title.as_ref());

        if let Err(err) = result {
            log::warn!("Failed to set window title: {}", err);
        }
    }
}

fn get_update_handler(app: AppHandle, channel: &UpdateChannel) -> UpdateHandler {
    tauri::async_runtime::block_on(async move {
        let mut update_handler = UpdateHandler::new(app);
        // E2E startup must not depend on the release server or show update dialogs.
        if cfg!(feature = "e2e") {
            return update_handler;
        }
        let result = update_handler.check_for_update(channel).await;

        if let Err(err) = result {
            log::error!("Failed to check for update: {}", err);
        }

        update_handler
    })
}

fn load_preference_store(
    _app: &AppHandle,
    app_local_data_dir: &Path,
) -> Result<PreferenceStore, String> {
    let preference_path = app_local_data_dir.join("preference.json");

    #[cfg(feature = "e2e")]
    let default_data_dir_path = e2e::root().join("assets");
    #[cfg(not(feature = "e2e"))]
    let default_data_dir_path = match _app.path().document_dir() {
        Ok(dir) => dir.join("KonoAsset"),
        Err(e) => {
            log::error!(
                "Failed to get document directory. Falling back to app local data directory: {}",
                e
            );

            app_local_data_dir.join("KonoAsset")
        }
    };

    loader::wrapper::load_preference_store(preference_path, default_data_dir_path)
        .map_err(|err| format!("Failed to load preference.json: {}", err))
}

fn load_store_provider(data_dir: &Path, app_local_dir: &Path) -> Result<AssetStorage, String> {
    tauri::async_runtime::block_on(load_store_provider_async(data_dir, app_local_dir))
}

pub(crate) async fn load_store_provider_async(
    data_dir: &Path,
    app_local_dir: &Path,
) -> Result<AssetStorage, String> {
    let mut store_provider = AssetStorage::create(data_dir)
        .map_err(|err| format!("Failed to create store provider: {}", err))?;

    let metadata_backup_dir = app_local_dir.join("backups").join("metadata");

    if let Err(e) = migrate_legacy_backup_dir(&store_provider, &metadata_backup_dir).await {
        log::error!("Failed to migrate legacy backup dir: {}", e);
    }

    // 読み込みに成功してからバックアップする(壊れたJSONのバックアップ化と、正常な古いバックアップの削除を防ぐ)
    let result = async {
        store_provider.load_all_assets_from_files().await?;
        store_provider.create_backup(metadata_backup_dir).await
    }
    .await;

    if let Err(err) = result {
        return Err(format!("Failed to load metadata: {}", err));
    }

    Ok(store_provider)
}

async fn migrate_legacy_backup_dir(
    provider: &AssetStorage,
    metadata_backup_dir: &Path,
) -> Result<(), String> {
    let data_dir = provider.data_dir();
    let legacy_metadata_backup_dir = data_dir.join("metadata").join("backups");

    if !legacy_metadata_backup_dir.exists() {
        return Ok(());
    }

    modify_guard::copy_dir(
        legacy_metadata_backup_dir,
        metadata_backup_dir.to_path_buf(),
        true,
        FileTransferGuard::src(data_dir),
        |_, _| {},
    )
    .await
    .map_err(|e| format!("Failed to migrate legacy metadata backup directory: {}", e))?;

    Ok(())
}

fn cleanup_images_dir(data_dir: &Path) {
    tauri::async_runtime::block_on(async move {
        if let Err(e) = delete_temporary_images(data_dir).await {
            log::warn!("Failed to delete temporary images: {}", e);
        }
    });
}

fn arc_mutex<T>(value: T) -> Arc<Mutex<T>> {
    Arc::new(Mutex::new(value))
}

#[cfg(test)]
mod tests {
    use super::{export_bindings, specta_builder};

    #[test]
    #[ignore = "regenerates src/lib/bindings.ts"]
    fn regenerate_bindings() {
        export_bindings(&specta_builder());
    }
}
