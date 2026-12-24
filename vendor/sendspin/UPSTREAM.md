# Upstream

- Repository: https://github.com/Sendspin/sendspin-rs
- Commit: `524d5d2877161250caf15c2140e66cc05abdb662` (head of pull request 125, not merged when copied)
- License: MIT OR Apache-2.0 according to `Cargo.toml`; upstream ships the Apache-2.0 text in `LICENSE`
- Left out: `docs/`, CI files

Local changes, each marked "Local change":

- `SyncedPlayer::stats()` in `src/audio/synced_player.rs` returns sync error, corrections,
  underruns and queue length. Upstream only writes them to the debug log.
- `ClockSync::estimate()` in `src/sync/clock.rs` returns offset, uncertainty and drift.
