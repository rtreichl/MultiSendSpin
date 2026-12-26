#!/bin/bash
# Updates over MQTT, good and bad ones, in about a minute: bash tests/update.sh [IMAGE]
# Everything happens in Dockers of their own, with a registry each, so that the containers and images
# of this computer stay as they are. The parts run at the same time.
set -u
export MSYS_NO_PATHCONV=1
cd "$(dirname "$0")/.."
image=${1:-multisendspin:latest}
if [ -z "${PART:-}" ]; then
    for helper in eclipse-mosquitto:2 registry:2; do
        docker image inspect $helper >/dev/null 2>&1 || docker pull -q $helper >/dev/null || exit 1
    done
    parts=() failed=0
    for part in bad good silent power; do PART=$part bash tests/update.sh "$image" & parts+=($!); done
    for part in "${parts[@]}"; do wait "$part" || failed=1; done
    exit $failed
fi
dind=mss-update-$PART-$$
failed=0
inside() { docker exec -i $dind sh -c "$1"; }
clean() { # Says why, also if the test gives up early.
    [ $failed = 0 ] || {
        inside 'docker ps -a; echo "-- broker"; docker logs --tail 15 broker; echo "-- program"
            docker logs --tail 40 multisendspin; echo "-- MQTT"; docker exec tool curl -s localhost:8123/api/mqtt
            cat /root/mss-config/update.yaml' || docker logs --tail 20 $dind
    } 2>&1 | sed "s/^/[$PART] /"
    docker rm -fv $dind >/dev/null 2>&1
}
trap clean EXIT
check() { # NAME COMMAND...
    local name=$1 end=$((SECONDS + (failed ? 5 : 40))) # What follows a failure mostly fails, too.
    shift
    until "$@" >/dev/null 2>&1; do
        if [ $SECONDS -ge $end ]; then
            echo "FAILED  $name"
            failed=1
            return 1
        fi
        sleep 0.5
    done
    echo "ok      $name"
}
# Like on a real computer, /run is empty after a power failure.
docker run -d --privileged --name $dind --tmpfs /run -e DOCKER_TLS_CERTDIR= docker:dind >/dev/null || exit 1
check "Docker for the test runs" inside 'docker info' || exit 1
docker save "$image" eclipse-mosquitto:2 registry:2 | inside 'docker load' >/dev/null
docker cp docker/docker-compose.yml $dind:/root/docker-compose.yml >/dev/null
inside "docker tag $image base && mkdir -p /root/mss-config
    run='docker run -d --restart always --network host'
    \$run registry:2 >/dev/null
    \$run --name broker eclipse-mosquitto:2 mosquitto >/dev/null
    \$run --name tool --init --entrypoint sleep base infinity >/dev/null
    cat > /root/docker-compose.override.yml" <<'YAML'
services:
  multisendspin:
    image: localhost:5000/mss:latest
    environment:
      MOCK_HARDWARE: "true"
      UPDATE_IMAGE: localhost:5000/mss:latest
      UPDATE_URL: file:///app/config/release.json
      WEB_PORT: "8123"
    volumes:
      - /var/run/docker.sock:/var/run/docker.sock
YAML
# The other name of the registry leaves the image that the program uses alone.
publish() { # VERSION [MORE]
    printf '%s\n' 'FROM base' "LABEL org.opencontainers.image.version=$1" "ENV APP_VERSION=$1" \
        'HEALTHCHECK --interval=1s --start-interval=1s --start-period=15s --retries=3 CMD curl -fs localhost:8123/api/health' "${2:-}" |
        inside 'docker build -q -t 127.0.0.1:5000/mss:latest - && docker push -q 127.0.0.1:5000/mss:latest' >/dev/null
}
api() { inside "docker exec tool curl -sf -X $1 -H 'Content-Type: application/json' localhost:8123/api$2 ${3:+-d '$3'}"; }
says() { api GET "$1" | grep -qF -- "$2"; }
topic() { inside "docker exec broker mosquitto_sub -t '#' -v -W 1" | grep -F -- "$1" | grep -qF -- "$2"; }
container() { inside 'docker inspect -f {{.Id}} multisendspin'; }
install() { inside "docker exec broker mosquitto_pub -t $base/update/set -m INSTALL"; }
alone() { [ "$(inside 'docker ps -aq' | wc -l)" = 4 ]; } # with registry, broker and tool
fails() { # NAME MESSAGE
    install
    check "$1: reported" topic "$base/update/attributes" "$2"
    check "$1: the old version runs" says /health '"version":"1.0.0"'
    check "$1: not in progress any more" topic "$base/update " '"in_progress":false'
    check "$1: the container is the old one" [ "$(container)" = "$old" ]
    check "$1: nothing left behind" alone
}

