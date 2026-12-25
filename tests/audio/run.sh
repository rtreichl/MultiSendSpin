#!/bin/bash
# Runs scenarios in parallel, three CPU cores each, and prints one JSON line per scenario.
# Usage: run.sh "IMPL CODEC BIT_DEPTH LOAD SECONDS SINK..." ...
# Build first: docker build -t multisendspin -f docker/Dockerfile . && docker build -t mss-test -f tests/audio/Dockerfile .
set -u
root=$(cd "$(dirname "$0")/../.." && (pwd -W 2>/dev/null || pwd))
mkdir -p "$root/out"
export MSYS_NO_PATHCONV=1
core=${FIRST_CORE:-1}
for scenario in "$@"; do
    # shellcheck disable=SC2086
    timeout 150 docker run --rm --cap-add SYS_NICE --cpuset-cpus="$core-$((core + 2))" \
        -e SETTLE -e LOG_LEVEL -e RUST_LOG -e KEEP -e LOSE -e WARM -e ZONES -e RESTART -v "$root/tests/audio:/tests:ro" -v "$root/out:/out" \
        mss-test /bin/bash /tests/player.sh $scenario &
    core=$((core + 3))
done
wait
