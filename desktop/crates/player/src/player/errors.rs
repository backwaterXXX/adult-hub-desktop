//! Error type shared by every player module.

#[derive(Debug)]
pub enum PlayerError {
    Library(String),
    Mpv(String),
    InvalidArgument(String),
}

impl std::fmt::Display for PlayerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Library(message) => write!(f, "cannot load libmpv: {message}"),
            Self::Mpv(message) => write!(f, "libmpv error: {message}"),
            Self::InvalidArgument(message) => write!(f, "invalid player argument: {message}"),
        }
    }
}

impl std::error::Error for PlayerError {}

pub type Result<T> = std::result::Result<T, PlayerError>;
