//! Inspect Windows images without opening a game session.
//!
//! Start with [`pe::PeFile`] for a file and [`signatures`] for byte patterns.
//! A pattern match alone cannot establish an executable build or a live binding.

pub mod pe;
pub mod signatures;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn error(message: impl Into<String>) -> Box<dyn std::error::Error + Send + Sync> {
    std::io::Error::other(message.into()).into()
}
