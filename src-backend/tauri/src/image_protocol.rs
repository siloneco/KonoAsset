use std::sync::Arc;

use percent_encoding::percent_decode_str;
use storage::asset_storage::AssetStorage;
use tauri::{
    Manager, UriSchemeContext, UriSchemeResponder, Wry,
    async_runtime::Mutex,
    http::{Method, Request, Response, StatusCode, header},
    utils::mime_type::MimeType,
};
use tokio::fs;

/// `konoasset-image` スキーマで始まる URL を解決して画像データを返すハンドラ.
/// フロントの img タグに convertFileSrc で渡すことで、ファイル名から絶対パスを解決しつつ画像を表示する.
pub fn handle(
    context: UriSchemeContext<'_, Wry>,
    request: Request<Vec<u8>>,
    responder: UriSchemeResponder,
) {
    let app = context.app_handle().clone();

    tauri::async_runtime::spawn(async move {
        // GET リクエストの場合は AssetStorage を利用して画像データを取得する.
        // AssetStorage が取得できなかったり、GET リクエストではない場合は None とし、後に fallback 処理をする.
        let response = match app.try_state::<Arc<Mutex<AssetStorage>>>() {
            Some(store) if request.method() == Method::GET => {
                image_response(&store, request.uri().path()).await
            }
            _ => None,
        };

        responder.respond(response.unwrap_or_else(|| {
            // 404 を返す
            Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(Vec::new())
                .unwrap()
        }));
    });
}

async fn image_response(store: &Mutex<AssetStorage>, uri_path: &str) -> Option<Response<Vec<u8>>> {
    let filename = percent_decode_str(uri_path.strip_prefix('/')?)
        .decode_utf8()
        .ok()?;

    if filename.contains(['/', '\\', ':', '\0']) || matches!(filename.as_ref(), "" | "." | "..") {
        return None;
    }

    let data_dir = store.lock().await.data_dir();
    let images = fs::canonicalize(data_dir).await.ok()?.join("images");
    let path = fs::canonicalize(images.join(filename.as_ref()))
        .await
        .ok()?;

    let parent = path.parent()?;
    let in_images = parent == images
        || (cfg!(windows)
            && parent.parent() == images.parent()
            && parent.file_name()?.eq_ignore_ascii_case("images")
            && fs::canonicalize(&images).await.ok()? == parent);
    if !in_images || !fs::metadata(&path).await.ok()?.is_file() {
        return None;
    }

    let bytes = fs::read(path).await.ok()?;
    let mime = MimeType::parse(&bytes, "");
    if !mime.starts_with("image/") || mime == "image/svg+xml" {
        return None;
    }

    Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "no-store")
        .body(bytes)
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    const JPEG: &[u8] = include_bytes!("../../test/images/thumbnail.jpg");

    #[cfg(windows)]
    #[tokio::test]
    async fn serves_images_from_mixed_case_images_directory() {
        let root = tempdir().unwrap();
        let store = Mutex::new(AssetStorage::create(root.path()).unwrap());
        let images = root.path().join("Images");
        fs::create_dir(&images).unwrap();
        fs::write(images.join("thumbnail.jpg"), JPEG).unwrap();

        let response = image_response(&store, "/thumbnail.jpg").await.unwrap();
        assert_eq!(response.body(), JPEG);
    }

    #[tokio::test]
    async fn serves_only_images_from_the_active_store() {
        let first = tempdir().unwrap();
        let second = tempdir().unwrap();
        let store = Mutex::new(AssetStorage::create(first.path()).unwrap());
        let images = first.path().join("images");
        fs::create_dir(&images).unwrap();
        fs::write(images.join("temp_1 (2).jpg"), JPEG).unwrap();

        let uri = "/temp_1%20(2).jpg";
        let response = image_response(&store, uri).await.unwrap();
        assert_eq!(response.headers()[header::CONTENT_TYPE], "image/jpeg");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(response.body(), JPEG);

        store
            .lock()
            .await
            .set_data_dir_and_reload(second.path())
            .await
            .unwrap();
        assert!(image_response(&store, uri).await.is_none());
        let images = second.path().join("images");
        fs::create_dir(&images).unwrap();
        fs::write(images.join("new.jpg"), JPEG).unwrap();
        assert!(image_response(&store, "/new.jpg").await.is_some());
    }

    #[tokio::test]
    async fn rejects_non_images_and_paths_instead_of_filenames() {
        let root = tempdir().unwrap();
        let store = Mutex::new(AssetStorage::create(root.path()).unwrap());
        let images = root.path().join("images");
        fs::create_dir_all(images.join("nested")).unwrap();
        fs::write(images.join("fake.jpg"), b"not an image").unwrap();
        fs::write(images.join("nested/test.jpg"), JPEG).unwrap();
        fs::write(root.path().join("outside.jpg"), JPEG).unwrap();

        for path in [
            "/fake.jpg",
            "/nested%2Ftest.jpg",
            "/..%2Foutside.jpg",
            "/..%5Coutside.jpg",
            "/%FF",
            "/",
        ] {
            assert!(image_response(&store, path).await.is_none(), "{path}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejects_links_outside_images() {
        use std::os::unix::fs::symlink;

        let root = tempdir().unwrap();
        let store = Mutex::new(AssetStorage::create(root.path()).unwrap());
        let images = root.path().join("images");
        let outside = root.path().join("outside.jpg");
        fs::write(&outside, JPEG).unwrap();

        symlink(root.path(), &images).unwrap();
        assert!(image_response(&store, "/outside.jpg").await.is_none());

        fs::remove_file(&images).unwrap();
        fs::create_dir(&images).unwrap();
        symlink(outside, images.join("link.jpg")).unwrap();
        assert!(image_response(&store, "/link.jpg").await.is_none());
    }
}
