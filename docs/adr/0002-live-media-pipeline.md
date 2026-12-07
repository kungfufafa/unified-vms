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
- Sign-in is guarded against device lockouts, for live view, playback and clip export alike, in
  `vms-media` (`preflight.rs`, `guard.rs`, `breaker.rs`, `reproof.rs`, `attempt.rs`). Connection
  checks and recording searches in `vms-application` report to the same record. The rules are
  below; what users see and what they should do is in
  [COMPATIBILITY.md](../COMPATIBILITY.md#lockouts).
- Decoding currently uses CPU (`decodebin` picks software decoders on this VM). D3D11/NVDEC decode is a
  follow-up that needs a GPU driver on the target machine.

## Sign-in guard
Left alone, GStreamer's rtspsrc answers every rejection by sending the saved password again (up to
about 8 times per stream) and answers a Basic challenge with the password in clear text. Hikvision
blocks this computer after a few wrong passwords (often 5), and Dahua locks the account for every
client. So a wrong or outdated saved password must reach a device as few times as possible, without
slowing a grid that opens with the right one.

### Each connection
- Pre-check (`preflight.rs`): before a stream signs in, OPTIONS and DESCRIBE go out without
  credentials. A device that offers only Basic gets no password. A device that closes the
  connection before it answers DESCRIBE is asked once more on a new connection; without an answer
  then, no password goes out and the session fails as unreachable (it retries later).
