"""A server that plays once to every new player and then only when a player asks for it, for recovery.sh.

Usage: recovery_server.py first|again [ADVERTISED_IP]
`first` also sets the volume to 42.
"""

import asyncio
import contextlib
import logging
import sys

from aiosendspin.models.types import MediaCommand
from aiosendspin.noise import Identity, InMemoryServerPairingStore
from aiosendspin.server.roles.controller.events import ControllerPlayEvent
from aiosendspin.server.server import SendspinServer

from server import play
from signal_source import signal


async def main(set_volume: bool, advertise: list[str]) -> None:
    pcm = signal()
    server = SendspinServer(
        asyncio.get_running_loop(), Identity.generate(), "recovery",
        pairing_store=InMemoryServerPairingStore(), allow_unencrypted=True,
    )
    await server.start_server(port=8927, advertise_addresses=advertise, discover_clients=False)
    approved, started, listening, tasks = set(), set(), set(), {}

    def play_on(group):
        if old := tasks.get(id(group)):
            old.cancel()
        tasks[id(group)] = asyncio.create_task(play(group, pcm))

    def on_event(group, event):
        if isinstance(event, ControllerPlayEvent):
            print("asked to play", flush=True)
            play_on(group)

    while True:
        for client in server.connected_clients:
            if client.available and client.client_id not in approved:
                approved.add(client.client_id)
                await server.approve_unpaired(client.client_id)
            if client.active_roles and id(client.group) not in listening:
                listening.add(id(client.group))
                client.group.add_event_listener(on_event)
                controller = client.group.group_role("controller")
                controller.set_supported_commands([MediaCommand.PLAY])
                if client.client_id not in started:
                    started.add(client.client_id)
                    play_on(client.group)
                    if set_volume:
                        await asyncio.sleep(3)
                        controller.set_volume(42)
        await asyncio.sleep(0.1)


logging.basicConfig(level=logging.INFO)
with contextlib.suppress(KeyboardInterrupt):
    asyncio.run(main(sys.argv[1] == "first", sys.argv[2:]))
