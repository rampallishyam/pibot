use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("not found: {0}")]
    NotFound(String),
    #[error("already exists: {0}")]
    AlreadyExists(String),
    #[error("invalid name '{0}' (1-32 chars, start with a letter, then letters, digits, _ or -)")]
    InvalidName(String),
    #[error("{0}")]
    BadPath(String),
    #[error("{0}")]
    Driver(String),
    #[error("{0}")]
    Message(String),
}
