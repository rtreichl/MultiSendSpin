#!/bin/bash
# Runs inside the test container: one implementation, one codec, one group.
# Usage: player.sh rust|baseline CODEC BIT_DEPTH LOAD SECONDS SINK...
# LOSE=1 instead removes the first sink while it plays and listens on an unused one.
# RESTART=pause|skip measures after a pause of 5 s or a track change, use with SETTLE=0.
# ZONES=1 makes the first two sinks zones of one 7.1 card and records the channels of the card.
# WARM=1 keeps the sinks running like a sound card; an idle null sink renders 2 s ahead.
# The container gets three cores: the last one for the server, the others for players and load.
set -euo pipefail
impl=$1 codec=$2 bits=$3 load=$4 seconds=$5; shift 5
sinks=("$@")
out=/tmp/out; mkdir -p $out /run/pulse
IFS=, read -r c1 c2 c3 <<<"$(python3 -c 'import os; print(*sorted(os.sched_getaffinity(0)), sep=",")')"
export PULSE_SERVER=unix:/run/pulse/native LOG_LEVEL=${LOG_LEVEL:-warning}

PYTHONPATH=/tests taskset -c "$c3" /venv/bin/python /tests/server.py ${#sinks[@]} $out >$out/server.log 2>&1 &
taskset -cp "$c1,$c2" $$ >/dev/null

# Same command as the baseline's entrypoint.
pulseaudio --system --disallow-exit --exit-idle-time=-1 --daemonize=yes --log-target=stderr --log-level=error 2>$out/pulse.log
until pactl info >/dev/null 2>&1; do sleep 0.2; done
# norewinds: otherwise PulseAudio keeps back up to 12.5 ms of a recording without reporting it.
record=("${sinks[@]}")
if [ -n "${ZONES:-}" ]; then
    all=front-left,front-right,rear-left,rear-right,front-center,lfe,side-left,side-right
    pactl load-module module-null-sink sink_name=card rate=48000 channels=8 channel_map=$all format=float32le norewinds=1 >/dev/null
    for i in 0 1; do
        [ $i = 0 ] && pair=rear-left,rear-right || pair=side-left,side-right
        pactl load-module module-remap-sink sink_name="${sinks[$i]}" master=card channels=2 channel_map=front-left,front-right master_channel_map=$pair remix=false >/dev/null
        record[$i]=${sinks[$i]}@card@$pair
    done
fi
for sink in "${sinks[@]:${ZONES:+2}+0}" ${LOSE:+unused}; do
    pactl load-module module-null-sink sink_name="$sink" rate=48000 channels=2 format=float32le norewinds=1 >/dev/null
done

if [ -n "${WARM:-}" ]; then
    for sink in "${sinks[@]}"; do pacat --latency-msec=50 --device="$sink" /dev/zero & done
fi

until (: </dev/tcp/127.0.0.1/8927) 2>/dev/null; do sleep 0.2; done
[ "$impl" = rust ] && program=multisendspin || program=./MultiRoomAudio
(cd /app && exec $program) >$out/app.log 2>&1 &
app=$!
until curl -fs localhost:8096/api/startup | grep -q '"complete":true'; do sleep 0.3; done
for sink in "${sinks[@]}"; do
    curl -fsS -X POST localhost:8096/api/players -H 'Content-Type: application/json' -d "{
        \"name\":\"$sink\",\"device\":\"$sink\",\"serverUrl\":\"ws://127.0.0.1:8927/sendspin\",
        \"volume\":100,\"advertisedFormat\":\"$codec-48000-$bits\"}" >>$out/api.log
done
fail() { echo "$1" >&2; tail -n 30 $out/*.log >&2; exit 1; }
for _ in $(seq 300); do [ -s $out/play_start_us ] && break; sleep 0.1; done
[ -s $out/play_start_us ] || fail "stream did not start"
sleep "${SETTLE:-15}"

if [ -n "${LOSE:-}" ]; then
    (sleep 3; pactl unload-module "$(pactl list short modules | awk '/sink_name='"${sinks[0]}"' / {print $1}')") &
    monrec 10 $out unused || fail "recording failed"
    [ ! -d /out ] || { mkdir -p "/out/$impl-lose"; cp $out/*.log "/out/$impl-lose/"; }
    /venv/bin/python - "$impl" $out/unused.f32 <<'PY'
import json, sys
import numpy as np
audio = np.abs(np.fromfile(sys.argv[2], dtype="<f4").reshape(-1, 2)).max(axis=1)
heard = np.flatnonzero(audio > 1e-4)
print(json.dumps({"impl": sys.argv[1], "test": "sink removed", "recorded_s": round(len(audio) / 48000, 1),
                  "heard_on_unused_sink_ms": len(heard) / 48, "peak": round(float(audio.max()), 4)}))
PY
    pactl list short sink-inputs
    exit
fi

if [ "$load" != 0 ]; then
    for _ in $(seq "$load"); do (while :; do :; done) & hogs+=" $!"; done
fi
ticks() { awk '{print $14 + $15}' "/proc/$1/stat"; }
percent() { awk "BEGIN {printf \"%.2f\", ($(ticks "$1") - $2) * 100 / $seconds / $(getconf CLK_TCK)}"; }
pulse=$(pgrep -x pulseaudio)
app_before=$(ticks $app) pulse_before=$(ticks "$pulse")
monrec "$seconds" $out "${record[@]}" || fail "recording failed"
cpu=$(percent $app "$app_before") pulse_cpu=$(percent "$pulse" "$pulse_before")
[ "$load" = 0 ] || kill $hogs
curl -s localhost:8096/api/players >$out/players.json
curl -s "localhost:8096/api/players/${sinks[0]}/stats" >$out/stats.json
pss=$(awk '/^Pss:/ {print int($2 / 1024)}' /proc/$app/smaps_rollup)
PYTHONPATH=/tests /venv/bin/python /tests/measure.py $out "${sinks[@]}" >$out/result.json || fail "analysis failed"
echo "{\"impl\":\"$impl\",\"codec\":\"$codec\",\"bits\":$bits,\"load\":$load,\"seconds\":$seconds,\"cpu_percent\":$cpu,\"pulse_cpu_percent\":$pulse_cpu,\"pss_mb\":$pss,\"sinks\":$(cat $out/result.json)}"
[ ! -d /out ] || { mkdir -p "/out/$impl-$codec-$load"; cp $out/*.log $out/{players,stats}.json ${KEEP:+$out/*.f32 $out/*.idx $out/play_start_us} "/out/$impl-$codec-$load/"; }
