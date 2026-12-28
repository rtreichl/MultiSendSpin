"""Sends a virtual input to aiosendspin 14.0.0 (the version in Music Assistant 2.11.2) and checks what arrives.

Runs inside line_in.sh. The input is a pipe that this script fills in real time, so it knows independently
of PulseAudio when each sample entered the "sound card". A second input has another signal and must never be heard.
"""

import asyncio
import fcntl
import json
import logging
import os
import subprocess
import threading
import time
import urllib.error
import urllib.request

import numpy as np
from aiosendspin.noise import Identity, InMemoryServerPairingStore
from aiosendspin.server.roles.source.events import SourceStreamEndedEvent, SourceStreamStartedEvent
from aiosendspin.server.server import SendspinServer

from signal_source import RATE, signal

BLOCK = RATE // 200  # 5 ms
WARNINGS = []


class Collect(logging.Handler):
    def emit(self, record):
        if "WebSocket closed" not in record.getMessage():  # normal, we disconnect
            WARNINGS.append(record.getMessage())


def run(*args):
    return subprocess.run(args, check=True, capture_output=True, text=True).stdout


def now_us():
    return time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW) // 1000


class Input:
    """A sound card input: a pipe source and the thread that plays into it."""

    def __init__(self, card, port, pcm):
        self.name = name = f"alsa_input.alsa_card_{card}.analog-stereo"  # like in Docker
        self.pcm, self.path = pcm, f"/tmp/{name}.fifo"
        place = f"/devices/usb1/{port}/{port}:1.0/sound/card{card}"
        self.module = run("pactl", "load-module", "module-pipe-source", f"source_name={name}", f"file={self.path}",
                          "format=s16le", "rate=48000", "channels=2", f'source_properties="device.description={name} device.bus_path={place}"').strip()
        # Without a listener PulseAudio leaves the audio in the pipe and delivers all of it later.
        # A sound card does not do that, so somebody always listens. The odd rate tells it from our program.
        self.listener = subprocess.Popen(["parec", "-d", name, "--rate=44100"], stdout=subprocess.DEVNULL)
        self.running, self.late_us = True, 0
        self.gain, self.offset = 1, 0
        self.started = threading.Event()
        self.thread = threading.Thread(target=self.feed, daemon=True)
        self.thread.start()
        self.started.wait()

    def feed(self):
        pipe = os.open(self.path, os.O_WRONLY)
        fcntl.fcntl(pipe, 1031, 65536)  # F_SETPIPE_SZ
        self.start_us = now_us()
        self.started.set()
        for i in range(0, len(self.pcm), BLOCK):
            # The last sample of a block enters the pipe when the block is written.
            due = self.start_us + (i + BLOCK) * 1_000_000 // RATE
            while self.running and (wait := due - now_us()) > 0:
                time.sleep(wait / 1e6)
            self.late_us = max(self.late_us, -wait)
            if not self.running:
                break
            try:
                os.write(pipe, (self.pcm[i : i + BLOCK] * self.gain + self.offset).astype("<i2").tobytes())
            except BrokenPipeError:
                break
        os.close(pipe)

    def unplug(self):
        self.running = False
        self.listener.kill()
        self.listener.wait()
        run("pactl", "unload-module", self.module)
        self.thread.join()


def api(method, path="", body=None):
    request = urllib.request.Request("http://127.0.0.1:8096/api/line-ins" + path,
                                     None if body is None else json.dumps(body).encode(), method=method)
    request.add_header("Content-Type", "application/json")
    try:
        with urllib.request.urlopen(request, timeout=10) as response:
            raw = response.read()
            return response.status, json.loads(raw) if raw else None
    except urllib.error.HTTPError as error:
        return error.code, error.read().decode()


def ok(text):
    print("ok  ", text, flush=True)


def check(condition, text):
    if not condition:
        raise SystemExit(f"FAIL {text}")
    ok(text)


async def until(limit, text, condition):
    start = time.monotonic()
    while not (value := await asyncio.to_thread(condition)):
        if time.monotonic() - start > limit:
            raise SystemExit(f"FAIL no {text} after {limit} s: {await asyncio.to_thread(api, 'GET')}")
        await asyncio.sleep(0.1)
    ok(f"{text} after {time.monotonic() - start:.1f} s")
    return value


def status(wanted):
    return lambda: [line["status"] for line in api("GET")[1]] == [wanted]


def recordings():
    lines = run("pactl", "list", "short", "source-outputs").splitlines()
    return [line for line in lines if "44100Hz" not in line]


def clients():
    return len(run("pactl", "list", "short", "clients").splitlines())


async def listen(events, source, seconds):
    """Start the input and return its chunks: (samples, server time of the first one)."""
    source.request_start()
    while not isinstance(event := await asyncio.wait_for(events.get(), 10), SourceStreamStartedEvent):
        pass
    chunks = []
    end = time.monotonic() + seconds

    async def read():
        async for pcm, at in event.handle:
            chunks.append((np.frombuffer(pcm, "<i2").reshape(-1, 2), at))
            if time.monotonic() > end:
                return

    await asyncio.wait_for(read(), seconds + 5)
    return chunks


