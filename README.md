# MultiSendSpin

Turns one Linux computer with several sound card outputs into several [Sendspin](https://www.sendspin-audio.com) players for
[Music Assistant](https://www.music-assistant.io), one per room, all in sync. A Rust rewrite of
[Multi-SendSpin-Player-Container](https://github.com/chrisuthe/Multi-SendSpin-Player-Container), with a web interface
based on the one from there.

![Players page with three rooms](docs/images/players.png)

- One player per sound card, or per zone of a 5.1 or 7.1 card
- Switches amplifiers with relay boards when a room plays
- Sends a line-in, such as a record player, to Music Assistant
- Finds sound cards again after unplugging and continues the music
- Shows on one page which sound card, output, relay and amplifier belong together
- Tells Home Assistant over MQTT about relays and faults, and can be restarted and updated from there
- Speaks English and German, on the phone and on the computer, light or dark

Needs Music Assistant 2.11.2 or later, on amd64 or arm64 (Raspberry Pi 4 and 5).

**[The guide](docs/guide.md)** explains rooms, relays and line-in, and helps when something does not work.

## Set up with Docker

Copy [docker/docker-compose.yml](docker/docker-compose.yml) into a folder of its own and run `docker compose up -d`.
On the Docker host, open `http://127.0.0.1:8096` and follow the wizard. If it has no screen, use
[an SSH tunnel](docs/guide.md#open-it-from-other-devices). The program starts again with the computer. Its settings are in
`mss-config` next to the compose file.

For access from other devices, use an HTTPS reverse proxy. If it runs on the same host, point it at `http://127.0.0.1:8096`.
If it runs on another device, set `TRUSTED_PROXY` and `WEB_PASSWORD`. The guide explains
[what the proxy has to pass on](docs/guide.md#open-it-from-other-devices). A plain Docker port mapping cannot reach the
container's loopback interface.

These settings go under `environment` in the compose file. Everything else is set in the web interface.

| Setting | Default | Meaning |
|---|---|---|
| `WEB_PORT` | `8096` | Port of the web interface |
| `WEB_PASSWORD` | none | Password for the web interface, with any user name |
| `TRUSTED_PROXY` | none | IPv4 address of a reverse proxy on another device. Only this device and the computer itself can then open the web interface. `any` lets in every device. Needs `WEB_PASSWORD` |
| `WEB_URL` | none | HTTPS URL of your reverse proxy to advertise to Home Assistant over MQTT |
| `MQTT_TLS` | `true` | `false` connects to an MQTT broker on another device without encryption |
| `LOG_LEVEL` | `info` | `debug`, `info`, `warning` or `error` |
| `RESET_SINKS` | `true` | Suspends and resumes each sound card once at the start. Some cards accept audio but stay silent without it. `false` switches it off |
| `BUFFER_SECONDS` | `30` | Audio kept in memory per player, 5 to 30 seconds in steps of 5. Only counts until you change the buffer in the web interface |

GPIO needs another line in the compose file, see the comments there.

**Coming from the C# version?** Copy its config folder to `mss-config`. The settings are read as they are, but Music
Assistant sees the players as new ones. Go through your output delays: this version plays about 35 ms later than the
old one, exactly on the server's schedule.

To update by hand, run `docker compose pull && docker compose up -d`.

## Home Assistant add-on

[![Add the MultiSendSpin repository to your Home Assistant](https://my.home-assistant.io/badges/supervisor_add_addon_repository.svg)](https://my.home-assistant.io/redirect/supervisor_add_addon_repository/?repository_url=https%3A%2F%2Fgithub.com%2Frtreichl%2FMultiSendSpin)

Press the button, or add `https://github.com/rtreichl/MultiSendSpin` as a repository in the add-on store. Then install MultiSendSpin. Its
documentation is in [addon/DOCS.md](addon/DOCS.md).

## Overview page

**Overview** shows how everything is connected: the program, sound cards and relay boards, outputs with their
channels and players, relays or GPIO pins, and the amplifiers. Green is in use, dashed red is missing. Select a box to
change it. Add `#setup` to the web interface URL to open the page directly.

![Overview page with sound cards, zones, relays and amplifiers](docs/images/overview.png)

## Home Assistant over MQTT

Enter the IP address of your MQTT broker under **Settings → Home Assistant (MQTT)**; names that end in `.local` do
not work. Home Assistant then finds a device "MultiSendSpin" by itself, if its MQTT integration uses the same broker:

| Entity | Meaning |
|---|---|
| Link on the device page | Opens the HTTPS URL set in `WEB_URL`. For the add-on, open the Home Assistant sidebar |
| Running, Version | Whether the program runs, and which version |
| Restart | Restarts the container. With Docker, it needs a restart policy such as `unless-stopped`, as in the compose file |
| Update | Shows new versions and installs them, see below. The add-on is updated by Home Assistant itself instead |
| Amp ROOM | Whether the relay of this amplifier is on |
| Amp ROOM always on | Holds the relay on, whatever plays |
| PLAYER problem, BOARD problem | On if the sound card, Music Assistant or the relay board is missing. The attribute `message` says what |

A problem is reported at once, also when Music Assistant only restarts. Let automations wait with `for: "00:01:00"`.

**Updates.** The program asks GitHub every six hours for a new version, but only while MQTT is switched on. To install one from
Home Assistant, the container needs access to Docker: remove the `#` before `/var/run/docker.sock` in the compose file.
**This gives the container full control over the computer.** Set `WEB_PASSWORD` as well. An update takes about a minute
without music. If the new version does not work, the old one comes back and **Update** says why in `message`. The container
`multisendspin-update` does this and removes itself afterwards. If the power fails meanwhile, it goes on after the restart.

Everybody who can write to the broker's command topics can restart, update and switch relays. Use a dedicated broker user
and restrict those topics to trusted clients. Remote brokers require TLS with a certificate valid for the configured host.
Use the broker's TLS port (usually `8883`). For a private CA, mount its PEM certificate and set `SSL_CERT_FILE` to that path
inside the container. `localhost` and literal loopback addresses continue to use local TCP. If your broker has no TLS,
`MQTT_TLS: "false"` in the compose file connects without it. **Anybody who can listen in your network can then read the
password of the broker and send commands.** The password is stored in the
private `mss-config/mqtt.yaml` file. Enter it again when the broker address or port changes.

## Languages

The web interface follows the language of the browser. **Settings → Language** changes it for this browser. The logs and
the names in Home Assistant are English.

To add a language:

1. Copy `wwwroot/translations/en.json` to a file named after the language, such as `fr.json`, and translate the values.
   Leave the keys and everything in braces, such as `{name}`, as they are. The `server` part has the messages of the program.
2. Add the language to `LANGUAGES` at the top of `wwwroot/js/i18n.js`.
3. Run `bash tests/check.sh`. It names every text that is missing or has other placeholders.

## Known limits

- **Local HTTP only.** Standalone Docker listens on loopback, or for other devices with `TRUSTED_PROXY`. Use an authenticated
  HTTPS reverse proxy for remote access, or use Home Assistant ingress with the add-on.
- **Line-in setup requires the Sendspin server public key.** Get it over a trusted connection and enter it before adding a source.
  Do not add a microphone.
- **Line-in** starts by itself only if you switch that on. It then records all the time to notice when music plays. How
  loud music must be is a guess so far.
- **FLAC with 48 kHz** is the default. Higher rates can be chosen per player and need more memory.
- Not supported: volume buttons on USB devices and players as MQTT entities (use Music Assistant for them).
- Tested on real hardware: a USB sound card with 7.1 outputs, an FTDI relay board and Music Assistant on a Raspberry Pi.
  Only simulated: HID, Modbus, LCUS and GPIO relays, line-in and the add-on.

## Development

Everything runs in containers, only Docker and Bash are needed.

```bash
bash tests/check.sh                                        # format, lints, unit and UI tests
docker build -t multisendspin -f docker/Dockerfile . && bash tests/image.sh
docker build -t mss-test -f tests/audio/Dockerfile .       # needed by the tests below
bash tests/mqtt.sh && bash tests/update.sh                 # Home Assistant over MQTT, updates in a Docker of their own
bash tests/addon.sh                                        # as a Home Assistant add-on
bash tests/audio/recovery.sh && bash tests/audio/zones.sh  # unplugging, crashes, zones
bash tests/audio/line_in.sh                                # run it alone, it measures time (about a minute)
bash tests/triggers/run.sh                                 # relay boards on a simulated USB bus
docker run --rm -e MOCK_HARDWARE=true --network host multisendspin # local web interface without sound cards
```

To publish a version, set it in `Cargo.toml`, `Cargo.lock` and `addon/config.yaml` and push a tag such as `v0.2.0`.

The design and the results of each phase are in [docs/](docs/design.md) (German).

### Libraries with changes

Two libraries come from forks, in the branch `multisendspin` with one commit per change. `Cargo.toml` names the exact commit.

| Fork | Starts at | Our changes |
|---|---|---|
| [sendspin-rs](https://github.com/rtreichl/sendspin-rs/compare/524d5d2...multisendspin) | pull request [125](https://github.com/Sendspin/sendspin-rs/pull/125), not merged yet | line-in, figures about playback and clock |
| [cpal](https://github.com/rtreichl/cpal/compare/e1612d5...multisendspin) | 0.18.2 | four fixes for PulseAudio |

To update one, in a clone of the fork with the original project as the remote `upstream`:

1. Tag the old state and push the tag, for example `multisendspin-0.18.2`. Older versions of this program are built from it.
2. Rebase the branch onto the new version, for example `git rebase --onto v0.19.0 v0.18.2 multisendspin`, and drop what
   upstream has by now. Push it with `--force-with-lease`.
3. Enter the new commit in `Cargo.toml` and run all tests above, also those with sound.

## License

[MIT](LICENSE). [LICENSES.md](LICENSES.md) lists the parts from other projects.
