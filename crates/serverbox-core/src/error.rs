// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only

use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("docker error: {0}")]
    Docker(#[from] bollard::errors::Error),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("config error: {0}")]
    Config(String),

    #[error("addon error: {0}")]
    Addons(String),

    #[error("image pull failed: {0}")]
    Pull(String),

    #[error("rcon error: {0}")]
    Rcon(String),

    #[error("steam api error: {0}")]
    Steam(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::Error;

    #[test]
    fn display_formats_user_visible_messages() {
        assert_eq!(Error::Config("bad".into()).to_string(), "config error: bad");
        assert_eq!(Error::Addons("bad".into()).to_string(), "addon error: bad");
        assert_eq!(
            Error::Pull("bad".into()).to_string(),
            "image pull failed: bad"
        );
        assert_eq!(Error::Rcon("bad".into()).to_string(), "rcon error: bad");
        assert_eq!(
            Error::Steam("bad".into()).to_string(),
            "steam api error: bad"
        );
        assert_eq!(Error::NotFound("x".into()).to_string(), "not found: x");
        assert_eq!(
            Error::InvalidInput("x".into()).to_string(),
            "invalid input: x"
        );
        assert_eq!(Error::Other("x".into()).to_string(), "x");
    }
}
