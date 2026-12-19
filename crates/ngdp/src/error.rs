#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("BPSV parse error: {0}")]
    Bpsv(String),

    #[error("missing column `{0}`")]
    MissingColumn(String),

    #[error("invalid build id `{0}`")]
    InvalidBuildId(String),

    #[error("network error: {0}")]
    Network(#[from] reqwest::Error),

    #[error("HTTP {status} from {url}")]
    HttpStatus { status: u16, url: String },

    #[error("no CDN hosts configured")]
    NoHosts,

    #[error("MD5 mismatch: expected {expected}, got {actual}")]
    Md5Mismatch { expected: String, actual: String },

    #[error("range request not honored: server returned {0} bytes")]
    RangeNotHonored(usize),

    #[error("config is not valid UTF-8: {0}")]
    Utf8(#[from] std::string::FromUtf8Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}
