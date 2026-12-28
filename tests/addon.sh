#!/bin/bash
# Tests the image as a Home Assistant add-on: tests/addon.sh [IMAGE]
# A second container plays Home Assistant OS: Supervisor API and PulseAudio. Needs the image mss-test for that.
set -u
export MSYS_NO_PATHCONV=1
cd "$(dirname "$0")/.."
image=${1:-multisendspin:latest} name=mss-addon-$$ os=mss-addon-os-$$ port=62345 failed=0
clean() { docker rm -f $name $os $name-broker >/dev/null 2>&1; docker volume rm $name $os >/dev/null 2>&1; docker network rm $name >/dev/null 2>&1; }
trap clean EXIT
check() { local what=$1; shift; if "$@" >/dev/null 2>&1; then echo "ok      $what"; else echo "FAILED  $what"; failed=1; fi; }
inside() { docker exec $name sh -c "$1"; }
host() { docker exec $os sh -c "$1"; }
within() { local end=$((SECONDS + $1)); shift; until "$@" >/dev/null 2>&1; do [ $SECONDS -lt $end ] || return 1; sleep 0.3; done; }
option() { sed -n "/^$1:/,/^[a-z]/s/^  \([a-z_]*\):.*/\1/p" "$2" | sort; }

check "same version as the program" test "$(sed -n 's/^version: "\(.*\)"/\1/p' addon/config.yaml)" = "$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
check "every option has a schema and a text" test -n "$(option options addon/config.yaml)" -a "$(option options addon/config.yaml)" = "$(option schema addon/config.yaml)" -a \
    "$(option options addon/config.yaml)" = "$(option configuration addon/translations/en.yaml)"

# The network of Home Assistant. Its own address there is 172.30.32.2.
docker network create --subnet 172.30.32.0/24 $name >/dev/null || exit 1
docker run -d --name $os --init --network $name --ip 172.30.32.3 --add-host supervisor:127.0.0.1 -v $os:/run/audio mss-test sh -c '
    mkdir -p /run/pulse && chmod 777 /run/audio && pulseaudio --system --disallow-exit --exit-idle-time=-1 --daemonize=yes --log-level=error
    export PULSE_SERVER=unix:/run/pulse/native
    until pactl info; do sleep 0.2; done
    pactl load-module module-null-sink sink_name=card channels=8 channel_map=surround-71
    pactl load-module module-null-sink sink_name=somebody_else
    pactl load-module module-native-protocol-unix auth-anonymous=1 socket=/run/audio/pulse.sock
    exec python3 -c "
