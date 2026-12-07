# ADR 0003 — Setup file for moving a setup to another computer

Status: accepted (spec v2)

## Context
A site gets a second computer, or a new computer replaces an old one. Adding every recorder again
means typing every device password again, and every typo counts toward the device's lockout. There
is no server or cloud account to sync through, so the setup has to travel as a file the user carries,
and it must work on a computer where Unified VMS was just installed.

ADR 0001 keeps device passwords in the OS password store and out of SQLite, logs, audit details and
Sentry. The setup file is the one place where they leave that store, so it gets its own format, rules
and threat model.

## Decision

### File format
A setup file is a 52-byte header followed by the ciphertext. The default name is
`unified-vms-setup-YYYY-MM-DD.uvms`. Files over 32 MiB (`MAX_SETUP_FILE_BYTES`) are refused before
they are read. Integers are little-endian.

| Bytes | Field |
|---|---|
| 8 | magic `UVMSETUP` |
| 2 | format version, 1 |
| 1 | key derivation, 1 = Argon2id version 0x13 |
| 4, 4, 4 | Argon2 memory in KiB, passes, lanes |
| 16 | salt |
| 1 | cipher, 1 = AES-256-GCM (ring) |
| 12 | nonce |
| rest | ciphertext and 16-byte tag |

- The 32-byte key is Argon2id of the passphrase (in canonical form, see below) and the salt. Export
  uses 64 MiB, 3 passes and 1 lane (`KdfParams::EXPORT`).
- Every header byte is authenticated as associated data. A changed header, ciphertext or tag fails to
  open.
- Each file gets a fresh random salt and nonce from `ring::rand::SystemRandom`. A fresh salt gives
  each file its own key, so a random nonce is safe.
- Opening checks the magic, the version, the length and the algorithm ids, then the Argon2 parameters
  against fixed caps: 1 to 8 lanes, 1 to 16 passes, at least 8 KiB per lane and at most 256 MiB.
  Argon2 runs only after that, so a crafted header can't make the app allocate more than 256 MiB.
- Errors: no magic gives "not a Unified VMS setup file"; a newer format version gives "setup file
  version {v} is newer than this app supports". Everything else, a wrong passphrase included, gives
  "wrong passphrase or damaged file". One message for both, so a file can't be used to tell a wrong
  passphrase from damage.

The plaintext is JSON:

```
{ "format": "unified-vms-setup", "version": 1, "app_version": "0.1.0", "schema_version": 2,
  "exported_at": "2026-12-06T08:00:00Z", "includes_passwords": true, "includes_users": false,
  "sites": [...], "areas": [...], "devices": [...], "channels": [...], "capabilities": [...],
  "groups": [...], "layouts": [...], "credentials": [...], "users": [...] }
```

- `schema_version` is the database schema of the exporting build. A file whose `version` or
  `schema_version` is newer than this build is refused with "This file was made by a newer version of
  Unified VMS". Unknown members are ignored.
- `credentials` holds `device_id`, `username` and `password` per device. `users` holds each account
  with its Argon2id password hash and its grants.
- `vms-application` (`setup.rs`) reads the file only through its own wire types, never straight into
  domain types, and every value goes through the domain checks (`validate_name`, `validate_host`,
  `validate_rtsp_path`, `Area::validate`, `User::validate`, `CameraGroup::validate`,
  `SavedLayout::validate`, `check_password_hash`).
- Limits: at most 1000 sites, devices, accounts, groups, layouts, credentials and capability lists;
  16384 cameras and 16384 areas; 1024 members per group; 16384 grants per account; layouts with as
  many slots as grid cells (at most 9); text up to 256 characters (host names 253); capability evidence
  up to 1 KiB; device usernames up to 64 characters and passwords up to 1024 bytes. Every id must be a
  UUID and unique in its list.
- A file that breaks a rule is refused with "The setup file is damaged ({part})", where part is one of
  contents, header, sites, areas, devices, channels, capabilities, groups, layouts, credentials or
  users. The message never repeats what the file holds. Export refuses a setup that import would
  refuse, so the app never writes a file it can't read back.

### Passphrase
- The export dialog shows a generated passphrase: 25 Crockford base32 characters (125 random bits)
  in five groups, such as `7G2KQ-M4XZT-0B9RW-HN3PC-V8SJE`. "Use my own passphrase" accepts 16 to 256
  printable ASCII characters and spaces. ASCII only, so it types the same on every keyboard and system.
- Canonical form, used for the key on export and on import: surrounding white space is trimmed. If
  what is left is exactly 25 Crockford base32 symbols, ignoring dashes, spaces and letter case (`O`
  counts as `0`, `I` and `L` as `1`), it becomes the grouped capital form. Anything else is only
  trimmed.
- So a generated passphrase opens however it is typed. A chosen passphrase that happens to be 25 such
  letters becomes case-insensitive too: `Correct Horse Battery Staple` gives the same key as
  `C0RRE-CTH0R-SEBAT-TERYS-TAP1E`.
- This rule is frozen for version 1 files. Changing it would make existing files impossible to open,
  so it can only change together with the format version.
- The app never stores the passphrase, and it can't be recovered.

