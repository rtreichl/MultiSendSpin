# Remaining phases of version 1

**Spec:** `docs/design.md` (phases 3 to 5). The spec wins where this plan and the spec disagree.

**Goal:** other relay boards, line-in and an image of our own, so that version 1 is complete.

**Global constraints**
- Nothing is pushed, published or installed on the user's host.
- Saved files of the C# version stay readable; board ids are derived like there.
- New behavior starts with a failing test. Hardware that the test kernel cannot simulate is named as untested in the docs.
- Test command of every task: `bash tests/check.sh` (rustfmt, clippy, unit tests of the program and of `vendor/sendspin`, UI tests).

### Task 1: Image for Docker

**Produces:** `docker/Dockerfile`, `docker/docker-compose.yml`, `tests/check.sh`, `tests/image.sh`; image `multisendspin:latest` that later end-to-end tests use.

- [ ] Write `tests/image.sh`: starts the image with a null sink, checks `/api/health`, web UI, config folder, HEALTHCHECK command, end within 10 s on `docker stop`, and the compressed size. Run it. Expected: fails, no image.
- [ ] Write the multi-stage Dockerfile on `debian:trixie-slim` for amd64 and arm64 (cross-compiled). Program path `/usr/local/bin/multisendspin`, UI in `/app/wwwroot`.
- [ ] Write the compose file with the flags of `tests/audio/dac-test.sh`, `restart: unless-stopped` and `./mss-config:/app/config`.
- [ ] Run `tests/image.sh`. Expected: all checks pass, compressed size at most 100 MB.
- [ ] Commit.

### Task 2: Driver seam and USB HID relays

**Produces:** `enum Port`, `enum Driver` with `set(channel_count, wanted, changed) -> Result<Option<warning>>` in `src/triggers/mod.rs`; `src/triggers/hid.rs`.

- [ ] Failing unit tests: feature report bytes, channel count from the product name, serial from the report, id by path hash (golden value from `md5sum`).
- [ ] Failing simulation: `tests/triggers/run.sh` with a HID board next to the FTDI board: found, switched, unplugged, returns, all off at SIGTERM.
- [ ] Implement with USB control transfers. The serial is read once per plugging. Expected: both pass.
- [ ] Commit.

### Task 3: Modbus and LCUS relays

**Consumes:** `Port`, `Driver` of task 2. **Produces:** `src/triggers/serial.rs`.

- [ ] Failing unit tests: all frames of `RelayProtocolTests.cs`, ids by port hash, probing and switching against a simulated board on a pseudo terminal, also a board that does not answer.
- [ ] Implement. Ports are only probed when somebody searches for boards; a configured board is recognized by its id. Expected: pass.
- [ ] Commit.

### Task 4: GPIO relays

**Consumes:** `Port`, `Driver` of task 2. **Produces:** `src/triggers/gpio.rs`, `GpioSettings` in `src/config.rs`.

- [ ] Failing unit tests: rules of `GpioRelayBoardTests.cs` (header chip, polarity, channel order, invalid wiring, line used twice, survives a restart), JSON `activeLow` and YAML `active_low`.
- [ ] Implement, remove the last "not supported" answers and their entries in `INTENDED` of the contract test. Expected: unit tests and `contract.py check` pass.
- [ ] Commit, update `docs/phase3.md`.

### Task 5: `source@v1` in the library

**Produces:** in `vendor/sendspin`: `.source(SourceState)` in the builder, `WsSender::start_source(SourceFormat)`, `end_source()`, `send_source_audio(timestamp, &[u8])`, `set_source_signal(Signal)`, `Message::ServerCommand` with `source`.

- [ ] Failing library tests: JSON shape of all messages, binary layout (type 12, big-endian time), builder lists the role, first state carries `source` after the clock is synchronized, state is sent again when the role is activated later, order of start, audio and end.
- [ ] Implement, note the change in `UPSTREAM.md`. Expected: library tests pass.
- [ ] Commit.

### Task 6: Line-in

**Consumes:** the API of task 5. **Produces:** `src/line_in.rs`, `src/audio/capture.rs`, `src/api/line_ins.rs`, changed `wwwroot/js/line-ins.js`, `tests/audio/line_in.sh`.

- [ ] Failing tests: monitors are no inputs, saved file of the C# version is read, duplicate and invalid entries are refused, contract calls for `/api/line-ins`.
- [ ] Failing end-to-end test with aiosendspin: connected without approval → status asks for it; approved → audio arrives, matches the input, capture time is right within 5 ms; stop and start again; input disappears → never another input; no non-compliance in the server log.
- [ ] Implement, UI shows the approval step and the warning instead of a PIN. Expected: pass.
- [ ] Commit, write `docs/phase4.md`.

### Task 7: Add-on and CI

**Produces:** `addon/` (config.yaml, apparmor.txt, DOCS.md, translations, icons), `.github/workflows/ci.yml`.

- [ ] Failing test in `tests/addon.sh`: the image in add-on mode with a fake Supervisor and a PulseAudio socket at `/run/audio` answers on the ingress port and leaves no modules behind.
- [ ] Metadata with an own slug, without MQTT. CI runs `tests/check.sh` and builds both architectures, without any publishing step.
- [ ] Commit.

### Task 8: README and measurements

- [ ] Measure image size, memory and CPU like in phase 1, repeat the sync test and the recovery test on our image. Expected: goals of the spec are met or the miss is stated.
- [ ] README with setup for Docker and the add-on and known limits, `docs/phase5.md`.
- [ ] Commit.

## Closing checks

- [ ] `bash tests/check.sh`, `tests/image.sh`, `tests/triggers/run.sh`, `tests/audio/zones.sh`, `tests/audio/recovery.sh`, `tests/audio/line_in.sh`, contract test. Expected: all pass on the final commit.

## Review focus

- Relays: a wrong channel or polarity, relays that stay on after the end, probing of foreign serial devices.
- Line-in: audio sent without permission or from another input than the chosen one, growing queues when the network stalls.
- Unplugging and coming back while music plays.