import http.server, socketserver, threading
class Supervisor(http.server.BaseHTTPRequestHandler):
    way = \"token\"
    def log_message(self, *_):
        pass
    def allowed(self):
        return self.headers[\"Authorization\"] == \"Bearer secret\"
    def do_GET(self):
        known = self.path == \"/addons/self/info\" and self.allowed()
        self.send_response(200 if known else 403)
        self.end_headers()
        self.wfile.write(b\"{\\\"result\\\": \\\"ok\\\", \\\"data\\\": {\\\"ingress_port\\\": '$port'}}\")
    def do_POST(self):
        known = self.path == \"/addons/self/restart\" and self.allowed()
        open(\"/tmp/restart\", \"w\").write(self.way) if known else None
        self.send_response(200 if known else 403)
        self.end_headers()
class Socket(Supervisor):
    way = \"socket\"
    def allowed(self):
        return True
threading.Thread(target=socketserver.UnixStreamServer(\"/run/audio/supervisor.sock\", Socket).serve_forever).start()
http.server.HTTPServer((\"127.0.0.1\", 80), Supervisor).serve_forever()"' >/dev/null || exit 1
check "Home Assistant OS is simulated" within 20 host 'test -S /run/audio/pulse.sock && curl -s -o /dev/null http://supervisor/'
[ $failed = 0 ] || { docker logs $os 2>&1 | tail; exit 1; }
modules() { host 'PULSE_SERVER=unix:/run/pulse/native pactl list short modules' | cut -f2,3 | sort; }
before=$(modules)

docker volume create $name >/dev/null
docker run --rm -v $name:/data --entrypoint sh "$image" -c 'echo "{\"log_level\": \"debug\", \"reset_sinks\": true}" > /data/options.json'
docker run -d --name $name --network container:$os -v $os:/run/audio -v $name:/data -e SUPERVISOR_TOKEN=secret "$image" >/dev/null
api="curl -fs localhost:$port/api"
check "answers on the ingress port" within 20 inside "$api/startup | grep -q '\"complete\":true'"
check "health check of the image" inside "$(docker inspect -f '{{index .Config.Healthcheck.Test 1}}' $name)"
check "knows that it is an add-on" sh -c "docker logs $name 2>&1 | grep -q '(haos), config in /data'"
from() { # ADDRESS PATH [CURL OPTIONS]
    local ip=$1 path=$2; shift 2
    docker run --rm --network $name --ip "$ip" --entrypoint curl mss-test -s -o /dev/null -w '%{http_code}' "$@" "http://172.30.32.3:$port$path"
}
check "Home Assistant may open it" test "$(from 172.30.32.2 /)" = 200
check "nobody else may open it" test "$(from 172.30.32.9 /)$(from 172.30.32.9 /api/players)" = 403403
check "starts no PulseAudio of its own" inside '! pidof pulseaudio'
check "finds the outputs of Home Assistant" inside "$api/devices | grep -q '\"card\"'"
zone='{"name":"kitchen","masterSink":"card","channels":2,"channelMappings":[{"outputChannel":"front-left","masterChannel":"rear-left"},{"outputChannel":"front-right","masterChannel":"rear-right"}],"remix":false}'
check "creates a zone" inside "$api/sinks/remap -H 'Content-Type: application/json' -d '$zone'"
check "the zone is in the PulseAudio of Home Assistant" sh -c "docker exec -e PULSE_SERVER=unix:/run/pulse/native $os pactl list short sinks | grep -q kitchen"
docker run -d --name $name-broker --network container:$os eclipse-mosquitto:2 mosquitto -c /mosquitto-no-auth.conf >/dev/null
inside "$api/mqtt -X PUT -H 'Content-Type: application/json' -d '{\"enabled\":true,\"host\":\"127.0.0.1\",\"port\":1883}'" >/dev/null
check "connects to Home Assistant over MQTT" within 10 inside "$api/mqtt | grep -q '\"connected\":true'"
id=multisendspin/multisendspin_$(inside "sed -n 's/^instance_id: \(.\{8\}\).*/\1/p' /data/mqtt.yaml")
check "leaves updates to Home Assistant" sh -c "docker exec $name-broker mosquitto_sub -t '#' -v -W 1 | grep restart/config && ! docker exec $name-broker mosquitto_sub -t 'homeassistant/update/#' -W 1 | grep ."
check "gives no address, because only Home Assistant can open it" sh -c "! docker exec $name-broker mosquitto_sub -t '#' -v -W 1 | grep configuration_url"
docker exec $name-broker mosquitto_pub -t $id/restart/set -m PRESS
check "a restart is left to the Supervisor" within 10 host 'grep -q token /tmp/restart'
check "and the program waits for it" inside "$api/health"
check "keeps settings in /data" inside 'grep -q kitchen /data/custom-sinks.yaml'
docker stop -t 15 $name >/dev/null
check "ends by itself" test "$(docker inspect -f '{{.State.ExitCode}}' $name)" = 0
check "leaves the PulseAudio of Home Assistant as it was" test "$(modules)" = "$before"
docker start $name >/dev/null
check "the zone is back after a restart" within 20 sh -c "docker exec -e PULSE_SERVER=unix:/run/pulse/native $os pactl list short sinks | grep -q kitchen"
docker stop -t 15 $name >/dev/null
docker run --rm -v $name:/data --entrypoint sh "$image" -c 'echo "{\"password\": \"secret\"}" > /data/options.json'
docker start $name >/dev/null
check "it starts with a legacy password option" within 20 inside "$api/startup | grep -q '\"complete\":true'"
check "even a valid legacy password never grants direct HTTP access" test "$(from 172.30.32.9 / -u x:secret)" = 403
check "ingress still works" test "$(from 172.30.32.9 /)$(from 172.30.32.2 /)" = 403200
docker rm -f $name >/dev/null
docker run -d --name $name --network container:$os -v $os:/run/audio -v $name:/data -e SUPERVISOR_SOCKET=/run/audio/supervisor.sock "$image" >/dev/null
check "it starts with the socket of the Supervisor instead of a token" within 20 inside "$api/mqtt | grep -q '\"connected\":true'"
docker exec $name-broker mosquitto_pub -t $id/restart/set -m PRESS
check "and restarts through it" within 10 host 'grep -q socket /tmp/restart'
[ $failed = 0 ] || docker logs $name 2>&1 | tail -40
exit $failed
