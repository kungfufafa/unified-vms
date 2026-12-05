# Vendored crates

- `xattr` 0.2.3 (MIT/Apache-2.0): `src/sys/mod.rs` defines `ENOATTR` as `ENODATA` on Linux, which libc 0.2.190 removed.
  Drop this patch once gpui depends on xattr 1.x.
