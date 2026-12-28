#!/bin/bash
# Home Assistant's side of MQTT against a real broker, in about half a minute: bash tests/mqtt.sh [IMAGE]
# Needs the image: docker build -t multisendspin -f docker/Dockerfile .
set -u
export MSYS_NO_PATHCONV=1
image=${1:-multisendspin}
id=$$
broker=mss-broker-$id
program=mss-mqtt-$id
network=mss-mqtt-net-$id
certs=$(mktemp -d) || exit 1
trap 'docker rm -f $broker $program $program-plain >/dev/null 2>&1; docker network rm $network >/dev/null; rm -f -- "$certs"/server/*.pem "$certs"/server/*.srl "$certs"/ca.key "$certs"/broker.csr "$certs"/extensions; rmdir -- "$certs/server" "$certs" 2>/dev/null || true' EXIT
failed=0
check() { # NAME COMMAND...
    local name=$1
    shift
    for _ in $(seq 40); do
        if "$@"; then
            echo "ok      $name"
            return
        fi
        sleep 0.25
    done
    echo "FAILED  $name"
    failed=1
}
mkdir "$certs/server" || exit 1
openssl req -x509 -nodes -newkey rsa:2048 -days 1 -subj '/CN=MQTT test CA' \
    -keyout "$certs/ca.key" -out "$certs/server/ca.pem" 2>/dev/null || exit 1
openssl req -nodes -newkey rsa:2048 -subj "/CN=$broker" \
    -keyout "$certs/server/key.pem" -out "$certs/broker.csr" 2>/dev/null || exit 1
printf 'subjectAltName=DNS:%s\nextendedKeyUsage=serverAuth\n' "$broker" >"$certs/extensions"
openssl x509 -req -days 1 -in "$certs/broker.csr" -CA "$certs/server/ca.pem" -CAkey "$certs/ca.key" \
    -CAcreateserial -extfile "$certs/extensions" -out "$certs/server/cert.pem" 2>/dev/null || exit 1
chmod 755 "$certs/server"
chmod 644 "$certs/server/"*.pem
server_certs=$(cd "$certs/server" && (pwd -W 2>/dev/null || pwd))
docker network create $network >/dev/null || exit 1
docker run -d --name $broker --network $network -v "$server_certs:/certs:ro" eclipse-mosquitto:2 sh -c '
    mosquitto_passwd -b -c /tmp/users mss secret 2>/dev/null; chmod 644 /tmp/users
    printf "allow_anonymous false\npassword_file /tmp/users\nlistener 1883\nlistener 8883\ncertfile /certs/cert.pem\nkeyfile /certs/key.pem\n" > /tmp/broker.conf
    exec mosquitto -c /tmp/broker.conf' >/dev/null || exit 1
docker run -d --name $program --network $network --restart unless-stopped -v "$server_certs/ca.pem:/test-ca.pem:ro" -e SSL_CERT_FILE=/test-ca.pem -e MOCK_HARDWARE=true -e WEB_URL=https://audio.example.test "$image" >/dev/null || exit 1
docker run -d --name $program-plain --network $network -e MOCK_HARDWARE=true -e MQTT_TLS=false "$image" >/dev/null || exit 1

mqtt() { docker exec $broker "mosquitto_$1" -h "$broker" -p 8883 --cafile /certs/ca.pem -u mss -P secret "${@:2}"; }
# Everything the broker keeps
kept() { mqtt sub -t '#' -v -W 1 2>/dev/null; }
topic() { kept | grep -F -- "$1" | grep -qF -- "$2"; }
gone() { ! kept | grep -qF -- "$1"; }
api() { docker exec $program curl -sf -X "$1" -H 'Content-Type: application/json' "localhost:8096/api$2" ${3:+-d "$3"}; }
says() { api GET "$1" | tr -d " " | grep -qF -- "$2"; }
log() { docker logs $program 2>&1 | grep -qF -- "$1"; }
settings() { api PUT /mqtt "{\"enabled\":$1,\"host\":\"$broker\",\"port\":${3:-8883},\"username\":\"mss\"${2:-}}" >/dev/null; }
plaintext_refused() { says /mqtt '"connected":false' && ! says /mqtt '"errorMessage":null'; }

