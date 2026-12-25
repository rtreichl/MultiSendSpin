# MultiSendSpin

Turns one Linux computer with several sound card outputs into several [Sendspin](https://www.sendspin-audio.com) players for
[Music Assistant](https://www.music-assistant.io), one per room, all in sync. A Rust rewrite of
[Multi-SendSpin-Player-Container](https://github.com/chrisuthe/Multi-SendSpin-Player-Container) with the same web
interface.

- One player per sound card, or per zone of a 5.1 or 7.1 card
- Switches amplifiers with relay boards when a room plays
- Sends a line-in, such as a record player, to Music Assistant
- Finds sound cards again after unplugging and continues the music

Needs Music Assistant 2.11.2 or later, on amd64 or arm64 (Raspberry Pi 4 and 5).

## Set up with Docker

No image is published yet, so build it first. This also works on another computer:

```bash
docker build -t multisendspin -f docker/Dockerfile .                            # for this computer
docker build -t multisendspin:arm64 --platform linux/arm64 -f docker/Dockerfile . # for a Raspberry Pi
```

To move an image to another computer, use `docker save IMAGE | gzip > image.tar.gz` here and `docker load -i image.tar.gz`
there. Rename the one for the Raspberry Pi there with `docker tag multisendspin:arm64 multisendspin`.

Copy [docker/docker-compose.yml](docker/docker-compose.yml) into a folder of its own and run `docker compose up -d`.
Then open `http://HOST:8096` and follow the wizard. The program starts again with the computer. Its settings are in
`mss-config` next to the compose file.

GPIO needs another line in the compose file, see the comments there.

**Coming from the C# version?** Copy its config folder to `mss-config`. The settings are read as they are, but Music
Assistant sees the players as new ones. Go through your output delays: this version plays about 35 ms later than the
old one, exactly on the server's schedule.

## Home Assistant add-on

[addon/](addon/) has the add-on, but it cannot be installed before an image is published: `addon/config.yaml` then needs
an `image:` line, and the repository a `repository.yaml`. Its documentation is in [addon/DOCS.md](addon/DOCS.md).

## Known limits

- **No password by default.** Everybody in your network can use the web interface and its API, and switch relays with it.
  Set `WEB_PASSWORD` in the compose file to change that. It travels unencrypted, so choose one that you use nowhere else.
- **Unverified first contact.** Connections are encrypted, but the library cannot pair with a PIN yet. Somebody in your
  network could pretend to be Music Assistant when you add a line-in. Afterwards a line-in only accepts that same server.
  Do not add a microphone.
- **Line-in** starts by itself only if you switch that on. It then records all the time to notice when music plays. How
  loud music must be is a guess so far.
- **FLAC with 48 kHz** is the default. Higher rates can be chosen per player and need more memory.
- Not supported: MQTT and volume buttons on USB devices.
- Tested on real hardware: a USB sound card with 7.1 outputs, an FTDI relay board and Music Assistant on a Raspberry Pi.
  Only simulated: HID, Modbus, LCUS and GPIO relays, line-in and the add-on.

## Development

Everything runs in containers, only Docker and Bash are needed.

```bash
bash tests/check.sh                                        # format, lints, unit and UI tests
docker build -t multisendspin -f docker/Dockerfile . && bash tests/image.sh
docker build -t mss-test -f tests/audio/Dockerfile .       # needed by the tests below
bash tests/addon.sh                                        # as a Home Assistant add-on
bash tests/audio/recovery.sh && bash tests/audio/zones.sh  # unplugging, crashes, zones
bash tests/audio/line_in.sh                                # run it alone, it measures time (about a minute)
bash tests/triggers/run.sh                                 # relay boards on a simulated USB bus
docker run --rm -e MOCK_HARDWARE=true -p 8096:8096 multisendspin # web interface without sound cards
```

The design and the results of each phase are in [docs/](docs/design.md) (German). `vendor/` has patched copies of
`sendspin-rs` and `cpal`, the changes are listed in the `UPSTREAM.md` files there.

## License

MIT, see [LICENSES.md](LICENSES.md) for the parts from other projects.
