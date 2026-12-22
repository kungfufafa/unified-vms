# Vendored crates

- `xattr` 0.2.3 (MIT/Apache-2.0): `src/sys/mod.rs` defines `ENOATTR` as `ENODATA` on Linux, which libc 0.2.190 removed.
  Drop this patch once gpui depends on xattr 1.x.
- `tiny_http` 0.12.0 (MIT/Apache-2.0), without its tests, examples and benches: `src/util/task_pool.rs` starts a thread
  when queued connections already claim every idle one. Before, one idle thread could be counted for several connections
  that arrived together, and the extra ones got no answer until another connection closed. The gateway test
  `connections_opened_together_are_all_answered` covers it. Drop this patch once a release has the fix.
