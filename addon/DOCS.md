# MultiSendSpin

Turns every sound card of your Home Assistant computer into a Sendspin player for Music Assistant.
Needs Music Assistant 2.11.2 or later.

## Set up

1. Start the add-on and open its web interface from the sidebar.
2. Follow the wizard, or choose **Add Player** and pick an output for each room.
3. The players appear in Music Assistant within a minute. Group them there to play in several rooms.

A card with 5.1 or 7.1 outputs can serve several rooms: choose its surround profile under
**Settings → Sound cards**, then create one zone per room with **Zones → Split sound card**.

[The guide](https://github.com/rtreichl/MultiSendSpin/blob/main/docs/guide.md) explains rooms, relays and line-in in detail,
and helps when something does not work.

## Options

| Option | Default | Meaning |
|---|---|---|
| `log_level` | `info` | `debug`, `info`, `warning` or `error` |
| `reset_sinks` | `true` | Suspends and resumes each sound card once at the start. Some cards accept audio but stay silent without it. |

## Relay boards

Amplifiers can be switched with USB relay boards (FTDI, HID, Modbus and LCUS) or the GPIO of a Raspberry Pi, see
**Relays**. All relays are off when the add-on starts and ends, unless you choose otherwise there.
Adding a board switches all of its relays off. Never connect 12 V to a GPIO pin.
After a crash, the relays go off when the add-on starts again. Switch on **Watchdog** so that this happens by itself.

## Line-in

1. Add the input under **Line-in sources** with the [public key of your Sendspin server](../docs/guide.md#play-a-turntable-or-another-line-in). If it is missing, choose a sound card profile with an input.
2. Open the setup of the new device in Music Assistant and choose **Connect unpaired with audio input**.

With **Start by itself**, the input is recorded all the time to notice when music plays. Audio is sent only while Music
Assistant plays it. Switch on the automatic start in Music Assistant, too.

If Music Assistant replaces its server key, choose **Set server key** and enter its new public key from a trusted source.
Do not add a microphone.

## MQTT

Enter your MQTT broker under **Settings → Home Assistant (MQTT)**, `localhost` for the Mosquitto add-on, with a Home Assistant user that
you create only for this. Home Assistant then
finds a device "MultiSendSpin" with a restart button, the version, every relay and what is wrong with players and relay
boards. Restrict publish access to the command topics to trusted clients. A broker on another machine requires TLS and a
certificate trusted by the add-on. The loopback connection to the local Mosquitto add-on continues to use TCP.

## Good to know

- The add-on has settings of its own. It does not take over those of "Multi-Room Audio Controller". Do not run both
  at the same time, they would use the same outputs.
- Open the web interface from Home Assistant's sidebar. The previous direct-access password option is no longer used.
- The web interface follows the language of your browser. **Settings → Language** changes it.
- Volume buttons on USB devices are not supported.