check "the program runs" says /startup '"complete":true'
api POST /players '{"name":"Bad","device":"","serverUrl":"ws://127.0.0.1:1/sendspin"}' >/dev/null
api PUT /triggers/enabled '{"enabled":true}' >/dev/null
api POST /triggers/boards '{"boardId":"HID:QAAMZ","displayName":"Amps","channelCount":2,"boardType":"UsbHid"}' >/dev/null

settings true ',"password":"secret"' 1883
check "a remote plaintext listener gets no MQTT session" plaintext_refused
settings true ',"password":"wrong"'
check "a wrong password is reported" says /mqtt 'passwordiswrong'
check "the password is never shown" bash -c "! docker exec $program curl -s localhost:8096/api/mqtt | grep -q '\"wrong\"'"
settings true ',"password":"secret"'
check "connects" says /mqtt '"connected":true'
device=$(kept | grep -o 'multisendspin_[0-9a-f]*' | head -1)
base=multisendspin/$device
check "announces itself" topic "$base/availability" online
check "announces a restart button" topic "homeassistant/button/$device/restart/config" "$base/restart/set"
check "links to the HTTPS web interface" topic "homeassistant/button/$device/restart/config" '"configuration_url":"https://audio.example.test"'
check "reports a player without server" topic "/player_sendspin-" ON
check "says why" topic "/attributes" "Cannot connect to Music Assistant at 127.0.0.1"
check "reports the relay" topic "$base/relay_HID_QAAMZ_2 " OFF
mqtt pub -t "$base/relay_HID_QAAMZ_2/set" -m ON
check "switches the relay" says /triggers '"isOverridden":true'
check "reports the switched relay" topic "$base/relay_HID_QAAMZ_2 " ON
api DELETE /triggers/boards/HID:QAAMZ >/dev/null
check "a removed relay board disappears" gone QAAMZ
check "no update without Docker" topic "homeassistant/update/$device" '"title"'
check "and no button for it" gone "$base/update/set"

echo "-- broker away and back"
docker restart -t 1 $broker >/dev/null
# Without a volume the broker forgets everything, so all of it has to come again.
check "notices it" says /mqtt '"connected":false'
check "connects again" says /mqtt '"connected":true'
check "announces everything again" topic "homeassistant/button/$device/restart/config" "$base/restart/set"

echo "-- leftovers and restart"
started() { docker inspect -f '{{.State.StartedAt}}' $program; }
settings false
check "says offline when it leaves" topic "$base/availability" offline
mqtt pub -r -t "$base/restart/set" -m PRESS
mqtt pub -r -t "homeassistant/binary_sensor/$device/old/config" -m '{}'
before=$(started)
settings true
check "connects" says /mqtt '"connected":true'
check "leftovers are removed" gone "/old/config"
check "a kept command is removed" gone "$base/restart/set PRESS"
sleep 1
check "and did not run" [ "$before" = "$(started)" ]
mqtt pub -t "$base/restart/set" -m PRESS
restarted() { [ "$before" != "$(started)" ]; }
check "restarts the container" restarted
check "comes back by itself" says /mqtt '"connected":true'
check "is online again" topic "$base/availability" online

echo "-- MQTT_TLS=false"
plain() { docker exec $program-plain curl -sf -H 'Content-Type: application/json' localhost:8096/api/mqtt "$@"; }
plain -X PUT -d "{\"enabled\":true,\"host\":\"$broker\",\"port\":1883,\"username\":\"mss\",\"password\":\"secret\"}" >/dev/null
plain_connected() { plain | grep -q '"connected":true'; }
check "connects to the remote plaintext listener" plain_connected
exit $failed
