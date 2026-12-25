#!/bin/bash
# Checks line-in against the server library of Music Assistant, about a minute. Needs the image mss-test.
# line_in.py checks the audio and its time, line_in_options.py what can be set.
set -uo pipefail
if [ "${1:-}" != inside ]; then
    root=$(cd "$(dirname "$0")/../.." && (pwd -W 2>/dev/null || pwd))
    run() { MSYS_NO_PATHCONV=1 timeout 150 docker run --rm --init -e RUST_LOG -v "$root/tests/audio:/tests:ro" mss-test bash /tests/line_in.sh inside "$1"; }
    options=$(mktemp)
    run line_in_options.py >"$options" 2>&1 & second=$!
    run line_in.py; first=$?
    wait $second; second=$?
    echo "--- options"; cat "$options"; rm "$options"
    exit $((first || second))
fi
export PULSE_SERVER=unix:/run/pulse/native NO_COLOR=1 PYTHONPATH=/tests PYTHONUNBUFFERED=1
mkdir -p /run/pulse
pulseaudio --system --disallow-exit --exit-idle-time=-1 --daemonize=yes --log-target=stderr --log-level=error 2>/tmp/pulse.log
until pactl info >/dev/null 2>&1; do sleep 0.2; done
pactl load-module module-null-sink sink_name=room >/dev/null
# Moves recordings to another input when theirs disappears, unless they forbid it. Common on desktops and servers.
pactl load-module module-rescue-streams >/dev/null
(cd /app && exec multisendspin) >/tmp/app.log 2>&1 &
until curl -s localhost:8096/api/startup | grep -q '"complete":true'; do sleep 0.2; done
/venv/bin/python "/tests/$2" && exit
echo "--- program"; tail -n 30 /tmp/app.log; echo "--- server"; tail -n 15 /tmp/server.log
exit 1
