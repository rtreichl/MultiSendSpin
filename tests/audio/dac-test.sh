#!/bin/bash
# Runs the server with real sound cards on a Linux host with Docker.
# Needs the binary `multisendspin` next to this script: out/multisendspin for amd64,
# out/arm64/multisendspin for arm64, for example a Raspberry Pi. Then open http://HOST:8096.
# Settings stay in ./mss-config, the log goes to dac.log, Ctrl+C ends it.
set -euo pipefail
cd "$(dirname "$0")"
[ -f multisendspin ] || { echo "$PWD/multisendspin is missing or a folder. It must be the program file." >&2; exit 1; }
# Byte 18 of a program names its processor.
case $(uname -m) in x86_64) want=3e ;; aarch64) want=b7 ;; *) want=none ;; esac
[ "$(od -An -tx1 -j18 -N1 multisendspin | tr -d ' ')" = $want ] || { echo "multisendspin is built for another processor than $(uname -m)." >&2; exit 1; }
chmod +x multisendspin

# The baseline image brings PulseAudio, finds the cards and has the web UI; our binary replaces its program.
# The live folders and the rules for all sound (116) and USB (189) devices let the container see
# sound cards and relay boards that are plugged in later.
# Without --init, Ctrl+C would not reach a program that runs as process 1.
docker run --rm --init --name multisendspin-test --network host -v /dev/snd:/dev/snd --device-cgroup-rule 'c 116:* rmw' \
    -v /dev/bus/usb:/dev/bus/usb --device-cgroup-rule 'c 189:* rmw' --cap-add SYS_NICE \
    -e LOG_LEVEL="${LOG_LEVEL:-info}" -e NO_COLOR=1 \
    -v "$PWD/mss-config:/app/config" -v "$PWD/multisendspin:/app/MultiRoomAudio:ro" \
    ghcr.io/chrisuthe/multiroom-audio:dev@sha256:274cb94a832d3f99a24a69110e93a10f0bbf6fa9bf26116ca3f906dfcf681acf \
    2>&1 | tee dac.log
