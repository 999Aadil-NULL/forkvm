# M6 task 5 drafts (not built, not tested)

Written in session 6 while benchmarks ran; never compiled or run.

- `recover.rs.draft`: candidate replacement for `crates/forkvm-vmm/src/recover.rs`
  (ADR-007: `recover()` → `Recovery {nodes, quarantined, deleted, reclaimed_layers,
  reclaim_skipped}`, uncommitted-leftover deletion, quarantine + skipped reclaim,
  boot_id / `synced.json` guard, `sync_data`).
- `recover_test.rs.draft`: candidate `crates/forkvm-vmm/tests/recover.rs`, one test per
  crash point (a)–(h). It replaces the M5 test, which asserts the old behaviour B2.
- `conftest.patch`: SDK tests get a session-owned data root `$FORKVM_DATA/sdk-tests`
  (otherwise the legacy image base node without `boot_id` in `~/forkvm-data` would be
  quarantined and block reclaim, breaking the "1 layer" check).

Still to write for task 5: `node.json` gains `boot_id` (`Node::write_json`);
`Node::drop_node` removes `node.json` first; orchestrator uses `recover()`, calls
`sync_data` after creating an image base node and at clean shutdown, `/stats`
gains `quarantined_nodes`; `lib.rs` must make `recover` a `pub mod`.
Delete this directory when task 5 lands.
