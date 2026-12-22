# Dahua and Imou P2P audit

This audit covers the serial number connection in `crates/vms-vendors/src/p2p.rs` and
`crates/vms-vendors/src/p2p/`. Every test named here runs against a synthetic service and
device on loopback (`p2p/fake.rs`). No test reaches a vendor service. The live tests stay
ignored and were not run for this audit.

Status values:

- **implemented**: the code does it and a loopback test proves it.
- **incomplete**: the code does part of it, or none.
- **depends on an external service**: the code does its part, and the outcome rests on the
  Easy4IP service or the device.
- **unverified**: the code does it, and only a real device or network can prove it.

Function names below are in `crates/vms-vendors/src/p2p.rs`, `p2p/handshake.rs` (service, punch
and relay) and `p2p/ptcp.rs` (the session). Tests are in `p2p/tests.rs`.

| Function | Status | Evidence | What would verify it |
| --- | --- | --- | --- |
| Host service profile | implemented | `p2p_available`, `load_p2p_profile`, `save_p2p_profile`. Tests `missing_or_incomplete_profile_cannot_start_a_vendor_session`, `a_saved_profile_can_start_p2p_and_an_unusable_one_is_not_kept`, `an_unprovisioned_host_opens_no_tunnel` | Nothing more. An unprovisioned host opens no tunnel and no listener. |
| Service lookup (`/probe/p2psrv`, `/online/p2psrv`) | depends on an external service | `connect`, `Handshake::request`. Tests `a_silent_service_is_reported_at_the_first_stage`, `lost_service_answers_are_asked_again_without_leaving_the_direct_path` | `live_device_is_reached` with a provisioned host identity. |
| Lost service request or answer | implemented | `Handshake::answer` asks again after a third of the step, twice at most. Tests `lost_service_answers_are_asked_again_without_leaving_the_direct_path`, `a_lost_channel_answer_is_asked_again_in_the_same_attempt` | Nothing more on loopback. |
| Late or repeated service answers | implemented | `Handshake::read_within` skips answers to earlier requests by CSeq. Test `an_answer_to_an_earlier_request_is_not_taken_for_the_next` | Whether the real service always echoes CSeq. Answers without one are still taken. |
| Device online check (`/online/p2psrv`, `/probe/device`) | depends on an external service | `connect` ends early when either answer refuses the serial. Tests `an_unknown_serial_is_reported_as_offline`, `a_device_that_goes_away_mid_stream_comes_back_for_the_next_connection` | `live_service_answers_for_a_serial_no_device_has`. |
| Encrypted device info (`/info/device`) | implemented | `device_info`. Test `device_info_is_decrypted_and_garbage_means_no_info` | A real device's answer decrypted with the provisioned info key. |
| Channel request without device sign-in | implemented | `connect`. Test `a_device_without_channel_sign_in_needs_no_password_for_the_tunnel` | `live_device_is_reached` on a device that wants no password. |
| Channel request with device sign-in | unverified | `password_key`, `encrypt_address`, `device_auth`. Tests `password_hash_address_encryption_and_sign_in_match_the_reference`, `a_device_that_asks_for_the_password_is_reached_directly`, `a_device_with_an_empty_salt_is_signed_in_without_one` | `live_streams_are_described` with a device password. The reference values come from reverse engineering, not from a vendor document. |
| Hole punch | unverified | `punch`. It takes only bit-inverted STUN as the device's answer. Tests `hole_punch_addresses_are_bit_inverted`, `a_device_that_asks_for_the_password_is_reached_directly`, `an_answer_to_an_earlier_request_is_not_taken_for_the_next` | `live_device_is_reached` from behind a home router, with the report's route reading `direct`. |
| Relay fallback | depends on an external service | `connect`, `Tunnel::handshake`. Tests `the_relay_carries_the_session_when_the_hole_punch_gets_no_answer`, `a_punched_path_that_carries_nothing_moves_the_tunnel_to_the_relay` | A live session with direct UDP to the device blocked, with the route reading `relay`. |
| NAT types that cannot be punched | depends on an external service | The relay carries these. Same tests as the relay fallback | A device behind carrier-grade or symmetric NAT on both ends. |
| Direct link setup | implemented | `Link::exchange` sends each signing body again while no answer comes, three times in all. The last body goes out through the session, which repeats it until the device has it. Test `a_lost_setup_body_is_sent_again_on_the_direct_path` | A direct session with a real device over a lossy network. |
| PTCP sequencing | implemented | `Counters::accept`, `Flow::receive`. Test `ptcp_counts_bytes_and_packets_like_the_reference` | A long live session whose offsets keep matching the device's. |
| Acknowledgement | implemented | `Flow::receive` asks for an answer to each body. Tests `lost_repeated_and_reordered_packets_arrive_intact`, `several_connections_share_the_session_at_once` | Nothing more on loopback. |
| Resend | implemented | `Flow::resend`, with a growing wait and an end after ten tries. Test `lost_repeated_and_reordered_packets_arrive_intact` | A live session on a lossy link. Only the oldest unacknowledged body is sent again per tick. |
| Out-of-order and duplicate data | implemented | `Flow::receive` holds up to 512 bodies ahead and drops repeats. `Counters::accept` drops repeats while the link is set up. Tests `lost_repeated_and_reordered_packets_arrive_intact`, `a_link_where_every_datagram_arrives_twice_carries_the_stream` | Nothing more on loopback. |
| Back-pressure | implemented | `Session::payload` waits while 256 KiB is unacknowledged. `Session::deliver` cuts off a player that is 8 MiB behind, and the others go on. Tests `a_device_that_stops_acknowledging_holds_up_the_sender`, `a_reader_that_stopped_reading_is_closed_and_the_others_go_on` | Nothing more on loopback. |
| Heartbeats and silence detection | implemented | `Session::run` sends the heartbeat, and silence ends the session. Test `a_device_that_goes_away_mid_stream_comes_back_for_the_next_connection` | A live device unplugged mid-stream. |
| Multiple TCP realms | implemented | `Session::carry`, one realm per connection, each with an id no other one has. Test `several_connections_share_the_session_at_once` | A recorder asked for many channels at once. |
| Reconnect after a dead session | implemented | `Tunnel::session` sets up a new session for the next connection. Test `a_device_that_goes_away_mid_stream_comes_back_for_the_next_connection` | A live device that reboots. |
| Growing, capped wait between failed handshakes | implemented | `Failed::holds`. Test `failed_handshakes_wait_longer_each_time_and_a_success_resets_the_wait` | Nothing more on loopback. |
| Wrong-password lockout safety | implemented | `Failed::holds` holds a refused password until it changes. A signed request goes out once per attempt, and none goes out while the device's salt is unknown. Tests `a_refused_password_is_sent_once_until_it_changes`, `a_password_goes_out_once_per_attempt_when_its_answer_is_lost`, `a_password_is_not_sent_while_the_salt_is_unknown` | A device with a lockout counter. |
| Cancellation | implemented | `recv` and `Tunnel::lock_state` look at the cancel flag. Tests `a_cancel_stops_the_handshake_and_its_requests`, `discarding_a_draft_stops_its_handshake` | Nothing more on loopback. |
| Draft versus saved tunnels | implemented | `discard_p2p_draft`, `release_p2p`, `remove_tunnel`. Tests `discarding_an_unsaved_tunnel_releases_the_listeners`, `discarding_a_draft_ends_its_connections_and_session` | Nothing more on loopback. |
| Listener cleanup | implemented | `Tunnel::drop`, `Tunnel::serve`, `Tunnel::close`. Tests `discarding_an_unsaved_tunnel_releases_the_listeners`, `discarding_a_draft_ends_its_connections_and_session` | Thread counts are not measured. The tests prove the ports close and the session ends. |
| Distinct errors per stage | implemented | `connect` tells apart the service, an unknown serial or offline device, a refused sign-in, and a failed punch with a refused relay. `Session::run` reports a lost session as the `lost` stage. Tests `a_silent_service_is_reported_at_the_first_stage`, `an_unknown_serial_is_reported_as_offline`, `a_refused_password_is_sent_once_until_it_changes`, `a_device_that_goes_away_mid_stream_comes_back_for_the_next_connection` | Nothing more on loopback. |
| Diagnostics without secrets | implemented | `P2pReport`, `p2p_report`. The diagnostics file of the desktop app holds the report of each device, and `vms-doctor` writes it into its evidence. Test `the_report_holds_no_serial_address_username_or_key` | Nothing more on loopback. |
| Bounded waits | implemented | `Timing::LIVE`. Every handshake read has a deadline. Test `a_silent_service_is_reported_at_the_first_stage` | The longest attempt still waits about a minute, and a handshake makes up to four attempts. |
| Datagram reads with a time limit | implemented | `read_datagram` in `src/net.rs` waits with a peek and reads past "port unreachable" reports. Device discovery uses it too. Tests `a_read_that_times_out_as_a_datagram_arrives_loses_nothing`, `an_unreachable_port_does_not_block_later_datagrams` | Nothing more on loopback. |
| IPv6 | incomplete | `resolve` keeps IPv4 addresses only. The hole punch carries four address bytes, so the protocol as known has no room for IPv6 | A description of an IPv6 form of the punch, then a device reachable over IPv6 only. |
| H.265 | unverified | The tunnel carries RTSP bytes as they are, whatever the codec. The echo tests carry arbitrary bytes | `live_streams_are_described` with an H.265 camera, then playback. |
| Talk and PTZ over P2P | unverified | `ptz` and `talk` (Imou only) in `dahua_p2p.rs` go through the tunnel | `live_imou_is_moved_and_talked_to` with an Imou camera. The app offers talk over P2P for Imou cameras only. |

