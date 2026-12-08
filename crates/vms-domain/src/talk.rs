//! Talking to a device: how the sound of this computer's microphone is sent.

/// How a device wants the sound: G.711 at 8000 samples a second, one channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TalkCodec {
    /// G.711 µ-law.
    G711U,
    /// G.711 A-law.
    G711A,
}
