#!/bin/bash
# Splits a virtual 7.1 card into zones and checks sound, replugging and restarts. Needs the image mss-test.
# Usage: zones.sh    runs all scenarios in parallel, about a minute
set -uo pipefail
if [ $# = 0 ]; then
    export MSYS_NO_PATHCONV=1
    root=$(cd "$(dirname "$0")/../.." && (pwd -W 2>/dev/null || pwd)); failed=0; pids=()
    for scenario in channels replug swap restart combine profile group moved; do
        timeout 120 docker run --rm --init -v "$root/tests/audio:/tests:ro" mss-test bash /tests/zones.sh $scenario & pids+=($!)
    done
    for pid in "${pids[@]}"; do wait "$pid" || failed=1; done
    exit $failed
fi

scenario=$1
export PULSE_SERVER=unix:/run/pulse/native NO_COLOR=1 PYTHONPATH=/tests PYTHONUNBUFFERED=1
all=front-left,front-right,rear-left,rear-right,front-center,lfe,side-left,side-right
mkdir -p /run/pulse
pulseaudio --system --disallow-exit --exit-idle-time=-1 --daemonize=yes --log-target=stderr --log-level=error 2>/tmp/pulse.log
until pactl info >/dev/null 2>&1; do sleep 0.2; done

# NUMBER [PORT]: a USB port that can return with another card number and name.
card() { pactl load-module module-null-sink sink_name=card_$1 rate=48000 channels=8 channel_map=$all "sink_properties='device.bus_path=/usb3/${2:-3-1}/sound/card$1'" >/dev/null; }
unplug() { pactl unload-module "$(pactl list short modules | awk -v n="sink_name=$1" '$3 == n {print $1}')"; }
start() { (cd /app && exec multisendspin) >>/tmp/app.log 2>&1 & app=$!; until curl -s localhost:8096/api/startup | grep -q '"complete":true'; do sleep 0.2; done; }
api() { curl -s -m 10 -X "$1" "localhost:8096/api$2" -H 'Content-Type: application/json' ${3:+-d "$3"}; }
fail() { echo "FAIL $scenario: $1"; pactl list short modules; pactl list short sinks; tail -n 30 /tmp/app.log; exit 1; }
ok() { echo "ok   $scenario: $1"; }
wait_for() { local start=$SECONDS limit=$1 text=$2; shift 2; until "$@"; do [ $((SECONDS - start)) -lt "$limit" ] || fail "no $text after $limit s"; sleep 0.3; done; ok "$text after $((SECONDS - start)) s"; }
zone() { api POST /sinks/remap "{\"name\":\"$1\",\"description\":\"Küche Süd\",\"masterSink\":\"$2\",\"channels\":$3,\"channelMappings\":$4,\"remix\":false}"; }
rear='[{"outputChannel":"front-left","masterChannel":"rear-left"},{"outputChannel":"front-right","masterChannel":"rear-right"}]'
state() { api GET /sinks/$1/status | grep -q "\"state\":\"$2\""; }
modules() { [ "$(pactl list short modules | grep -c "sink_name=$1 ")" = "$2" ]; }
volume() { pactl get-sink-volume $1 | grep -o '[0-9]*%' | head -1; }
# SINK: it carries any sound.
audible() { (timeout 1 parec -d "$1.monitor" --latency-msec=50 --format=s16le --channels=2 --rate=48000 2>/dev/null; true) | python3 -c 'import sys; sys.exit(not any(sys.stdin.buffer.read()))'; }
# SINK CHANNEL...: exactly these channels of the 7.1 sink carry sound.
heard() { local sink=$1; shift; (timeout 1.5 parec -d $sink.monitor --latency-msec=50 --format=s16le --channels=8 --rate=48000 --channel-map=$all 2>/dev/null; true) | python3 -c '
import array, sys
raw = sys.stdin.buffer.read(); data = array.array("h", raw[:len(raw) // 16 * 16])
got = [n for i, n in enumerate("'$all'".split(",")) if any(data[i::8])]
sys.exit(sorted(got) != sorted(sys.argv[1:]))' "$@"; }
music() {
    /venv/bin/python /tests/recovery_server.py first >/tmp/server.log 2>&1 &
    api POST /players "{\"name\":\"P\",\"device\":\"$1\",\"serverUrl\":\"ws://127.0.0.1:8927/sendspin\"}" >/dev/null
    api PUT /players/P/auto-resume '{"enabled":true}' >/dev/null
}

if [ $scenario = profile ]; then
    install -m 755 /tests/fake_card.sh /usr/local/bin/pactl; hash -r; pactl plug 2
else
    card 2
    if [ "$scenario" = swap ] || [ "$scenario" = group ]; then card 1 3-2; fi
fi
start
case $scenario in
channels)
    zone stereo card_2 2 "$rear" | grep -q '"state":"Loaded"' || fail "the zone was not created"
    zone mono card_2 1 '[{"outputChannel":"mono","masterChannel":"side-left"}]' | grep -q Loaded || fail "the mono zone was not created"
    [ "$(volume card_2)" = 80% ] || fail "volume of the card is $(volume card_2)"
    pactl list sinks | grep -q 'Description: Küche Süd' || fail "the description is wrong"
    zone wrong card_2 1 '[{"outputChannel":"mono","masterChannel":"aux0"}]' | grep -q 'has no channel' || fail "a missing channel was accepted"
    zone card_2 card_2 2 "$rear" | grep -q '"success":false' || fail "the name of the card was accepted"
    [ "$(api GET /sinks | grep -o '"name"' | wc -l)" = 2 ] || fail "a failed zone was saved"
    ok "zones created, wrong ones refused"
    tone() { api POST /sinks/$1/test-tone "{\"durationMs\":4000${2:+,\"channelName\":\"$2\"}}" >/tmp/tone & sleep 1; }
    tone stereo; heard card_2 rear-left rear-right || fail "stereo zone is heard elsewhere"; wait $!
    tone stereo front-right; heard card_2 rear-right || fail "one channel is heard elsewhere"; wait $!
    tone mono; heard card_2 side-left || fail "mono zone is heard elsewhere"; wait $!
    ok "no crosstalk"
    api PUT /sinks/mono/volume '{"volume":50}' >/dev/null; api POST /sinks/mono/reload | grep -q Loaded || fail "reload"
    [ "$(volume mono)" = 50% ] || fail "the volume was lost"
    api DELETE /sinks/mono >/dev/null; modules mono 0 && modules stereo 1 || fail "delete"
    ok "volume, reload and delete"
    line="load-module module-remap-sink sink_name=hand master=card_2 channels=2 channel_map=front-left,front-right master_channel_map=side-left,side-right remix=no"
    printf '# by hand\n%s\n' "$line" >/etc/pulse/default.pa; pactl ${line} >/dev/null
    api GET /sinks/import/scan | grep -q '"lineNumber":2' || fail "scan"
    api POST /sinks/import '{"lineNumbers":[2]}' | grep -q '"imported":\["hand"\]' || fail "import: $(api POST /sinks/import '{"lineNumbers":[2]}')"
    modules hand 1 && state hand Loaded || fail "the imported zone is not loaded once"
    grep -q '^# \[MRA-IMPORTED\] load-module' /etc/pulse/default.pa && grep -q "^$line" /etc/pulse/default.pa.mra-backup || fail "default.pa"
    ok "import" ;;
replug)
    zone z card_2 2 "$rear" >/dev/null; music z
    wait_for 25 "sound" heard card_2 rear-left rear-right
    for next in 3 2 5; do
        old=$(pactl list short sinks | grep -o 'card_[0-9]'); unplug $old
        wait_for 5 "zone lost" state z Error; sleep 1; card $next
        wait_for 5 "zone on card_$next" state z Loaded
        wait_for 20 "sound on card_$next" heard card_$next rear-left rear-right
        [ "$(volume card_$next)" = 80% ] || fail "volume of the card is $(volume card_$next)"
        [ "$(volume z)" = 100% ] || fail "volume of the zone is $(volume z)"
    done
    modules z 1 || fail "more than one module" ;;
swap)
    confirmed_hidden() { python3 -c '
import json, sys
reply = json.load(sys.stdin)
devices = reply.get("devices")
sys.exit(reply.get("message") != "Device list refreshed" or not isinstance(devices, list)
         or any(device["id"] == sys.argv[1] for device in devices))' "$1"; }
    # A rejected request must never count as a refresh that hid the card.
    printf '%s\n' '{"success":false,"message":"Device scan failed"}' | confirmed_hidden card_2 && fail "accepted a failed refresh"
    music card_2
    wait_for 25 "sound on the original card" audible card_2
    unplug card_1; unplug card_2
    waiting() { api GET /players/P | grep -q '"state":"WaitingForDevice"'; }
    wait_for 5 "player waiting for its card" waiting
    card 2 3-2 || fail "the other card did not replug"
    refreshed=$(api POST /devices/refresh) || fail "the device refresh request failed"
    confirmed_hidden card_2 <<< "$refreshed" || fail "the refreshed list did not confirm that card_2 was hidden"
    waiting || fail "player followed the reused name"
    card 1
    wait_for 20 "sound on the same USB port after renumbering" audible card_1
    audible card_2 && fail "sound reached the other card"
    api GET /players/P | grep -q '"device":"card_1"' || fail "player did not follow its card" ;;
group)
    pactl load-module module-null-sink sink_name=other rate=48000 channels=8 channel_map=$all >/dev/null
    until api GET /devices | grep -q '"other"'; do sleep 0.2; done
    api POST /sinks/combine '{"name":"both","slaves":["card_2","other"]}' | grep -q Loaded || fail "not created"
    music both
    wait_for 25 "sound on both outputs" audible card_2
    unplug card_1; unplug card_2
    card 2 3-2 # The other card, under the name that belongs to the group.
    left_out() { pactl list short modules | grep -q 'sink_name=both slaves=other[[:space:]]*$'; }
    wait_for 5 "group without the wrong card" left_out
    wait_for 15 "sound on the remaining output" audible other
    audible card_2 && fail "sound reached the wrong card"
    card 1
    wait_for 20 "sound on the returned card" audible card_1
    audible other || fail "the other output is missing"
    audible card_2 && fail "sound reached the wrong card"
    modules both 1 || fail "more than one module" ;;
moved)
    music card_2
    wait_for 25 "sound" audible card_2
    unplug card_2; sleep 1; card 2 3-3
    sleep 5; audible card_2 && fail "the card did not wait for the one that had its name"
    wait_for 50 "sound on another USB port" audible card_2 ;;