### What goes in
- Always: sites (name, time zone), areas, devices (brand, name, address, web and video ports, HTTPS,
  time zone, kind, model, firmware, serial), cameras (number, name, area, on or off, stream paths),
  capability evidence, camera groups and shared layouts.
- "Include device passwords" (on by default, system owners only): the username and password of every
  device whose password this computer can read. Devices whose password can't be read are listed after
  the export.
- "Include user accounts" (off by default, system owners only): every account with its password hash,
  role, disabled flag and grants, and the accounts' personal layouts.
- Never: file paths, audit events, export jobs, settings, each account's "Last view", a device's
  password store reference (`credential_ref`), its clock offset and the time of its last check, and
  personal layouts when accounts aren't exported.

Export needs the ManageDevice permission and the signed-in account's own password ("Your account
password"; a wrong one gives "your account password is wrong"). Device passwords and accounts need the
system owner role ("only the system owner can export passwords or accounts"). Every export writes a
`setup.export` audit row with the choices, the counts and `sha256=`: the first 16 hex digits of the
SHA-256 of the file. A failed export is audited with its error. The dialog shows the same fingerprint
as "sha256 {prefix}". The desktop writes the file through a new temporary file next to the target,
readable only by the owner (mode 0600 on macOS and Linux), syncs it and renames it over the target.

### Import and merge rules
Opening a file is allowed on a computer without accounts (first run) or with ManageDevice. Opening
decrypts, checks and plans the import and writes nothing. The preview lists what will be created,
updated and skipped, site name clashes, address changes ("{name}: {old} → {new}") and accounts. Only
the account that opened the file can import it, and imports run one at a time. If the setup on this
computer changed after the file was opened, the import stops with "this computer's setup changed;
open the file again".

- Sites: the same id updates the local site with the file's name and time zone. A site with another id
  and the same name (letter case ignored) is added as "Name (2)", "Name (3)" and so on. With "Merge
  into the existing site with the same name" the file's rows go into the local site instead, which
  keeps its name and takes the file's time zone.
- Devices: the same id updates the local device with the file's name, site, address and descriptive
  fields. The clock offset and the time of the last check stay as they are here. A device with another
  id at an address already in use (host, letter case ignored, and web port; for EZVIZ the video port)
  is skipped with its cameras, and the preview names the device that uses the address.
- Device passwords: the file's password store reference is never used. A device's password always
  lives under `unified-vms/device/<id>`. The file's password is saved for new devices, devices without
  a saved password here and devices whose address changes. A device that keeps its address keeps its
  saved password unless "Use the file's passwords for devices already here" is on. A saved password
  stays only while the brand, host, web port, video port and HTTPS stay the same. When the address
  changes and the file has no password for the device, the saved one is deleted after the import, so
  it is never sent to the new address.
- Cameras: matched by device and camera number. A camera without a name in the file keeps its local
  name.
- Accounts: an account with the same id or username (letter case ignored) is kept exactly as it is
  here: role, password, grants and personal layouts. New accounts keep the file's id. Grants come only
  with new accounts. Grants over everything (`Global`) and grants that point at nothing are dropped and
  counted. On a computer with accounts, importing accounts needs ManageUsers, and an importer who
  isn't a system owner brings system owners in as administrators; the result says so.
- Groups and layouts: the same id with the same site (groups) or owner (layouts) updates the local row.
  When the id belongs to a group of another site or a layout of another owner here, the file's row is
  added with a new id. Members and slots resolve only through rows of the file; unresolved ones are
  dropped and counted. "Last view" layouts are never imported or overwritten. Personal layouts come
  only with a new account as owner.
- First run: importing accounts needs the username and password of an enabled administrator or
  system owner from the file ("Sign in with an administrator account from the file"), checked against
  the hash in the file. The app then signs that account in and audits it as `auth.login` with
  `source=setup-import`. Without accounts, the import finishes and the first account is created as
  usual ("Setup imported. Create the first account to finish"). If an account appears in between, the
  import stops with "an account was created meanwhile; sign in and import again".
- Order of writes: device passwords go to the OS password store first, with the previous values kept.
  Then one database transaction writes everything and the `setup.import` audit row. If it fails, the
  password store is put back. After the commit, dropped passwords are deleted and each new account gets
  a `user.create` audit row (`source=setup-import role=… grants=n`). A password store that forgets on
  restart takes no device passwords ("this computer can't store device passwords").
- After a signed-in import, the devices it moved to another address or gave the file's password lose
  their last check result, and their tiles open again with the new values. "Check connections ({n})"
  tests the devices whose password came from the file, one at a time, at most 64, and never on
  loopback, link-local, multicast or unspecified addresses. It skips a device whose saved password the
  device refused since (counted as failed); a device locked since is checked again, like Check
  connection does. A result for values that were edited meanwhile is dropped. A check that passes
  reopens the device's held-back tiles, like Check connection does.

### Threat model

**Someone who holds the file.** A lost USB stick, a shared folder, a mail attachment.
- Without the passphrase they see the header (format version and Argon2 parameters) and the file size.
  Everything else is encrypted. Each guess costs one Argon2id run with 64 MiB. A generated passphrase
  has 125 random bits. A chosen one has at least 16 characters but can be weaker.
