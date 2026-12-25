# Upstream

- Repository: https://github.com/Sendspin/sendspin-rs
- Commit: `524d5d2877161250caf15c2140e66cc05abdb662` (head of pull request 125, not merged when copied)
- License: MIT OR Apache-2.0 according to `Cargo.toml`; upstream ships the Apache-2.0 text in `LICENSE`
- Left out: `docs/`, CI files

Local changes, each marked "Local change":

- `SyncedPlayer::stats()` in `src/audio/synced_player.rs` returns sync error, corrections,
  underruns and queue length. Upstream only writes them to the debug log.
- `ClockSync::estimate()` in `src/sync/clock.rs` returns offset, uncertainty and drift.
- The `source@v1` role, tested in `tests/source_role.rs`: `.source()` in the builder,
  `WsSender::{set_source_signal, start_source, end_source, send_source_audio}`, the messages
  `client-stream/start` and `client-stream/end`, `source` in `client/state` and `server/command`.
  The struct literals in existing tests got the new field. There is no pairing, so the
  application must decide when to obey `start` and must send `client-stream/end` when the role or
  the playback activity is taken away. Audio that is still queued then is dropped.