restart)
    zone z card_2 2 "$rear" >/dev/null; zone inner z 1 '[{"outputChannel":"mono","masterChannel":"front-left"}]' >/dev/null
    before=$(pactl list short modules | grep remap)
    kill -9 $app; wait $app 2>/dev/null; start
    [ "$before" = "$(pactl list short modules | grep remap)" ] || fail "zones were not taken over"
    ok "zones survive a restart of the program"
    api POST /sinks/z/reload >/dev/null; state inner Loaded && modules z 1 && modules inner 1 || fail "the inner zone did not return"
    ok "a zone in a zone returns"
    kill -9 $app; wait $app 2>/dev/null; pkill -9 -x pulseaudio; sleep 1; rm -rf /run/pulse/*
    start; pulseaudio --system --disallow-exit --exit-idle-time=-1 --daemonize=yes --log-level=error 2>/dev/null
    sleep 3; state z Error || fail "state without a card"; card 2
    wait_for 5 "inner zone with the late card" state inner Loaded ;;
combine)
    pactl load-module module-null-sink sink_name=other rate=48000 channels=8 channel_map=$all >/dev/null
    until api GET /devices | grep -q '"other"'; do sleep 0.2; done
    zone z card_2 2 "$rear" >/dev/null
    api POST /sinks/combine '{"name":"both","slaves":["z","other"]}' | grep -q Loaded || fail "not created"
    music both
    wait_for 25 "sound on the zone" heard card_2 rear-left rear-right
    quiet() { ! heard other; }
    quiet || fail "the other output is silent"
    unplug card_2; sleep 2; quiet || fail "the other output stopped"
    ok "the other output plays on"
    card 4; wait_for 5 "zone" state z Loaded
    wait_for 20 "sound on the returned zone" heard card_4 rear-left rear-right
    modules both 1 || fail "more than one module" ;;
profile)
    [ "$(cat /tmp/fake_card.suspend | tr '\n' ,)" = "alsa_output.alsa_card_2.analog-stereo 1,alsa_output.alsa_card_2.analog-stereo 0," ] || fail "outputs were not reset at the start"
    cards=/cards/alsa_card.alsa_card_2 surround=analog-surround-71
    master() { echo alsa_output.alsa_card_$1.$surround; }
    music alsa_output.alsa_card_2.analog-stereo
    playing() { api GET /players | grep -q '"state":"Playing"'; }
    wait_for 25 "stereo" playing
    api PUT $cards/profile "{\"profile\":\"output:$surround\"}" | grep -q '"success":true' || fail "profile"
    api GET /players | grep -q "\"device\":\"$(master 2)\"" || fail "the player did not follow"
    wait_for 20 "7.1" playing
    [ "$(volume $(master 2))" = 80% ] || fail "volume of the card is $(volume $(master 2))"
    zone z $(master 2) 2 "$rear" | grep -q Loaded || fail "zone"
    api PUT /players/P '{"device":"z"}' >/dev/null; api POST /players/P/restart >/dev/null
    wait_for 20 "sound in the zone only" heard $(master 2) rear-left rear-right
    # Like a card behind a relay: it comes back with its default profile and maybe another number.
    for next in 3 2; do
        pactl unplug; wait_for 5 "zone lost" state z Error; sleep 1; echo 3 >/tmp/fake_card.refuse; pactl plug $next
        wait_for 6 "zone on card $next" state z Loaded
        wait_for 20 "sound on card $next" heard $(master $next) rear-left rear-right
        [ "$(volume $(master $next))" = 80% ] || fail "volume of the card is $(volume $(master $next))"
        grep -q "analog-stereo" /app/config/custom-sinks.yaml && fail "the zone follows the wrong profile"
    done
    pactl unplug; kill $app; wait $app 2>/dev/null; start; sleep 1; pactl plug 4
    wait_for 6 "zone on a card that came after the start" state z Loaded
    # Music does not start by itself after the program was restarted.
    api POST /sinks/z/test-tone '{"durationMs":3000}' >/dev/null & sleep 1
    heard $(master 4) rear-left rear-right || fail "no tone"; wait $!
    api PUT /cards/4/profile '{"profile":"output:analog-stereo"}' >/dev/null
    api GET /sinks/z | grep -q 'has no channel' || fail "stereo cannot carry the zone"
    api PUT /cards/4/profile "{\"profile\":\"output:$surround\"}" >/dev/null
    state z Loaded || fail "the zone did not return with its profile"
    api PUT /cards/4/profile '{"profile":"off"}' >/dev/null; state z Error || fail "off"
    api PUT /cards/4/profile "{\"profile\":\"output:$surround\"}" >/dev/null; state z Loaded || fail "on again"
    ok "changing the profile there and back"
    api PUT /cards/4/boot-mute '{"muted":true}' >/dev/null; pactl unplug; sleep 1; pactl plug 4
    wait_for 6 "zone on the muted card" state z Loaded
    pactl get-sink-mute $(master 4) | grep -q yes || fail "the card is not muted" ;;
esac
grep -qi panic /tmp/app.log && fail "panic"
echo "good $scenario"
