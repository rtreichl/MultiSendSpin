# Using MultiSendSpin

For everybody who has MultiSendSpin running and wants music in several rooms. To install it, see the
[README](../README.md) or, for the Home Assistant add-on, its [documentation](../addon/DOCS.md).

- [Set up the rooms](#set-up-the-rooms)
- [Switch amplifiers](#switch-amplifiers)
- [Play a turntable or another line-in](#play-a-turntable-or-another-line-in)
- [Open it from other devices](#open-it-from-other-devices)
- [When something does not work](#when-something-does-not-work)
- [Back up and restore](#back-up-and-restore)

## Set up the rooms

A **player** is a room in Music Assistant. It plays on an **output**: a whole sound card, or a **zone**, which is a part
of one. The wizard leads through all of this on the first visit. You can start it again under **Settings → Setup wizard**.

![Players page with three rooms](images/players.png)

### One room per sound card

1. Open **Players → Add Player**.
2. Enter the name of the room, choose the output and a low **Volume at startup**.
3. Switch on **Play on when the sound card is back**, if the music should go on by itself after the card was away.
4. The player appears in Music Assistant within a minute. Start the music there.

### Several rooms on one 5.1 or 7.1 card

A 7.1 card has four stereo jacks, so it can serve four stereo rooms, or up to eight in mono.

1. **Turn the amplifiers down.** After the next step, a player that uses the whole card may play from every jack.
2. Under **Settings → Sound cards**, open the card and choose a profile such as "Analog Surround 7.1 Output".
   Another profile replaces the outputs of the card, so players that use it stop until you choose a new output.
3. Under **Zones → Split sound card**, choose the card and one pair of channels per room. **Quick setup** creates the
   stereo pairs in one go. For a room with a single speaker, choose **Mono**: it gets left and right mixed.
4. Find out which jack belongs to which zone: select the loudspeaker symbol of a zone and listen.
   **The test tone ignores the volume of the player**, so start with the amplifier turned down.
5. Add a player for each zone, as above.

Choose the LFE channel last. Some cards send only the bass to it.

### All rooms in sync

Group the players in Music Assistant. If one room is late because its amplifier or its speakers take time, such as a TV
or a soundbar, open **Player Details** of that player and raise **Delay of the amp** until it fits.

## Switch amplifiers

A relay can turn on an amplifier when music starts in its room, and off again afterwards.

![Relays page with an amplifier board](images/relays.png)

1. Under **Relays**, switch on **Relay control** and choose **Add Relay Board**. **This switches all relays of the board
   off.** Boards with an FTDI chip and 4 relays come in two wirings: if the wrong relays switch, or only some of them, edit the
   board and choose the other model with 4 relays.
2. Find the right relay with **On** and **Off**.
3. Choose the zones it powers. It goes on when the first of them plays, and off after the last one stops.

| Setting | Meaning |
|---|---|
| On, Off | Switches the relay once. The music takes over again when it next starts or stops in its zone |
| Turn on after | Waits before the relay goes on. Leave it at 0, unless the amplifier must not go on for short sounds |
| Turn off after | Keeps the amplifier on during pauses, 60 seconds by default |
| Always on | Holds the relay on, whatever plays. Afterwards it goes off again after the time above, if nothing plays. It is forgotten when the program stops |
| When the program starts, When it stops | What all relays of the board do then. GPIO relays always start off |

- **Never assign the relay that powers the sound card itself.** Without power there is no sound card, so its player never
  plays and the relay never goes on. Choose **All on** for the start of the program instead, or keep the card powered.
- Never connect 12 V to a GPIO pin.

## Play a turntable or another line-in

1. On the **Players** page, open **Line-in sources** and add the input with the Sendspin server's public key. If the input
   is missing, choose a profile with an input under **Settings → Sound cards**.
2. Open the setup of the new device in Music Assistant and choose **Connect unpaired with audio input**.

Obtain the key on the trusted Music Assistant host, where the Sendspin endpoint is reachable on loopback. For a container,
run this in the Music Assistant container with its Python environment. Use the local Sendspin port if it differs from 8927.

```python
import asyncio
from aiohttp import ClientSession
from aiosendspin.noise import Identity

async def main():
    async with ClientSession() as session:
        async with session.ws_connect("ws://127.0.0.1:8927/sendspin") as socket:
            await socket.send_json({"type": "client/init", "payload": {
                "client_id": Identity.generate().peer_id,
                "version": 1,
                "suite": "25519_ChaChaPoly_SHA256",
            }})
            reply = await socket.receive_json(timeout=5)
            if reply["type"] != "server/init":
                raise RuntimeError("The server did not return its public key")
            print(reply["payload"]["server_id"])

asyncio.run(main())
```

Paste only the printed public key. Existing inputs with a saved key keep working. For an input that has no saved key, or
when Music Assistant replaces its key, choose **Set server key** and enter the key from the trusted host again.
**Do not add a microphone.**

## Open it from other devices

**Add-on:** open the web interface in Home Assistant, there is nothing to set up.

**Docker:** the web interface opens only on the computer itself. For your phone and other devices, the safest way
is a reverse proxy with HTTPS, such as nginx, Caddy or Nginx Proxy Manager.

**No screen on that computer, or the proxy does not work?** Run this on your own computer, with your user and the address of the
other one. While it runs, `http://localhost:8096` opens the web interface there:

```bash
ssh -L 8096:127.0.0.1:8096 USER@ADDRESS
```

**Without a proxy:** set `WEB_PASSWORD` and `TRUSTED_PROXY: "any"` in the compose file and run `docker compose up -d`. Every device
in your network can then open `http://ADDRESS:8096` with the password. The password is not encrypted, so use it nowhere else, and do
not make the port reachable from the internet.

**With a proxy:**

1. Set `WEB_PASSWORD` in the compose file.
2. If the proxy runs on another device, add its address, and nobody else gets in:

   ```yaml
   TRUSTED_PROXY: "192.0.2.5" # the address of the device with the proxy
   ```

3. Run `docker compose up -d`.
4. Point the proxy at `http://127.0.0.1:8096`, or from another device at `http://ADDRESS:8096`. It has to

   - pass on WebSockets,
   - keep the `Host` that the browser sends, with its port if that is not 443,
   - set `X-Forwarded-Proto` to `https` and `X-Real-IP` to the address of the visitor, whatever the visitor sends.

5. For the link on the device page in Home Assistant, set `WEB_URL` to the HTTPS address of the proxy.

- Between the proxy and this computer, the password of the web interface is not encrypted. Do this only in a network you trust.
- The health check `/api/health`, which also tells the version, answers everybody in the network when `TRUSTED_PROXY` is set.

**Coming from version 0.2.4 or earlier?** Those opened for the whole network and connected to MQTT brokers without TLS. Before you
install a newer version, also from Home Assistant, put `TRUSTED_PROXY`, and `MQTT_TLS: "false"` if your broker has no TLS, into the
compose file and run `docker compose up -d`. An update keeps these settings. Without them, the web interface and MQTT stay
closed afterwards, while music and relays go on.

## When something does not work

**Overview** shows at a glance what is missing: whatever is dashed and red is unplugged or does not
answer.

![Overview page with sound cards, zones, relays and amplifiers](images/overview.png)

| Problem | Likely cause | What to do |
|---|---|---|
| The player plays, but there is no sound | The amplifier has no power, or it is connected to another jack | Look at **Relays** whether its relay is on, then play the test tone of each zone |
| There is no sound from a card that accepts everything | Some cards stay silent until they are reset | Leave `RESET_SINKS` on, it is by default. Restart the program |
| **Sound card missing** | It is unplugged or has no power | Plug it into the same USB port. The player comes back by itself, and the music, too, if **Play on when the sound card is back** is on for this player |
| A sound card appears only after half a minute | It has the name of another card that is missing, and could be mixed up with it | Wait, or plug in the other card, too |
| The sound card has power and is still missing | Docker does not pass it on | Compare your compose file with [the current one](../docker/docker-compose.yml): `/dev/snd` and the rule for sound cards |
| A zone shows **Error** | The card has a profile without these channels | Choose the surround profile again, then **Reload** in the menu of the zone |
| **Looking for Music Assistant** | It is not running or in another network | Both need the same network, and Docker needs `network_mode: host`. Or enter **Server URL** in the player: `ws://ADDRESS:8927/sendspin` |
| The first second of the music is missing | The amplifier needs a moment after it gets power | Raise **Turn off after**, so that it stays on during pauses. **Always on** avoids it completely |
| The amplifier stays on after the music | **Turn off after** has not passed, or **Always on** is set | Wait for that time, then look at **Relays** |
| The relay board is not found | Another program or container uses it, or Docker does not pass it on | Stop the other program, for example the C# version. Then compare your compose file with the current one |
| One room is late | Its amplifier or speakers take time | Raise **Delay of the amp** for it |
| The sound stutters | The computer or the Wi-Fi is too slow | Choose FLAC with 48 kHz as the audio format |
| The web interface does not open from another device | Only the computer itself and `TRUSTED_PROXY` are let in | See [Open it from other devices](#open-it-from-other-devices). `docker logs multisendspin` names the address that was refused |
| The page opens through the proxy, but changes fail or the badge at the top says **Delayed** | The proxy does not pass on WebSockets, `Host` or `X-Forwarded-Proto` | Compare its settings with [this list](#open-it-from-other-devices) |
| MQTT does not connect to a broker on another device | The broker has no TLS, or its certificate is not trusted | Use its TLS port, usually 8883. Or set `MQTT_TLS: "false"`, see the [README](../README.md#home-assistant-over-mqtt) |
| Nothing appears in Home Assistant | Its MQTT integration uses another broker | Enter the same address under **Settings → Home Assistant (MQTT)**, as an IP address |

Still stuck? **Help → Diagnostics** downloads a report, and **Help → Logs** shows what happens right now. With Docker,
`docker logs multisendspin` has the same. Read both before you share them: the report leaves out IP addresses but names your
rooms and devices, and the logs contain addresses, too.
Problems can be reported on [GitHub](https://github.com/rtreichl/MultiSendSpin/issues).

## Back up and restore

**Add-on:** the backups of Home Assistant contain all settings.

**Docker:** all settings are in the folder `mss-config` next to the compose file. In that folder's parent:

```bash
sudo sh -eu -c '
  archive=$(mktemp ./mss-backup.XXXXXXXX.tar.gz)
  if tar czf "$archive" mss-config docker-compose.yml; then
    printf "%s\n" "$archive"
  else
    rm -f -- "$archive"
    exit 1
  fi
'
```

To restore, stop the program first, because it would overwrite the files. This also puts back the compose file from the backup.
If there is still a folder `mss-config.old` from an earlier time, delete it before:

```bash
docker compose down
sudo mv mss-config mss-config.old
sudo tar xzf ./mss-backup.ABC12345.tar.gz # use the archive name printed above
docker compose up -d
```

- Delete `mss-config.old` once everything works. On a new computer there is nothing to stop or to move yet, so
  leave out the lines with `down` and `mv`.
- **Keep the backup private.** `mqtt.yaml` contains the password of the broker as plain text, and the compose file that of
  the web interface.
- On a new computer, use the same USB ports if you can. Sound cards and boards without a serial number are recognized by
  their port.
- Do not run the same settings on two computers at once. Music Assistant and Home Assistant would take them for one.