- With the passphrase they get every device address and, when included, device passwords in plain
  text and account password hashes to attack offline.
- So: send the passphrase another way than the file. Delete the file after the other computer is set
  up; the export screen says "Delete the file after the other computer is set up". The app doesn't
  delete it, and deleting doesn't reach backups, sync folders or other copies. If the file and its
  passphrase may have leaked together, change the device passwords.

**Someone who writes or changes a file.** They know the passphrase, edit a file or make one, and get an
administrator to import it.
- Without the passphrase, any change makes the file fail to open.
- With it, the file can hold anything, so it is treated as untrusted input: the size cap before
  reading, the Argon2 caps before allocating, the limits above, the domain checks on every value (names
  without control, bidi or zero-width characters; hosts and stream paths without credentials) and fixed
  error texts.
- It can't reach secrets already on this computer. Its password store references are ignored. A saved
  password never follows a device to a new address. Existing accounts don't change. Grants over
  everything are dropped. Importers who aren't system owners get no new system owners.
- It can add devices at addresses of its choice. "Check connections" then sends the file's own
  passwords to the file's own addresses, never a password saved here, and never to loopback,
  link-local, multicast or unspecified addresses, so a file can't point the app at services on this
  computer.
- The preview shows every change before anything is written, and Enter does nothing on the preview
  when the import would overwrite anything.

**Other administrators.** Accounts with ManageDevice that aren't system owners.
- They can export sites, devices, cameras, groups and layouts, but not device passwords or accounts.
- They can import, but accounts only with ManageUsers, system owners only as administrators, and never
  over an account that exists here.
- Every export and import is in the hash-chained audit log with the file's fingerprint, so a file
  found later can be matched to its export. Failed exports are logged too, and so are failed opens
  and imports while someone is signed in.

**An unattended session.** Someone at a computer that was left signed in.
- Export asks for the signed-in account's password again.
- Import doesn't. Someone at an administrator's open session can import a file. There is no idle lock
  yet (follow-up), so people should lock the computer when they leave it.
- Passphrase and password fields are cleared when their dialog closes or once the secret is used, and
  signing out drops an opened file.

**The network.** Someone between this computer and the devices.
- The app never sends the file anywhere. Moving it is up to the user. The encryption protects it on
  any channel; the passphrase should travel on another one.
- Device passwords from a file are used like any saved password: HTTP and RTSP Digest (MD5), which
  never sends the password itself but lets someone who captures an exchange guess it offline. HTTPS
  works only with certificates from public authorities, and certificate pinning is a follow-up. Basic
  sign-in is never sent over plain HTTP.
- Live view, playback and clip export use GStreamer's rtspsrc, which on its own answers an RTSP
  Basic challenge when that is all it is offered. The app keeps the password from such a device:
  before a stream signs in it asks the device without a password, a device that offers only Basic
  gets none, and a request that already carries Basic credentials is cancelled. A device that asks
  for Basic only after it accepted Digest isn't caught (see
  [Lockouts](../COMPATIBILITY.md#lockouts)). The video check never answers Basic either.

**Sentry and logs.**
- Passphrases, device passwords and password hashes never go into error texts, status messages, logs,
  tracing fields, audit details, panic text or Debug output. `SecretString` prints `***`,
  `ExportResult` and `OpenedSetup` leave the file's bytes and passwords out of their Debug output, and
  `redact_text` masks `passphrase=` values. Setup file errors are fixed texts.
- Sentry gets events and logs at info level and above, scrubbed before sending
  (`apps/desktop/src/telemetry.rs`). The Sentry client has no crash-dump support, so process memory is
  never uploaded.

**Memory on this computer.**
- The derived key, the plaintext and Argon2's working memory are wiped after use.
- Not wiped: ring's expanded AES key schedule inside its key object; serde_json's scratch copy of a
  JSON string with escape sequences, such as a device password containing `"` or `\`; the generated
  passphrase as returned by `generate_passphrase`; and the text of input fields until the allocator
  reuses that memory. Anyone who can read this process's memory runs as the same user and can read the
  OS password store anyway, so this is accepted.

## Consequences
- A whole setup moves to another computer offline, in one file, without typing device passwords again.
- Whoever has the file and its passphrase has the device passwords. The export dialog says so and
  tells people to delete the file after use.
- The format has two versions: the envelope version in the header and `version` plus `schema_version`
  in the JSON. Older builds refuse newer files with a clear message instead of guessing.
- The canonical passphrase rule is part of format version 1.
- Accounts are never merged. An account that exists on both computers keeps its password and role
  here; password reset and user deletion are follow-ups.
- Evidence: `crates/vms-security/src/setup_crypto.rs` tests (round trip, wrong passphrase, every header
  byte authenticated, tampering, truncation, caps checked before Argon2, canonical form),
  `crates/vms-storage/tests/import.rs`, the `setup::tests` in `crates/vms-application/src/setup.rs` and
  `tools/vms-simulator/tests/setup_file.rs`. See [`docs/VERIFICATION.md`](../VERIFICATION.md).
