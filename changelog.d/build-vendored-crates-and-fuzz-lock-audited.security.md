- CI now checks that the two vendored crates in `third_party/` are the
  upstream release (by its pinned sha256) plus the patches `PROVENANCE.md`
  lists, and audits the fuzz workspace's `Cargo.lock` like the engine's. The
  fuzz lock moves to the patched releases of `url`, `serde_json`, `cookie`,
  `quinn-udp` and `anyhow`.