## Fixed in this audit

Each fix except the realm id has a test that fails without it. Undoing a fix made its test
fail every time.

- A late or repeated service answer was taken as the answer to the next request. Answers are
  now matched by CSeq.
- A repeated channel answer reached the punch socket and was taken as the device's punch
  answer. The punch now takes bit-inverted STUN only.
- `/online/p2psrv`, `/probe/device`, `/info/device` and the channel request were sent once.
  One lost datagram cost a whole attempt. They are now asked again on silence.
- One lost service answer moved the tunnel to the relay for good. Only a punched path that
  fails moves it now.
- On Windows a read that timed out as a datagram arrived could lose that datagram. The session,
  the handshake and the loopback connections now wait with a peek.
- Repeated datagrams while the link was set up corrupted the PTCP counters.
- A device that stopped acknowledging let the sender queue without bound.
- Discarding a draft left its session and connections running.
- A handshake could not be cancelled.
- A refused password was sent again on every connection. It is now held until it changes, and
  failed handshakes wait longer each time.
- An unknown serial and a lost session were not told apart from other failures.
- When `/info/device` got no answer, the password was signed with an empty salt. A salted device
  refused it, and the app reported a wrong password. No password goes out now in that case.
- A signed request whose answer was lost went out up to three times in one attempt. A device that
  counts wrong tries counted each copy. It now goes out once.
