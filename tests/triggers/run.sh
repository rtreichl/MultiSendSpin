#!/bin/bash
# Tests the relay code against simulated USB boards, all kinds in parallel: tests/triggers/run.sh [IMAGE]
# Needs the image to test (default: multisendspin), mss-test and a kernel with vhci_hcd, like the one of Docker Desktop.
# The server gets the same USB rights as in docker/docker-compose.yml, only the simulation is privileged.
set -u
image=${1:-multisendspin}
export MSYS_NO_PATHCONV=1
cd "$(dirname "$0")/../.."
root=$(pwd -W 2>/dev/null || pwd)
run() {
    local board=$1 port=$2 name=mss-relay-$1 result
    clean() { docker rm -f "$name" "$name-sim" >/dev/null 2>&1; docker volume rm "$name" >/dev/null 2>&1; }
    clean
    docker run -d --init --name "$name" --network host -e WEB_PORT="$port" -e NO_COLOR=1 \
        -v /dev/bus/usb:/dev/bus/usb --device-cgroup-rule 'c 189:* rmw' "$image" >/dev/null || return 1
    docker run -d --name "$name-sim" --network host --privileged -v /dev/bus/usb:/dev/bus/usb \
        -v "$name:/control" -v "$root/tests/triggers:/t:ro" \
        --entrypoint python3 mss-test -u /t/usb_sim.py "$board" "http://127.0.0.1:$port" >/dev/null || return 1
    # The simulation asks for one restart of the server, which ends it with SIGTERM, and for one crash.
    while [ "$(docker inspect -f '{{.State.Running}}' "$name-sim")" = true ]; do
        if docker exec "$name-sim" rm /control/stop 2>/dev/null; then docker restart "$name" >/dev/null; fi
        if docker exec "$name-sim" rm /control/kill 2>/dev/null; then docker kill "$name" >/dev/null; docker start "$name" >/dev/null; fi
        sleep 0.5
    done
    docker logs "$name-sim" 2>&1 | sed "s/^/$board: /"
    result=$(docker inspect -f '{{.State.ExitCode}}' "$name-sim")
    [ "$result" = 0 ] || docker logs "$name" 2>&1 | tail -30
    docker logs "$name" 2>&1 | grep -i "relay board" | sed "s/^/$board: /"
    clean
    return "$result"
}
failed=0
run ftdi 18098 & ftdi=$!
run hid 18099 & hid=$!
wait $ftdi || failed=1
wait $hid || failed=1
exit $failed
