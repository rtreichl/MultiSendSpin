#!/bin/bash
# Breaks things while one player plays and checks that it plays again. Needs the image mss-test.
# Usage: recovery.sh             runs all scenarios in parallel, about a minute
#        recovery.sh SCENARIO    runs one, inside the container
set -uo pipefail
if [ $# = 0 ]; then
    export MSYS_NO_PATHCONV=1
    root=$(cd "$(dirname "$0")/../.." && (pwd -W 2>/dev/null || pwd)); failed=0; pids=()
    for scenario in server frozen sink pulse mdns two; do
        timeout 120 docker run --rm --init -v "$root/tests/audio:/tests:ro" mss-test bash /tests/recovery.sh $scenario & pids+=($!)
    done
    for pid in "${pids[@]}"; do wait "$pid" || failed=1; done
    exit $failed
fi

scenario=$1 url=ws://127.0.0.1:8927/sendspin advertise=()
export PULSE_SERVER=unix:/run/pulse/native LOG_LEVEL=info NO_COLOR=1 PYTHONPATH=/tests PYTHONUNBUFFERED=1
mkdir -p /run/pulse
[ "$scenario" != mdns ] || { url=; advertise=("$(hostname -i)"); }

pulse() {
    pulseaudio --system --disallow-exit --exit-idle-time=-1 --daemonize=yes --log-target=stderr --log-level=error 2>>/tmp/pulse.log
    until pactl info >/dev/null 2>&1; do sleep 0.2; done
}
sink() { pactl load-module module-null-sink sink_name=${1:-dac} rate=48000 channels=2 "sink_properties='device.description=\"Küche Süd\"'" >/dev/null; }
server() { /venv/bin/python /tests/recovery_server.py "$@" >>/tmp/server.log 2>&1 & server=$!; }
api() { curl -s -m 5 "$@"; }
field() { api localhost:8096/api/players | python3 -c "import json,sys; print(json.load(sys.stdin)['players'][0]['$1'])"; }
fail() { echo "FAIL $scenario: $1"; tail -n 40 /tmp/app.log /tmp/server.log; exit 1; }
wait_for() { # SECONDS TEXT COMMAND...
    local start=$SECONDS limit=$1 text=$2; shift 2
    until "$@"; do [ $((SECONDS - start)) -lt "$limit" ] || fail "no $text after $limit s"; sleep 0.3; done
    echo "ok   $scenario: $text after $((SECONDS - start)) s"
}
is() { [ "$(field "$1")" = "$2" ]; }
# The server streams on while a player is away, so sound alone does not prove the request.
asked() { [ "$(grep -c 'asked to play' /tmp/server.log)" -ge "$1" ]; }
isnt() { ! is "$1" "$2"; }
# Sound reaches the sink, not only a state in the API.
sounds() { (timeout 1 parec -d dac.monitor --latency-msec=50 --format=s16le --channels=2 --rate=48000 2>/dev/null; true) | python3 -c 'import sys; sys.exit(not any(sys.stdin.buffer.read()))'; }

pulse; sink; server first "${advertise[@]}"
(cd /app && exec multisendspin) >/tmp/app.log 2>&1 & app=$!
until api localhost:8096/api/startup | grep -q '"complete":true'; do sleep 0.2; done
api localhost:8096/api/devices | grep -q 'Küche Süd' || fail "device name is wrong"
api -X POST localhost:8096/api/players -H 'Content-Type: application/json' \
    -d "{\"name\":\"Küche\",\"device\":\"dac\",\"volume\":80${url:+,\"serverUrl\":\"$url\"}}" >/dev/null
api -X PUT localhost:8096/api/players/K%C3%BCche/auto-resume -H 'Content-Type: application/json' -d '{"enabled":true}' >/dev/null
# A relay without delays has to follow the player in every scenario.
json() { api -X "$1" "localhost:8096/api/triggers$2" -H 'Content-Type: application/json' -d "$3" >/dev/null; }
relay() { api localhost:8096/api/triggers | grep -q "\"relayState\":\"$1\""; }
json PUT /enabled '{"enabled":true}'
json POST /boards '{"boardId":"VIRTUAL:1","boardType":"Virtual","channelCount":1}'
json PUT /boards/VIRTUAL:1/1 '{"customSinkNames":["dac"],"offDelaySeconds":0}'
wait_for 25 "playing" is state Playing
wait_for 2 "relay on" relay On
wait_for 5 "sound" sounds
wait_for 10 "volume from the server" is volume 42
api -X PUT localhost:8096/api/players/K%C3%BCche/volume -H 'Content-Type: application/json' -d '{"volume":55}' >/dev/null
sleep 1; is volume 55 || fail "volume from the UI was lost"

case $scenario in
two)    # One room breaks, then PulseAudio hangs. The rest must go on.
        sink other
        until api localhost:8096/api/devices | grep -q '"other"'; do sleep 0.2; done
        api -X POST localhost:8096/api/players -H 'Content-Type: application/json' \
            -d "{\"name\":\"Zwei\",\"device\":\"other\",\"serverUrl\":\"$url\"}" >/dev/null
        both() { [ "$(api localhost:8096/api/players | grep -o '"state":"Playing"' | wc -l)" = 2 ]; }
        wait_for 20 "both playing" both
        pactl unload-module "$(pactl list short modules | awk '/sink_name=other / {print $1}')"
        for _ in $(seq 10); do is state Playing && sounds || fail "the other room stopped"; done
        echo "ok   $scenario: the other room plays on"
        pkill -STOP -x pulseaudio
        for i in $(seq 6); do
            [ $i != 3 ] || curl -s -m 8 -X POST localhost:8096/api/players/K%C3%BCche/stop | grep -q '"success":true' || fail "stop hangs"
            curl -fs -m 1 localhost:8096/api/health >/dev/null || fail "the web server hangs"
            sleep 0.5
        done
        echo "ok   $scenario: PulseAudio hangs, the web server does not" ;;
server) kill -9 "$server"; wait_for 10 "loss noticed" isnt state Playing; wait_for 2 "relay off" relay Off; sleep 3; server again ;;
frozen) kill -STOP "$server"; wait_for 40 "loss noticed" isnt state Playing; kill -9 "$server"; server again ;;
sink)   # Several times, because the teardown races with PulseAudio's own.
        for round in 1 2 3 4 5; do
            pactl unload-module module-null-sink; wait_for 10 "loss noticed" isnt state Playing; sleep 1; sink
            wait_for 20 "request $round to play" asked $round
        done ;;
pulse)  pkill -9 -x pulseaudio; wait_for 10 "loss noticed" isnt state Playing; sleep 2; rm -rf /run/pulse/*; pulse; sink ;;
mdns)   ;;
esac
if [ "$scenario" != mdns ] && [ "$scenario" != two ]; then
    wait_for 45 "playing again" is state Playing
    wait_for 5 "sound again" sounds
    wait_for 2 "relay on again" relay On
    is volume 55 || fail "the volume changed to $(field volume)"
fi
threads=$(ls /proc/$app/task | wc -l); [ "$threads" -lt 60 ] || fail "$threads threads"
before=$SECONDS; kill -TERM $app; wait $app; code=$?
[ $code = 0 ] && [ $((SECONDS - before)) -le 4 ] || fail "end with code $code after $((SECONDS - before)) s"
! grep -q panicked /tmp/app.log || fail "a thread panicked"
echo "ok   $scenario: clean end"
