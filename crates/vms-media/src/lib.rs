#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
pub fn init() -> Result<(), String> {
    gstreamer::init().map_err(|e| e.to_string())
}
