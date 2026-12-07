//! Randomness from the operating system.

use ring::rand::{SecureRandom, SystemRandom};
use vms_domain::{VmsError, VmsResult};

/// Fills `buf` from the OS random number generator.
pub(crate) fn fill_random(buf: &mut [u8]) -> VmsResult<()> {
    SystemRandom::new()
        .fill(buf)
        .map_err(|_| VmsError::Internal("the system random number generator failed".into()))
}
