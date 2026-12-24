"""Plays the test signal to one group, like Music Assistant 2.11.2 does (aiosendspin 14.0.0).

Usage: server.py PLAYERS OUT_DIR
"""

import asyncio
import contextlib
import logging
import os
import sys
from pathlib import Path

from aiosendspin.noise import Identity, InMemoryServerPairingStore
from aiosendspin.server.audio import AudioFormat
from aiosendspin.server.server import SendspinServer

from signal_source import RATE, signal

BUFFER_US = 30_000_000


async def play(group, pcm, out: Path | None = None) -> None:
    """Send pcm and keep the stream open. Note the start time in out."""
    stream = group.start_stream()
    fmt = AudioFormat(sample_rate=RATE, bit_depth=16, channels=2)
    step = RATE // 10
    noted_us = None
    for i in range(0, len(pcm), step):
        stream.prepare_audio(pcm[i : i + step].tobytes(), fmt)
        start_us = await stream.commit_audio() - i * 1_000_000 // RATE
        if out and start_us != noted_us:  # the server moves its timeline when it falls behind
            (out / "play_start_us").write_text(str(start_us))
            print("playing from", start_us, flush=True)
            noted_us = start_us
        await stream.sleep_to_limit_buffer(BUFFER_US)
    await asyncio.sleep(3600)


async def main(players: int, out: Path) -> None:
    pcm = signal()
    server = SendspinServer(
        asyncio.get_running_loop(),
        Identity.generate(),
        "phase0",
        pairing_store=InMemoryServerPairingStore(),
        allow_unencrypted=True,
    )
    await server.start_server(port=8927, advertise_addresses=[], discover_clients=False)
    approved = set()
    while len(clients := [c for c in server.connected_clients if c.active_roles]) < players:
        # The user's one-time "allow without pairing" step in Music Assistant.
        for client in server.connected_clients:
            if client.available and client.client_id not in approved:
                approved.add(client.client_id)
                await server.approve_unpaired(client.client_id)
        await asyncio.sleep(0.1)
    for client in clients:
        print("client", client.name, [r.role_id for r in client.active_roles], flush=True)
    group = clients[0].group
    for client in clients[1:]:
        await group.add_client(client)
    if restart := os.environ.get("RESTART"):  # measure after a pause or a track change
        with contextlib.suppress(TimeoutError):
            await asyncio.wait_for(play(group, pcm), 10)
        if restart == "pause":
            await group.stop()
            await asyncio.sleep(5)
    await play(group, pcm, out)


if __name__ == "__main__":
    logging.basicConfig(level=logging.INFO)
    asyncio.run(main(int(sys.argv[1]), Path(sys.argv[2])))