def compare(line, chunks, text):
    """The samples must be the ones of the input, without a gap, and carry the time they entered it."""
    heard = np.concatenate([pcm for pcm, _ in chunks])
    first = int((chunks[0][1] - line.start_us) * RATE / 1e6)
    window = line.pcm[max(0, first - RATE) : first + RATE]
    # The first moments of a recording may be silence, so look for a later piece.
    piece, skip = heard[9600:14400].astype(float), 9600
    size = len(window) + len(piece)
    match = np.fft.irfft(np.fft.rfft(window[:, 0].astype(float), size) * np.conj(np.fft.rfft(piece[:, 0], size)), size)
    begin = max(0, first - RATE) + int(np.argmax(match[: len(window)])) - skip
    same = heard[skip:] == line.pcm[begin + skip : begin + len(heard)]
    if not same.all():
        print(f"     {np.count_nonzero(~same.all(axis=1))} of {len(same)} samples differ, the first at"
              f" {np.argmin(same.all(axis=1)) / RATE:.2f} s; the feeder was up to {line.late_us / 1000:.1f} ms late")
    check(same.all(), f"{text}: {len(heard) / RATE:.1f} s are exactly the input, no gap")
    position, errors = begin, []
    for pcm, at in chunks:
        if position >= begin + skip:
            errors.append((at - line.start_us - position * 1e6 / RATE) / 1000)
        position += len(pcm)
    print(f"     capture time off by median {np.median(errors):.2f} ms, {min(errors):.2f} to {max(errors):.2f} ms;"
          f" the feeder was up to {line.late_us / 1000:.1f} ms late")
    if line.late_us > 20_000:
        raise SystemExit("INVALID the computer was too busy to play the input on time, run the test alone")
    check(max(map(abs, errors)) <= 5, f"{text}: capture time within 5 ms")


async def main():
    logging.basicConfig(level=logging.INFO, filename="/tmp/server.log")
    pcm = signal()
    backwards = pcm[::-1].copy()
    line, other = Input(2, "1-3", pcm), Input(3, "1-4", backwards)
    server = SendspinServer(asyncio.get_running_loop(), Identity.generate(), "line-in test",
                            pairing_store=InMemoryServerPairingStore(), allow_unencrypted=False)
    await server.start_server(port=8927, advertise_addresses=[], discover_clients=False)
    logging.getLogger().addHandler(Collect(level=logging.WARNING))

    _, devices = await asyncio.to_thread(api, "GET", "/devices")
    check(sorted(d["id"] for d in devices) == [line.name, other.name], "monitors are not offered")
    entry = {"name": "Plattenspieler", "device": line.name, "server": "ws://127.0.0.1:8927/sendspin",
             "serverId": server.identity.peer_id}
    answer = await asyncio.to_thread(api, "POST", "", entry)
    check(answer == (200, {"success": True}), "line-in added")

    await until(15, "request for approval", status("Allow in Music Assistant"))
    client = next(c for c in server.connected_clients)
    check(client.roles_by_family("source") == [] and not recordings(), "nothing is recorded before the approval")
    events = asyncio.Queue()
    client.add_event_listener(lambda _, event: events.put_nowait(event))
    await server.approve_unpaired(client.client_id, approved_roles=frozenset({"source"}))
    await until(10, "approved input", status("Ready"))
    check(not recordings(), "nothing is recorded before the start")

    source = client.roles_by_family("source")[0]
    connected = clients()
    compare(line, await listen(events, source, 12), "first start")
    check((await asyncio.to_thread(status("Streaming"))), "status is Streaming")
    source.request_stop()
    await until(5, "end of the recording", lambda: not recordings())
    await until(5, "ready input", status("Ready"))
    await until(5, "closed connection to PulseAudio", lambda: clients() == connected)
    check(isinstance(await asyncio.wait_for(events.get(), 5), SourceStreamEndedEvent), "the stream ended")
    compare(line, await listen(events, source, 4), "second start")

    check(len(recordings()) == 1, "the input is recorded")
    line.unplug()
    check(not recordings(), "no other input is recorded instead")
    await until(10, "report of the missing input", status("Input unavailable - retrying"))
    check(not recordings(), "nothing is recorded while the input is missing")
    # After a restart the cards can have each other's number.
    other.unplug()
    other = Input(2, "1-4", backwards)
    for _ in range(14):
        await asyncio.sleep(0.5)
        if not await asyncio.to_thread(status("Input unavailable - retrying")):
            raise SystemExit("FAIL another card with the old name is taken for the input")
    check(not recordings(), "another card with the old name is not recorded")
    line = Input(3, "1-3", pcm)
    await until(15, "returned input under a new number", status("Ready"))
    check(not recordings(), "the returned input waits for the server")
    client = next(c for c in server.connected_clients)
    events = asyncio.Queue()
    client.add_event_listener(lambda _, event: events.put_nowait(event))
    compare(line, await listen(events, client.roles_by_family("source")[0], 4), "after the return")

    identity = client.client_id
    run("bash", "-c", "kill $(pidof multisendspin)")
    await until(10, "end of the program", lambda: not subprocess.run(["pidof", "multisendspin"], capture_output=True).stdout)
    subprocess.Popen("cd /app && exec multisendspin >>/tmp/app.log 2>&1", shell=True)

    def back():
        try:
            return status("Ready")()
        except OSError:
            return False

    await until(20, "ready input after a restart, still approved", back)
    check([c.client_id for c in server.connected_clients] == [identity], "same identity after the restart")
    [entry] = (await asyncio.to_thread(api, "GET"))[1]
    check((await asyncio.to_thread(api, "DELETE", "/" + entry["id"]))[0] == 204, "deleted")
    await until(5, "disconnected client", lambda: not server.connected_clients)
    check(not os.listdir("/app/config/identities"), "the key is gone")
    check(not WARNINGS, f"no complaints of the server {WARNINGS}")
    other.unplug()


if __name__ == "__main__":
    asyncio.run(main())