stopping=
# It takes twelve seconds to stop, so that the power can fail meanwhile.
[ $PART != power ] || stopping='ENTRYPOINT ["sh", "-c", "trap \"sleep 12\" TERM; /entrypoint.sh & wait"]'
publish 1.0.0 "$stopping"
echo '{"tag_name":"v1.1.0","html_url":"https://example.org/1.1.0"}' | inside 'cat > /root/mss-config/release.json'
inside 'cd /root && docker compose up -d' >/dev/null 2>&1
check "the old version runs" says /startup '"complete":true' || exit 1
api POST /players '{"name":"Bad","device":"","serverUrl":"ws://127.0.0.1:1/sendspin"}' >/dev/null
api PUT /mqtt '{"enabled":true,"host":"localhost","port":1883}' >/dev/null
check "Home Assistant sees the new version" topic /update '"latest_version":"1.1.0"'
check "and can install it" topic homeassistant/update/ '"payload_install":"INSTALL"' || exit 1
base=multisendspin/$(inside 'grep instance_id /root/mss-config/mqtt.yaml' | sed 's/.*: *\(.\{8\}\).*/multisendspin_\1/')
old=$(container)
inside 'docker inspect -f {{.Image}} multisendspin > /root/old'

if [ $PART = bad ]; then
    fails "image not published yet" "still version 1.0.0"
    publish 1.1.0 'ENTRYPOINT ["false"]'
    fails "new version crashes" "does not start"
    publish 1.1.0 'HEALTHCHECK --interval=1s --retries=2 CMD false'
    fails "new version is not healthy" "does not work"
    inside 'cd /root && docker compose up -d' >/dev/null 2>&1
    check "after a failed update: compose stays with the old version" [ "$(container)" = "$old" ]
elif [ $PART = silent ]; then
    # The web page works, but there is no PulseAudio.
    publish 1.1.0 'ENTRYPOINT ["env", "-u", "MOCK_HARDWARE", "PULSE_SERVER=unix:/nowhere", "multisendspin"]'
    kept() { inside "docker inspect $old"; }
    install
    check "new version without sound: its page answers" says "" '"version":"1.1.0"'
    # Meanwhile it cannot reach Docker for a moment. The updater looks every two seconds.
    inside 'docker exec multisendspin sh -c "mv /usr/bin/curl /tmp && sleep 5; mv /tmp/curl /usr/bin"'
    check "new version without sound: the old one is kept" kept
    docker restart -t 30 $dind >/dev/null
    check "new version without sound: the computer restarts meanwhile" inside 'docker info'
    check "new version without sound: the old one is still kept" kept
    check "new version without sound: the old version comes back" says /health '"version":"1.0.0"'
    check "new version without sound: reported" topic "$base/update/attributes" "does not work"
    check "new version without sound: the container is the old one" [ "$(container)" = "$old" ]
    check "new version without sound: nothing left behind" alone
elif [ $PART = power ]; then
    publish 1.1.0
    install
    check "power failure: the new container waits for the old one" inside 'docker ps -a --format "{{.Names}} {{.State}}" | grep -q "^multisendspin created"'
    sleep 1
    docker kill $dind >/dev/null && docker start $dind >/dev/null
    check "power failure: Docker is back" inside 'docker info'
    check "power failure: the new version runs" says /health '"version":"1.1.0"'
    check "power failure: nothing left behind" alone
    check "power failure: Home Assistant knows" topic "$base/update " '"installed_version":"1.1.0"'
    check "power failure: and no error" topic "$base/update/attributes" '"message":null'
else
    # What a power failure during an earlier update leaves behind
    inside 'docker create --name multisendspin-old base' >/dev/null
    publish 1.1.0
    install
    check "good update: the new version runs" says /health '"version":"1.1.0"'
    inside 'docker rm multisendspin-old' >/dev/null
    check "good update: the old container is gone" alone
    check "good update: a new container" [ "$(container)" != "$old" ]
    check "good update: the players are there" says /players '"name":"Bad"'
    check "good update: Home Assistant knows" topic "$base/update " '"installed_version":"1.1.0"'
    check "good update: own settings are kept" inside 'docker inspect multisendspin | grep -q "WEB_PORT=8123"'
    check "good update: the old image is removed" inside '! docker images -q --no-trunc | grep -q "$(cat /root/old)"'
    check "good update: it says so" inside 'docker logs multisendspin 2>&1 | grep -q "Updated to 1.1.0"'
    publish 1.2.0
    # As if nobody had looked at how the last update went
    inside 'echo "version: 1.1.0" > /root/mss-config/update.yaml'
    inside 'cd /root && docker compose pull && docker compose up -d' >/dev/null 2>&1
    check "update by hand: compose still knows the container" says /health '"version":"1.2.0"'
    check "update by hand: and there is only one" alone
    check "update by hand: the one before counts as good" inside 'docker logs multisendspin 2>&1 | grep -q "Updated to 1.2.0"'
fi
exit $failed
