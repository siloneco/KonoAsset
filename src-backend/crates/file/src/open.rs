use std::path::Path;

pub fn open_in_file_manager<P>(path: P) -> Result<(), String>
where
    P: AsRef<Path>,
{
    let path = path.as_ref();

    if !path.exists() {
        return Err("File or directory does not exist".into());
    }

    let result = if path.is_dir() {
        opener::open(path)
    } else {
        opener::reveal(path)
    };

    result.map_err(|e| e.to_string())
}
