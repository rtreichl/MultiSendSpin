"""What can be set for a line-in, checked against aiosendspin 14.0.0. Runs inside line_in.sh.

Starting by itself, another input, a server with another key, and an input that cannot be recorded.
"""

import asyncio

from aiosendspin.noise import Identity, InMemoryServerPairingStore
from aiosendspin.server.roles.source.events import SourceSignalChangedEvent, SourceStreamStartedEvent
from aiosendspin.server.server import SendspinServer

from line_in import Input, api, check, now_us, ok, recordings, run, status, until
from signal_source import signal

WAITING = "Ready - waiting for a signal"


async def serve():
    server = SendspinServer(asyncio.get_running_loop(), Identity.generate(), "options test",
                            pairing_store=InMemoryServerPairingStore(), allow_unencrypted=False)
    await server.start_server(port=8927, advertise_addresses=[], discover_clients=False)
    return server


async def follow(server, wanted):
    """The client, its source role and what it reports, once the input is ready."""
    await until(20, wanted, status(wanted))
    [client] = server.connected_clients
    events = asyncio.Queue()
    client.add_event_listener(lambda _, event: events.put_nowait(event))
    return client, client.roles_by_family("source")[0], events


async def wait_for(events, kind, seconds, text):
    try:
        while not isinstance(event := await asyncio.wait_for(events.get(), seconds), kind):
            pass
    except TimeoutError:
        raise SystemExit(f"FAIL no {text}") from None
    ok(text)
    return event


async def change(line, **body):
    answer = await asyncio.to_thread(api, "PUT", "/" + line, body)
    check(answer[0] == 200, f"changed {body}")


async def main():
    pcm = signal()
    vinyl, tape = Input(2, "1-3", pcm), Input(3, "1-4", pcm)
    # Nothing plays, but the sound card adds an offset.
    vinyl.gain, vinyl.offset = 0, 900
    server = await serve()
    entry = {"name": "Plattenspieler", "device": vinyl.name, "server": "ws://127.0.0.1:8927/sendspin",
             "serverId": Identity.generate().peer_id, "autoStart": True}
    check((await asyncio.to_thread(api, "POST", "", entry))[0] == 200, "line-in added")
    await until(15, "first server rejected when its key does not match", status("Unknown server"))
    [line] = [entry["id"] for entry in (await asyncio.to_thread(api, "GET"))[1]]
    await change(line, serverId=server.identity.peer_id)
    await until(15, "request for approval", status("Allow in Music Assistant"))
    [client] = server.connected_clients
    identity = client.client_id
    await server.approve_unpaired(identity, approved_roles=frozenset({"source"}))
    client, source, events = await follow(server, WAITING)

    check(len(recordings()) == 1 and not source.stream_active, "it listens but sends nothing")
    check(source._signal.value == "absent", "silence is reported")
    vinyl.gain = 1
    event = await wait_for(events, SourceSignalChangedEvent, 3, "report that music plays")
    check(event.signal.value == "present", "signal is present")
    source.request_start()
    stream = await wait_for(events, SourceStreamStartedEvent, 5, "stream")
    # A second start while it streams must be ignored.
    source.request_start()
    ages = []

    async def read():
        async for _, at in stream.handle:
            ages.append(now_us() - at)
            if len(ages) == 150:
                return

    await asyncio.wait_for(read(), 6)
    check(events.empty() and status("Streaming")(), "a second start changes nothing")
    check(max(ages) < 500_000, f"no old audio is sent, the oldest was {max(ages) // 1000} ms old")
    source.request_stop()
    await until(5, "ready input", status("Ready"))
    vinyl.gain = 0
    event = await wait_for(events, SourceSignalChangedEvent, 8, "report that the music ended")
    check(event.signal.value == "absent" and status(WAITING)(), "signal is absent")

    # A connection that breaks while music plays must not look like new music.
    vinyl.gain = 1
    await change(line, autoStart=True)
    client, source, events = await follow(server, "Ready")
    check(source._signal.value == "present", "music that plays already is reported at once")

    await change(line, device=tape.name, autoStart=False)
    client, source, events = await follow(server, "Ready")
    check(client.client_id == identity and not recordings(), "another input, still approved, nothing is recorded")
    source.request_start()
    await wait_for(events, SourceStreamStartedEvent, 5, "stream of the other input")
    check(len(recordings()) == 1, "one recording")
    number = recordings()[0].split()[1]
    names = dict(row.split()[:2] for row in run("pactl", "list", "short", "sources").splitlines())
    check(names[number] == tape.name, "the other input is recorded")
    source.request_stop()
    await until(5, "ready input", status("Ready"))

    # PulseAudio allows 256 recordings of one input.
    fill = f"for i in $(seq 256); do pactl load-module module-remap-source master={tape.name} source_name=full$i || break; done"
    await asyncio.to_thread(run, "bash", "-c", fill + " >/dev/null 2>&1; true")
    source.request_start()
    await until(8, "report of the failed recording", status("Capture failed"))
    check([c.client_id for c in server.connected_clients] == [identity] and not source.stream_active, "it stays connected")
    await asyncio.to_thread(run, "pactl", "unload-module", "module-remap-source")
    source.request_stop()
    source.request_start()
    await wait_for(events, SourceStreamStartedEvent, 8, "stream after the next start")

    await server.close()
    other = await serve()
    await until(20, "report of the unknown server", status("Unknown server"))
    check(not recordings(), "an unknown server hears nothing")
    await change(line, serverId=other.identity.peer_id)
    await until(20, "request for approval by the new server", status("Allow in Music Assistant"))
    check([c.client_id for c in other.connected_clients] == [identity], "same identity")


asyncio.run(main())
