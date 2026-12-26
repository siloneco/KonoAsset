#[derive(thiserror::Error, Debug)]
pub enum ZipExtractError {
    #[error("ZIP extraction cancelled")]
    Cancelled,

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Zip error: {0}")]
    Zip(#[from] sync_zip::result::ZipError),

    #[error("Unknown error: {0}")]
    Unknown(String),
}