- On Windows one "port unreachable" report made every later read fail at once, which ended
  handshakes early and could end a session. It is now read past, in device discovery too.
- One lost body while the direct link was signed moved the tunnel to the relay. A lost last body
  left a session that carried nothing until it timed out. Both are now sent again.
- A player that fell 8 MiB behind kept its connection for another 15 seconds. It is now cut off
  at once.
- Two connections could get the same realm id.
- No program read the report. The diagnostics file and `vms-doctor` do now.
- The app sent packets to any address the service named, also inside the local network. It now
  accepts public addresses only. Test `a_service_cannot_send_the_app_to_an_address_that_is_not_public`.

## Open gaps

None of these stops a connection on loopback. The reason says why each one stays open.

- **Datagrams from any sender are taken.** A device on the same network as the app can answer from
  its local address instead of its public one. A filter on the address would break that case, and
  only a real network can show which addresses to allow. A forged datagram would need the right
  port and stream offset.
- **A check that a person starts sends a refused password once more.** This is on purpose. The
  person may have changed the password on the device.
- **PTCP repeats only the oldest unacknowledged body at a time.** What the app sends to a device is
  small, so this limits talk and commands on a bad link and not video.
- **IPv6 is not supported**, for the reason in the table.
- **The longest attempt waits about a minute.** It can be cancelled at any time.
- **The live tests were not run.** They need a [service identity](BLOCKERS.md#b5-p2p-by-serial-number-needs-a-service-identity) and a device.

## How to check

Run from the repository root in Git Bash:

```sh
source scripts/env.sh
cargo test --locked -p vms-vendors p2p
for i in $(seq 20); do cargo test --locked -p vms-vendors p2p; done
```

The live tests need the internet, a device and a provisioned host. Their doc comments in
`p2p/tests.rs` and `dahua_p2p.rs` give the environment variables.
