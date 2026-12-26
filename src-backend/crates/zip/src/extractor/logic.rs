use std::{
    fs, io,
    mem::DropGuard,
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

use sync_zip::ZipArchive;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use crate::extractor::error::ZipExtractError;

type Result<T> = std::result::Result<T, ZipExtractError>;

pub async fn extract_zip<P, Q>(
    src: P,
    dest: Q,
    progress_callback: impl Fn(f32, String),
) -> std::result::Result<(), String>
where
    P: AsRef<Path>,
    Q: AsRef<Path>,
{
    let src = src.as_ref().to_path_buf();
    let dest = dest.as_ref().to_path_buf();

    let (tx, rx) = unbounded_channel();
    let running = Arc::new(Mutex::new(()));
    let worker = Arc::clone(&running);
    let task = tokio::task::spawn_blocking(move || {
        let _lock = worker.lock().unwrap();
        extract_zip_blocking(&src, &dest, &tx)
    });

    // Future が破棄されたら受信側を閉じ、呼び出し元が展開先を削除する前に
    // 実行中のワーカーの終了を待つ。未開始のタスクは起動直後に閉鎖を検知する。
    let mut rx = DropGuard::new(rx, move |mut rx| {
        rx.close();
        drop(running.lock());
    });
    while let Some((progress, name)) = rx.recv().await {
        progress_callback(progress, name);
    }

    task.await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

type ProgressSender = UnboundedSender<(f32, String)>;

fn check_cancelled(progress: &ProgressSender) -> Result<()> {
    if progress.is_closed() {
        return Err(ZipExtractError::Cancelled);
    }
    Ok(())
}

struct FileJob {
    index: usize,
    path: PathBuf,
    name: String,
}

fn extract_zip_blocking(src: &Path, dest: &Path, progress: &ProgressSender) -> Result<()> {
    check_cancelled(progress)?;

    let dest = std::path::absolute(dest)?;
    if dest.is_file() {
        return Err(ZipExtractError::Unknown(format!(
            "Invalid path: {}",
            dest.display()
        )));
    }

    // 展開のために必要なエントリ単位の job などを集計する
    let (dirs, files, catalog_bytes) = {
        let mut archive = ZipArchive::new(fs::File::open(src)?)?;
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        let mut name_bytes = 0u64;

        for index in 0..archive.len() {
            check_cancelled(progress)?;
            let (raw_name, is_dir) = {
                let file = archive.by_index(index)?;

                let raw_name = file.name_raw().to_vec();
                name_bytes += raw_name.len() as u64;

                (raw_name, file.is_dir())
            };

            let filename = sanitize_name(&decode_name(&raw_name));
            if filename.is_empty() {
                log::warn!("Ignoring empty filename");
                continue;
            }

            let path = checked_path(&dest, &filename)?;
            let is_dir = is_dir || filename.ends_with('/');

            if is_dir {
                dirs.push((path, filename));
            } else {
                files.push(FileJob {
                    index,
                    path,
                    name: filename,
                });
            }
        }

        let catalog_bytes = (archive.len() as u64)
            .saturating_mul(ENTRY_METADATA_ESTIMATE)
            .saturating_add(name_bytes);
        (dirs, files, catalog_bytes)
    };

    let total = dirs.len() + files.len();
    let done = AtomicUsize::new(0);

    check_cancelled(progress)?;

    // 展開先を新しく作る場合は、失敗時やキャンセル時に削除する
    let guard = (!fs::exists(&dest)?).then(|| {
        DropGuard::new(dest.clone(), |dest| {
            let _ = fs::remove_dir_all(dest);
        })
    });
    fs::create_dir_all(&dest)?;

    // ディレクトリを先に作成する
    for (path, name) in dirs {
        check_cancelled(progress)?;
        fs::create_dir_all(&path)?;
        report(&done, total, &name, progress);
    }

    // ファイルを展開する
    extract_files(src, &files, total, catalog_bytes, &done, progress)?;

    check_cancelled(progress)?;
    // 完了した場合はディレクトリの自動削除をキャンセル
    if let Some(guard) = guard {
        DropGuard::dismiss(guard);
    }

    Ok(())
}

const ENTRY_METADATA_ESTIMATE: u64 = 1024;
const INFLIGHT_SCRATCH: u64 = 256 * 1024;

fn extract_files(
    src: &Path,
    jobs: &[FileJob],
    total: usize,
    catalog_bytes: u64,
    done: &AtomicUsize,
    progress: &ProgressSender,
) -> Result<()> {
    if jobs.is_empty() {
        return Ok(());
    }

    // 利用可能なスレッド数や利用可能なメモリ量を参考に worker の数を調整
    let cores = thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let workers = workers_for(cores, jobs.len(), available_memory_bytes(), catalog_bytes);

    let next = AtomicUsize::new(0);
    let error = Mutex::new(None);

    thread::scope(|scope| {
        for _ in 0..workers {
            if progress.is_closed() {
                break;
            }

            scope.spawn(|| {
                // 各スレッドで個別に archive を開く
                let mut archive = match fs::File::open(src).and_then(|file| {
                    ZipArchive::new(file).map_err(|e| io::Error::other(e.to_string()))
                }) {
                    Ok(archive) => archive,
                    Err(e) => {
                        *error.lock().unwrap() = Some(ZipExtractError::from(e));
                        return;
                    }
                };

                loop {
                    // 他のスレッドがエラーを吐いている場合は処理をせずに終了する
                    if progress.is_closed() || error.lock().unwrap().is_some() {
                        return;
                    }

                    // AtomicUsize をインクリメントして処理すべき Job を取得
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(job) = jobs.get(index) else {
                        return;
                    };

                    // エントリを展開する
                    if let Err(e) = write_file(&mut archive, job, progress) {
                        *error.lock().unwrap() = Some(e);
                        return;
                    }

                    report(done, total, &job.name, progress);
                }
            });
        }
    });

    match error.into_inner().unwrap() {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// 展開を行うスレッド数を決める.
///
fn workers_for(cores: usize, jobs: usize, available_ram: Option<u64>, catalog_bytes: u64) -> usize {
    let by_cpu = cores.max(1).min(jobs.max(1));

    // 空きメモリが取得できない場合はコア数を最大スレッド数にする
    let Some(available_ram) = available_ram else {
        return by_cpu;
    };

    // 空きメモリの90%をスレッド数の上限とし、 1 worker あたりの展開サイズを考慮してスレッド数を決める
    let soft_limit = available_ram.saturating_mul(9) / 10;
    let per_worker = catalog_bytes.saturating_add(INFLIGHT_SCRATCH).max(1);
    let fit = usize::try_from(soft_limit / per_worker).unwrap_or(usize::MAX);

    by_cpu.min(fit.max(1))
}

fn available_memory_bytes() -> Option<u64> {
    let system = sysinfo::System::new_with_specifics(
        sysinfo::RefreshKind::nothing()
            .with_memory(sysinfo::MemoryRefreshKind::nothing().with_ram()),
    )
    .ok()?;
    Some(system.available_memory())
}

/// 指定したエントリを archive から展開して、job に指定されたパスに配置する
fn write_file(
    archive: &mut ZipArchive<fs::File>,
    job: &FileJob,
    progress: &ProgressSender,
) -> Result<()> {
    let mut file = archive.by_index(job.index)?;

    // ディレクトリがない場合は作成
    if let Some(parent) = job.path.parent() {
        fs::create_dir_all(parent)?;
    }

    // ファイルを展開
    let mut outfile = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&job.path)?;

    copy_entry(&mut file, &mut outfile, progress)
}

fn copy_entry(
    mut src: impl io::Read,
    mut dest: impl io::Write,
    progress: &ProgressSender,
) -> Result<()> {
    let mut buf = [0; 64 * 1024];
    loop {
        check_cancelled(progress)?;
        let len = match src.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(len) => len,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        };
        check_cancelled(progress)?;
        dest.write_all(&buf[..len])?;
    }
}

fn report(done: &AtomicUsize, total: usize, name: &str, progress: &ProgressSender) {
    if total == 0 {
        return;
    }

    let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
    let _ = progress.send((finished as f32 / total as f32, name.to_string()));
}

/// エントリ名をデコードする.
/// 古いソフトウェアで圧縮したファイルは shift-jis でエンコードされているケースがあるため、
/// デコード時の fallback 先を shift-jis としている
fn decode_name(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(name) => name.to_string(),
        Err(_) => encoding_rs::SHIFT_JIS.decode(raw).0.into_owned(),
    }
}

fn sanitize_name(name: &str) -> String {
    name.replace('\\', "/")
        .split('/')
        .map(sanitize_filename::sanitize)
        .collect::<Vec<_>>()
        .join("/")
}

fn checked_path(dest: &Path, filename: &str) -> Result<PathBuf> {
    let relative = Path::new(filename);
    if relative
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(ZipExtractError::Unknown(format!(
            "Invalid path: {filename}"
        )));
    }

    let path = dest.join(relative);
    if !path.starts_with(dest) {
        return Err(ZipExtractError::Unknown(format!(
            "Invalid path: {}",
            path.display()
        )));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::Write,
        path::{Path, PathBuf},
    };

    use sync_zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

    async fn extract_at(
        src: impl AsRef<Path>,
        dest: impl AsRef<Path>,
    ) -> std::result::Result<(), String> {
        super::extract_zip(src, dest, |_, _| {}).await
    }

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "konoasset-new-extractor-{}-{label}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn root_absolute_entry(path: &Path) -> String {
        let parts: Vec<_> = path
            .components()
            .filter_map(|component| match component {
                std::path::Component::Normal(part) => Some(part.to_string_lossy()),
                _ => None,
            })
            .collect();
        format!("/{}", parts.join("/"))
    }

    fn write_zip(path: &Path, build: impl FnOnce(&mut ZipWriter<fs::File>)) {
        let file = fs::File::create(path).unwrap();
        let mut writer = ZipWriter::new(file);
        build(&mut writer);
        writer.finish().unwrap();
    }

    fn stored_zip_with_flipped_payload(marker: &[u8], entries: &[(&str, &[u8])]) -> Vec<u8> {
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut cursor);
            for (name, bytes) in entries {
                writer.start_file(*name, stored).unwrap();
                writer.write_all(bytes).unwrap();
            }
            writer.finish().unwrap();
        }
        let mut zip = cursor.into_inner();
        let at = zip
            .windows(marker.len())
            .position(|window| window == marker)
            .unwrap();
        zip[at] ^= 0xff;
        zip
    }

    #[tokio::test]
    async fn abort_waits_for_extraction_cleanup() {
        let tmp = TestDir::new("abort");
        let src = tmp.path().join("archive.zip");
        let dest = tmp.path().join("dest");
        write_zip(&src, |writer| {
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            for i in 0..2000 {
                writer.start_file(format!("{i}.txt"), options).unwrap();
                writer.write_all(&[1; 4096]).unwrap();
            }
        });

        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let task = tokio::spawn(super::extract_zip(src, dest.clone(), move |_, _| {
            let _ = tx.try_send(());
        }));
        rx.recv().await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(!dest.exists());
    }

    #[test]
    fn cancellation_during_read_stops_the_current_file() {
        struct Reader(tokio::sync::mpsc::UnboundedReceiver<(f32, String)>);
        impl std::io::Read for Reader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                assert!(!self.0.is_closed());
                self.0.close();
                buf[0] = 1;
                Ok(1)
            }
        }

        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut output = Vec::new();
        let result = super::copy_entry(Reader(rx), &mut output, &tx);
        assert!(matches!(result, Err(super::ZipExtractError::Cancelled)));
        assert!(output.is_empty());
    }

    #[tokio::test]
    async fn extracts_fixture_files_and_directories() {
        let tmp = TestDir::new("fixture");
        let dest = tmp.path().join("dest");

        let saw_end = std::sync::atomic::AtomicBool::new(false);
        super::extract_zip("test/normal.zip", &dest, |progress, _| {
            if progress == 1.0 {
                saw_end.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        })
        .await
        .unwrap();
        assert!(saw_end.load(std::sync::atomic::Ordering::Relaxed));

        assert!(dest.join("dummy-dir").is_dir());
        assert_eq!(fs::read(dest.join("dummy1.txt")).unwrap(), b"dummy1");
        assert_eq!(
            fs::read(dest.join("dummy-dir/dummy2.txt")).unwrap(),
            b"dummy2"
        );
    }

    #[tokio::test]
    async fn extracts_many_entries_with_same_bytes() {
        let tmp = TestDir::new("many");
        let src = tmp.path().join("archive.zip");
        let dest = tmp.path().join("dest");

        let files: Vec<(String, Vec<u8>)> = (0..64usize)
            .map(|i| {
                let name = format!("dir-{}/file-{i}.bin", i % 8);
                let bytes = (0..i * 4099).map(|j| (j * 31 + i * 7) as u8).collect();
                (name, bytes)
            })
            .collect();
        write_zip(&src, |writer| {
            writer
                .add_directory("empty-dir/", SimpleFileOptions::default())
                .unwrap();
            for (name, bytes) in &files {
                writer
                    .start_file(name, SimpleFileOptions::default())
                    .unwrap();
                writer.write_all(bytes).unwrap();
            }
        });

        extract_at(&src, &dest).await.unwrap();

        assert!(dest.join("empty-dir").is_dir());
        for (name, bytes) in &files {
            assert_eq!(&fs::read(dest.join(name)).unwrap(), bytes, "{name}");
        }
    }

    #[tokio::test]
    async fn removes_dest_it_created_when_an_entry_is_corrupt() {
        let tmp = TestDir::new("rollback");
        let src = tmp.path().join("archive.zip");
        let dest = tmp.path().join("dest");
        let marker = b"bytes-that-will-not-match-their-checksum";
        fs::write(
            &src,
            stored_zip_with_flipped_payload(
                marker,
                &[
                    ("first.txt", b"first"),
                    ("nested/second.txt", b"second"),
                    ("corrupt.txt", marker),
                ],
            ),
        )
        .unwrap();

        extract_at(&src, &dest).await.unwrap_err();

        assert!(!dest.exists());
    }

    #[tokio::test]
    async fn keeps_preexisting_dest_when_extraction_fails() {
        let tmp = TestDir::new("keep");
        let src = tmp.path().join("archive.zip");
        let dest = tmp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("keep.txt"), b"keep").unwrap();
        write_zip(&src, |writer| {
            writer
                .start_file("../evil.txt", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"evil").unwrap();
        });

        extract_at(&src, &dest).await.unwrap_err();

        assert_eq!(fs::read(dest.join("keep.txt")).unwrap(), b"keep");
        assert!(!tmp.path().join("evil.txt").exists());
    }

    #[tokio::test]
    async fn rejects_entry_escaping_dest_without_writing_outside_it() {
        let tmp = TestDir::new("escape");
        let src = tmp.path().join("archive.zip");
        let dest = tmp.path().join("dest");
        write_zip(&src, |writer| {
            writer
                .start_file("inside.txt", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"inside").unwrap();
            writer
                .start_file("../escaped.txt", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"escaped").unwrap();
        });

        extract_at(&src, &dest).await.unwrap_err();

        assert!(!dest.exists());
        let mut left: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        left.sort();
        assert_eq!(left, ["archive.zip"]);
    }

    #[tokio::test]
    async fn rejects_absolute_path_that_shares_dest_prefix() {
        let tmp = TestDir::new("prefix");
        let src = tmp.path().join("archive.zip");
        let dest = tmp.path().join("extract");
        let outside = tmp.path().join("extract-evil").join("pwned.txt");
        // `C:\...` は `:` が消えて相対パスになる。ドライブを除いた `/...` は両 OS でルートのまま残る。
        let entry = root_absolute_entry(&outside);

        write_zip(&src, |writer| {
            writer
                .start_file(entry, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"pwned").unwrap();
        });

        extract_at(&src, &dest).await.unwrap_err();

        assert!(!outside.exists());
        assert!(!dest.exists());
        let mut left: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        left.sort();
        assert_eq!(left, ["archive.zip"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejects_symlink_that_escapes_dest() {
        let tmp = TestDir::new("symlink");
        let src = tmp.path().join("archive.zip");
        let dest = tmp.path().join("dest");
        write_zip(&src, |writer| {
            writer
                .add_symlink("escape-link", "..", SimpleFileOptions::default())
                .unwrap();
            writer
                .start_file("escape-link/pwned.txt", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"pwned").unwrap();
        });

        extract_at(&src, &dest).await.unwrap_err();

        assert!(!dest.exists());
        assert!(!tmp.path().join("pwned.txt").exists());
    }

    #[test]
    fn reads_available_memory() {
        let bytes = super::available_memory_bytes();
        assert!(bytes.is_some_and(|n| n > 0), "{bytes:?}");
    }

    #[test]
    fn soft_limit_caps_workers_and_keeps_one() {
        let catalog = 1024 * 1024 * 1024;
        let available = 2 * 1024 * 1024 * 1024;
        assert_eq!(super::workers_for(10, 8, Some(available), catalog), 1);
        assert_eq!(super::workers_for(4, 8, None, catalog), 4);
        assert_eq!(super::workers_for(4, 2, Some(u64::MAX), 1024), 2);
    }

    #[tokio::test]
    async fn extracts_shift_jis_names() {
        let tmp = TestDir::new("shift-jis");
        let dest = tmp.path().join("dest");

        extract_at("test/shift-jis.zip", &dest).await.unwrap();

        let file1 = "これはShift-JISでエンコードされたファイル名が正しくデコードされるかを確認するためのファイル1.txt";
        let file2 = "確認用フォルダ/これはShift-JISでエンコードされたファイル名が正しくデコードされるかを確認するためのファイル2.txt";
        assert_eq!(fs::read(dest.join(file1)).unwrap(), b"dummy1");
        assert_eq!(fs::read(dest.join(file2)).unwrap(), b"dummy2");
    }
}
