#!/bin/bash
# Reads a config folder of the baseline, restarts, and starts under bad conditions. Needs the image mss-test-baseline,
# built like in tests/audio/Dockerfile for the comparison.
set -euo pipefail
if [ "${1:-}" != inside ]; then
    root=$(cd "$(dirname "$0")/../.." && (pwd -W 2>/dev/null || pwd))
    MSYS_NO_PATHCONV=1 exec timeout 100 docker run --rm --init -v "$root/tests/contract:/c:ro" \
        -v "$root/wwwroot:/app/wwwroot:ro" mss-test-baseline bash /c/config.sh inside
fi
export LOG_LEVEL=warning NO_COLOR=1 MOCK_HARDWARE=true
cd /app; base=localhost:8096/api json='Content-Type: application/json'
sink=alsa_output.pci-0000_00_1f.3.analog-stereo usb=alsa_output.usb-Schiit_Audio_Schiit_Modi_3-00.analog-stereo
fail() { echo "FAIL $1"; tail -n 30 /tmp/app.log; exit 1; }
start() { "$@" >/tmp/app.log 2>&1 & app=$!; for _ in $(seq 100); do curl -fs $base/startup | grep -q '"complete":true' && return; sleep 0.2; done; fail "$1 did not start"; }
stop() { kill $app; wait $app || true; }
send() { curl -fsS -X "$1" "$base/$2" -H "$json" -d "$3" >/dev/null; }
save() { for path in players devices settings/buffer; do curl -fs "$base/$path" >"/tmp/$1-${path/\//-}.json"; done; }

start ./MultiRoomAudio
send POST players "{\"name\":\"Bad\",\"device\":\"$sink\",\"volume\":33,\"advertisedFormat\":\"opus-48000\"}"
send POST players "{\"name\":\"Flur\",\"device\":\"$usb\",\"volume\":44}"
send PUT players/Bad/offset '{"delayMs":120}'
send PUT players/Bad/auto-resume '{"enabled":true}'
send PUT "devices/$sink/alias" '{"alias":"Verstärker"}'
send PUT "devices/$usb/hidden" '{"hidden":true}'
send PUT "devices/$usb/max-volume" '{"maxVolume":60}'
send PUT settings/buffer '{"bufferSeconds":10}'
save baseline; stop; ls config
cp -r config /tmp/original
start multisendspin; save first; stop
start multisendspin; save second
# The maximum volume is not part of the answers, but it must survive when the file is written again.
send PUT "devices/$sink/alias" '{"alias":"Verstärker"}'; stop
grep -q 'max_volume: 60' config/devices.yaml || fail "the maximum volume was lost"
python3 - <<'PY'
import json
load = lambda run, name: json.load(open(f"/tmp/{run}-{name}.json"))
def pick(run):
    players = [{k: p[k] for k in ("name", "device", "startupVolume", "delayMs", "autoResume", "serverUrl")} for p in load(run, "players")["players"]]
    formats = {p["name"]: p["advertisedFormat"] for p in load(run, "players")["players"]}
    devices = load(run, "devices")["devices"]
    return sorted(players, key=str), formats["Bad"], sorted(devices, key=lambda d: d["id"]), load(run, "settings-buffer")["bufferSeconds"]
want = pick("baseline")
for run in "first", "second":
    got = pick(run)
    for a, b in zip(want[2], got[2]):
        wrong = {key: (a[key], b.get(key)) for key in a if a[key] != b.get(key)}
        assert not wrong, f"{run}: {a['id']}: {wrong}"
    assert want == got, f"{run}: {want}\n became {got}"
ids = [{p["name"]: p["clientId"] for p in load(run, "players")["players"]} for run in ("first", "second")]
assert ids[0] == ids[1] and len(set(ids[0].values())) == 2, ids
print("ok   the baseline's settings are read, players keep their identity after a restart")
PY

echo '  broken: [' >config/players.yaml; cp config/players.yaml /tmp/broken
start multisendspin
curl -fs localhost:8096/ | grep -q '<title>' || fail "no UI with a broken file"
[ "$(curl -s -o /dev/null -w '%{http_code}' -X POST $base/players -H "$json" -d "{\"name\":\"x\",\"device\":\"$sink\"}")" = 500 ] || fail "a broken file was accepted"
stop; cmp config/players.yaml /tmp/broken || fail "the broken file was overwritten"
echo "ok   a broken players.yaml does not block the start and stays untouched"

cp /tmp/original/players.yaml config/; export MOCK_HARDWARE=false PULSE_SERVER=unix:/none
start multisendspin
curl -fs localhost:8096/ | grep -q '<title>' || fail "no UI without PulseAudio"
curl -fs $base/startup; echo; curl -fs $base/players | grep -o '"state":"[A-Za-z]*"' | sort | uniq -c
curl -fs $base/diagnostics/download >/tmp/report || fail "no diagnostics"
curl -fsN -m 60 $base/diagnostics/stream | grep '^event: complete' || fail "no diagnostics stream"
stop; echo "ok   the UI and diagnostics work without PulseAudio"
wc -c /tmp/report; grep -aE '^(=|#)' /tmp/report | head -20
