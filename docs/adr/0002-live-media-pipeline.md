# ADR 0002 — Live media pipeline and resource policy

Status: accepted (PR-02)

## Decision
- Pipeline: `rtspsrc (TCP preferred, latency 200 ms) ! decodebin ! videoconvert ! videoscale ! videorate ! appsink(BGRA, max-buffers=1, drop=true, sync=false)`.
- One worker thread per tile. The latest decoded frame is kept in a single slot with a generation
  counter; replacing an unread frame increments `frames_dropped`. Memory per tile is bounded to one frame.
- Output is capped per grid: 1×1 → ≤1920×1080 @25 fps (main stream); 2×2 → ≤960×540 @15 fps and
  3×3 → ≤640×360 @12 fps (sub-stream preferred, main as fallback). This follows PRD §4.6 resource rules.
- No data for 5 s marks a session `Stalled`; errors are classified (`AuthFailed`, `Unreachable`, `Timeout`,
  `DeviceLimit`, `UnsupportedCodec`, …) and retried with exponential backoff (1 s → 15 s, ×2, ±20 % jitter,
  12 attempts) before going `Offline`. Authentication failures are not retried.
- Decoding currently uses CPU (`decodebin` picks software decoders on this VM). D3D11/NVDEC decode is a
  follow-up that needs a GPU driver on the target machine.