- Guard (`guard.rs`, on rtspsrc's `before-send` and `on-sdp` signals): until the stream description
  arrives, each request carries the password at most once. rtspsrc's repeat is cancelled and the
  session ends at once as an authentication failure, without reconnecting. Requests with Basic
  credentials are cancelled before and after the description. When the pre-check saw the device
  close the connection after a challenge, each method may go out once more: rtspsrc sends it again
  on a new connection, and that copy is the first the device reads. After the description nothing
  but Basic is guarded; a refusal of a later request fails that session alone and records nothing.
- A 403 is an access failure: it is permanent for the session and holds nothing back.
- An attempt dropped before it was polled (a tile closed right after the device answered) still
  reports what its guard saw.

### Each device (`breaker.rs`)
Sessions that sign in to the same device with the same password share an entry keyed by host
(trimmed, lower case, without IPv6 brackets), RTSP port, username and an HMAC of the password under a
random per-process key. It lives in process memory: restarting the app forgets it.

- One session at a time holds the check: it signs in, the others wait for its result with no
  deadline of their own (they end when their tile closes). A check held for 20 s (`PATIENCE`) is
  taken over by one waiting session; the others keep waiting.
- Once a stream description arrived, sessions that start within 10 s of it (`FRESH`) go straight on,
  while a session that got one still runs: a grid opens together. Otherwise one session checks
  first again, so a password changed on the device after the tiles closed is refused once.
- A stream is the URI's path and query, without host, credentials and fragment, and without the
  query parameters `starttime` and `endtime` (any case); other parameters stay, in order. Every time
  range of one recording is one stream; live view and replay of a camera are two.
- When the device refuses a session's password (Digest challenged again, or Basic asked for), the
  first rule that applies decides:
  1. A refusal already recorded stands: the device.
  2. A Basic demand, or a Digest refusal on a stream whose description arrived with this password
     (in video or a connection check): recorded for the device. Every waiting and later session
     fails at once without contacting it, and searches don't send the password.
  3. The stream was refused alone before, or any stream's description arrived with the password
     after this refusal: this stream alone (`Refused::Stream`, reported as "not found" with its own
     detail).
  4. A stream has worked with the password: the session re-proves (`reproof.rs`). Holding the
     check, it signs in once more to the stream described last (from video, or `note_proven` from a
     connection check), through the pre-check and the guard, takes rtspsrc to PAUSED (OPTIONS,
     DESCRIBE, maybe SETUP; never PLAY) and stops at the description. It has the attempt's timeout
     (live view: the connect timeout, 10 s by default; export: 10 s) and ends on stop. While it runs
     no session goes on `FRESH`, and other sessions' refusals wait for it.
     - Described: this stream alone, recorded (later sessions on it fail at once); `FRESH` restarts.
     - Refused (challenged again, or Basic): recorded for the device.
     - No answer (unreachable, timeout, other error, stopped): this stream alone, nothing recorded.
  5. No stream has worked: the device. Except the first refusal after `note_acceptance` (a check
     whose sign-in accepted the password while its video check was refused on the camera it
     checked): that stream alone, and the acceptance is used up until the next one.
- While sessions wait after a refusal on a stream that worked, a session on another stream lets
  one on a stream that worked check first, for 250 ms (`GRACE`); this also applies when the only
  stream that worked came from a connection check.
- `clear_rejections(host, port)` lifts the recorded refusal and the streams refused alone, for every
  username and password at that device. Streams that worked and the proof stay.
- So a password changed on the device reaches it at most twice through sessions that check it (the
  refused session and its re-proof), plus one per session that went on `FRESH` before the refusal
  and one per check taken over after 20 s. Any number of cameras or recordings the account may not
  open fail alone, each after one extra successful sign-in on its first refusal. After a password
  change while a recording plays, other times on that timeline send the old password once in total.
- `RtspAttempt::wrong_passwords` (and `SessionStats::wrong_passwords`) counts a session's sign-ins
  the device refused as a wrong password: its own when the refusal counts for the device, and a
  re-proof the device refused. Stream refusals, Basic and refusals the breaker answered don't count.

### Checks and searches (`vms-application`)
- Connection tests and checks send a password at most once per request and never retry. A refusal
  or a lock is recorded with `note_rejection`. A test or check that passes runs `clear_rejections`
  for the device, whatever its live video check found: the device's sign-in accepted the password,
  and a Basic-only video port is found again by the pre-check without sending it. It also reports
  what it proved: `note_proven` with `ProbeResult::verified_stream` (the URI, without credentials,
  of the main stream the live check got described after the device asked for credentials), or
  `note_acceptance` when the live check was refused on the camera it checked.
- `update_device` runs `clear_rejections` at the old and the new address when the password or the
  video address changed, or when it saves the result of a passing check of these values.
- Recording searches (`with_unrefused_context`) send nothing while `is_rejected`. A refusal or a lock
  is recorded. A plain 401 (no lock, no tries left reported) while `has_worked` is true is told apart
  by one `VendorAdapter::sign_in` (Hikvision `GET /ISAPI/System/deviceInfo`, Dahua
  `GET /cgi-bin/magicBox.cgi?action=getDeviceType`): accepted or 403, the search fails with
  `Device{AccessDenied}` "the account may not search this camera's recordings" and nothing is held
  back; refused or locked, that error is recorded; anything else is returned and nothing is held
  back. So a password changed on the device reaches it twice through a search, then never again.

### The desktop (`apps/desktop`)
The desktop keeps what it needs to show the hold and decide what **Check connection** does, per
device, while the app runs (also across sign-outs; a restart forgets it):
- What is held (`Refusals::held`) changes only on the device's own answer: a check always; video,
  a search or an export only while no refused sign-in is held. While a refused sign-in is held,
  vms-media and vms-application answer with a refused password themselves; the device row then
  shows the held refusal, so a lock stays a lock.
- **Check connection** opens **Edit connection** after a refused password and checks a lock again.
  A passing check (Ok, whatever its live video check found) lifts the hold of every device at that
  video address and reopens the device's refused tiles, and the tiles an edit's failed live check
  stopped when its own live check passed.
- An edit whose test passed but whose live video check failed stops the device's tiles ("Live video
  didn't pass the check"), except, when only the checked camera refused the account, the tiles that
  showed video signed in as the tested username: they reopen.
- A sub stream refused for the account alone isn't tried again on the main stream, except on EZVIZ,
  where it reads as a missing stream.
- The lockout count per host and username ("{n} wrong passwords from this computer", with a lockout
  line from 2) adds each wrong password a test or check got (a lock isn't counted), each video
  session's `wrong_passwords`, and one per search or export refusal that reached the device. A test
  that passes starts it again.

### Limits
- rtspsrc adds credentials after `before-send`. A device that accepts Digest and asks for Basic later
  in the same stream (in practice, someone tampering with the network) gets the password once in
  clear text.
- A tile stopped before rtspsrc read the device's answer to the password records nothing; the next
  session asks again.
- Right after the app starts there is nothing to re-prove with: a camera the account may not watch,
  opened first, or a refused search holds the password back from the whole device until a test or
  check passes or the password changes. In the desktop that means typing the password again in
  **Edit connection**, since **Check connection** opens it for a refused password.
- A re-proof without an answer reports a stream the account may not open, although the cause is
  unknown; nothing is recorded and the next open asks again.
- A stream counts as proven whenever its description arrives, even when the device never asked for
  credentials. A re-proof on such a stream passes whatever the password, so a changed password
  refused on another stream is put down to that stream.
- A search 401 that reports tries left or a lock holds the password back without a re-proof.
- The count misses sends the device may have counted: a search's or an export's re-proof (one
  counted where two were sent), a refusal put down to one stream after a re-proof got no answer, and
  the first refusal after an acceptance.
- Not checked on hardware: a device that answers a missing stream with a 404 carrying a challenge.
  rtspsrc answers it with the password again, so it reads as a refused password, or as a stream the
  account may not open once the password worked.
