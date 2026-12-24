#!/bin/bash
# Tests the relay code against a simulated USB board: tests/triggers/run.sh
# Needs out/multisendspin, the image mss-test and a kernel with vhci_hcd, like the one of Docker Desktop.
# The server gets the same USB rights as in tests/audio/dac-test.sh, only the simulation is privileged.
set -u
export MSYS_NO_PATHCONV=1
cd "$(dirname "$0")/../.."
root=$(pwd -W 2>/dev/null || pwd)
image=ghcr.io/chrisuthe/multiroom-audio:dev@sha256:274cb94a832d3f99a24a69110e93a10f0bbf6fa9bf26116ca3f906dfcf681acf
clean() { docker rm -f mss-relay mss-relay-sim >/dev/null 2>&1; docker volume rm mss-relay-control >/dev/null 2>&1; }
clean
docker run -d --init --name mss-relay --network host -e WEB_PORT=18098 -e NO_COLOR=1 \
    -v /dev/bus/usb:/dev/bus/usb --device-cgroup-rule 'c 189:* rmw' \
    -v "$root/out/multisendspin:/app/MultiRoomAudio:ro" $image >/dev/null || exit 1
docker run -d --name mss-relay-sim --network host --privileged -v /dev/bus/usb:/dev/bus/usb \
    -v mss-relay-control:/control -v "$root/tests/triggers:/t:ro" \
    --entrypoint python3 mss-test -u /t/ftdi_sim.py http://127.0.0.1:18098 >/dev/null || exit 1
# The simulation asks for one restart of the server, which ends it with SIGTERM.
while [ "$(docker inspect -f '{{.State.Running}}' mss-relay-sim)" = true ]; do
    if docker exec mss-relay-sim rm /control/stop 2>/dev/null; then docker restart mss-relay >/dev/null; fi
    sleep 0.5
done
docker logs mss-relay-sim
result=$(docker inspect -f '{{.State.ExitCode}}' mss-relay-sim)
[ "$result" = 0 ] || docker logs mss-relay 2>&1 | tail -30
docker logs mss-relay 2>&1 | grep -i "relay board"
clean
exit "$result"
