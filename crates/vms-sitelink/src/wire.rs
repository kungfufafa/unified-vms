use std::io;

/// Why the hub turned a peer away, as both ends read it on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("the pairing code is not known or was already used")]
    UnknownCode,
    #[error("the pairing code has expired")]
    Expired,
    #[error("the site is offline")]
    Offline,
    #[error("the hub could not read the request")]
    BadRequest,
}

#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    #[error("hub refused: {0}")]
    Refused(Refusal),
    #[error("hub sent an unexpected reply")]
    Protocol,
    #[error(transparent)]
    Io(#[from] io::Error),
}
