#!/bin/bash
# Runs the server with real sound cards on a Linux host (amd64) with Docker.
# Needs the binary `multisendspin` next to this script. Then open http://HOST:8096.
# Settings stay in ./mss-config, the log goes to dac.log, Ctrl+C ends it.
set -euo pipefail
cd "$(dirname "$0")"
chmod +x multisendspin

# The baseline image brings PulseAudio, finds the cards and has the web UI; our binary replaces its program.
# Without --init, Ctrl+C would not reach a program that runs as process 1.
docker run --rm --init --name multisendspin-test --network host --device /dev/snd --cap-add SYS_NICE \
    -e LOG_LEVEL="${LOG_LEVEL:-info}" -e NO_COLOR=1 \
    -v "$PWD/mss-config:/app/config" -v "$PWD/multisendspin:/app/MultiRoomAudio:ro" \
    ghcr.io/chrisuthe/multiroom-audio:dev@sha256:274cb94a832d3f99a24a69110e93a10f0bbf6fa9bf26116ca3f906dfcf681acf \
    2>&1 | tee dac.log
