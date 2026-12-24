#!/bin/bash
# Plays through real sound cards on a Linux host (amd64) with Docker.
# Needs the binary `multisendspin` next to this script.
# Usage: dac-test.sh                       lists the sinks
#        dac-test.sh MA_IP SINK SINK...    plays until Ctrl+C, log in dac.log
set -euo pipefail
cd "$(dirname "$0")"
chmod +x multisendspin

args=()
if [ $# -gt 0 ]; then
    server=$1; shift
    args=("ws://$server:8927/sendspin" flac 24 /tmp/data "$@")
fi
# The baseline image brings PulseAudio and finds the cards; our binary replaces its program.
# Without --init, Ctrl+C would not reach a program that runs as process 1.
docker run --rm --init --name multisendspin-test --network host --device /dev/snd --cap-add SYS_NICE \
    -e VOLUME="${VOLUME:-20}" -e RUST_LOG=info,sendspin::audio=debug -e NO_COLOR=1 \
    -v "$PWD/mss-data:/tmp/data" -v "$PWD/multisendspin:/app/MultiRoomAudio:ro" \
    ghcr.io/chrisuthe/multiroom-audio:dev@sha256:274cb94a832d3f99a24a69110e93a10f0bbf6fa9bf26116ca3f906dfcf681acf \
    "${args[@]}" 2>&1 | tee dac.log
