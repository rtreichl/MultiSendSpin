#!/bin/bash
# Tests the image that is shipped: tests/image.sh [IMAGE]
set -u
export MSYS_NO_PATHCONV=1
cd "$(dirname "$0")/.."
image=${1:-multisendspin:latest} name=mss-image-$$ failed=0
clean() { docker rm -f $name $name-login $name-behind $name-open $name-any >/dev/null 2>&1; docker volume rm $name >/dev/null 2>&1; }
check() { local what=$1; shift; if "$@" >/dev/null 2>&1; then echo "ok      $what"; else echo "FAILED  $what"; failed=1; fi; }
inside() { docker exec $name sh -c "$1"; }
within() { local end=$((SECONDS + $1)); shift; until "$@" >/dev/null 2>&1; do [ $SECONDS -lt $end ] || return 1; sleep 0.3; done; }
clean
docker run -d --name $name -v $name:/app/config "$image" >/dev/null || exit 1
check "starts and reports healthy" within 20 inside 'curl -fs localhost:8096/api/health'
check "health check of the image" inside "$(docker inspect -f '{{index .Config.Healthcheck.Test 1}}' $name)"
check "web UI" inside 'curl -fs localhost:8096/ | grep -q "js/app.js" && curl -fs localhost:8096/js/app.js -o /dev/null'
check "the HTTP listener is not reachable on the network address" inside 'ip=$(hostname -i); test -n "$ip" && ! curl --noproxy "*" -s --connect-timeout 2 "http://$ip:8096/api/players"'
check "web UI brings its own layout, icons, font and live updates" inside 'for file in bootstrap/bootstrap.min.css bootstrap/bootstrap.bundle.min.js fontawesome/css/all.min.css fontawesome/webfonts/fa-solid-900.woff2 plex/plex.css plex/ibm-plex-sans-latin-400-normal.woff2 signalr/signalr.min.js; do curl -fs localhost:8096/lib/$file -o /dev/null || exit 1; done'
check "web UI brings its texts" inside 'for file in js/i18n.js translations/en.json translations/de.json; do curl -fs localhost:8096/$file -o /dev/null || exit 1; done'
inside 'pactl load-module module-null-sink sink_name=room' >/dev/null
check "finds audio outputs" within 10 inside 'curl -fs localhost:8096/api/devices | grep -q "\"room\""'
inside 'curl -fs -X POST localhost:8096/api/players -H "Content-Type: application/json" -d "{\"name\":\"Room\",\"device\":\"room\",\"serverUrl\":\"ws://127.0.0.1:1/sendspin\"}"' >/dev/null
check "keeps settings in /app/config" inside 'grep -q "Room" /app/config/players.yaml'
check "runs relays without USB devices" inside 'curl -fs localhost:8096/api/triggers/devices/all'
check "all libraries are there" inside '! ldd /usr/local/bin/multisendspin /usr/bin/pactl /usr/bin/pulseaudio $(find /usr/lib -path "*pulse*" -name "*.so") 2>&1 | grep "not found"'
inside 'curl -fs -X POST localhost:8096/api/sinks/remap -H "Content-Type: application/json" -d "{\"name\":\"zone\",\"masterSink\":\"room\",\"channels\":2,\"channelMappings\":[{\"outputChannel\":\"front-left\",\"masterChannel\":\"front-left\"},{\"outputChannel\":\"front-right\",\"masterChannel\":\"front-right\"}],\"remix\":false}"' >/dev/null
docker restart -t 15 $name >/dev/null
check "healthy although the sound card of a zone is gone" within 20 inside 'curl -fs localhost:8096/api/sinks | grep zone | grep -qv "\"state\":\"Loaded\"" && curl -fs localhost:8096/api/startup | grep -q "\"complete\":true" && curl -fs localhost:8096/api/health'
docker run -d --name $name-login -e MOCK_HARDWARE=true -e WEB_PASSWORD=secret "$image" >/dev/null
login() { docker exec $name-login sh -c "$1"; }
code="curl -s -o /dev/null -w %{http_code}" url=localhost:8096
check "with a password it still reports healthy" within 20 login "curl -fs $url/api/health"
check "asks for the password" test "$(login "$code $url/; $code $url/api/players; $code -X POST $url/hubs/status/negotiate")" = 401401401
check "only the client that failed authentication is throttled" test "$(login "$code -H 'X-Real-IP: 192.0.2.1' -u x:wrong $url/; $code -H 'X-Real-IP: 192.0.2.1' -u x:wrong $url/; $code -H 'X-Real-IP: 192.0.2.2' -u x:secret $url/")" = 401429200
check "the password opens the page" login "[ \"\$($code -u x:secret -c /tmp/jar $url/)\" = 200 ]"
check "an HTTPS proxy gets a Secure session cookie" login "curl -fsS -u x:secret -H 'X-Forwarded-Proto: https' -D - -o /dev/null $url/ | grep -qi '^set-cookie: .*; Secure'"
ws="-m 2 -H 'Connection: Upgrade' -H 'Upgrade: websocket' -H 'Sec-WebSocket-Version: 13' -H 'Sec-WebSocket-Key: MDEyMzQ1Njc4OWFiY2RlZg=='"
check "live updates need the cookie" test "$(login "$code $ws $url/hubs/status; $code -b /tmp/jar $ws $url/hubs/status")" = 401101
check "another origin cannot use the cookie for writes or live updates" test "$(login "$code -b /tmp/jar -H 'Origin: http://localhost:9000' -X POST $url/api/onboarding/reset; $code -b /tmp/jar -H 'Origin: http://localhost:9000' $ws $url/hubs/status")" = 403403
# The container with the password plays the proxy, the first one somebody else in the network.
address() { docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$1"; }
proxy=$(address $name-login)
docker run -d --name $name-behind -e MOCK_HARDWARE=true -e WEB_PASSWORD=secret -e TRUSTED_PROXY="$proxy" "$image" >/dev/null
docker run -d --name $name-open -e MOCK_HARDWARE=true -e WEB_URL=http://audio.example.test -e TRUSTED_PROXY="$proxy" "$image" >/dev/null
behind=http://$(address $name-behind):8096 open=http://$(address $name-open):8096
via="-H 'Host: audio.example.test' -H 'Origin: https://audio.example.test' -H 'X-Forwarded-Proto: https' -H 'X-Real-IP: 192.0.2.7'"
docker run -d --name $name-any -e MOCK_HARDWARE=true -e WEB_PASSWORD=secret -e TRUSTED_PROXY=any "$image" >/dev/null
any=http://$(address $name-any):8096
check "TRUSTED_PROXY=any lets in everybody with the password" within 20 inside "[ \"\$($code $any/; $code -u x:secret $any/; $code -u x:secret -X POST -H 'Origin: $any' $any/api/onboarding/reset; $code -u x:secret -X POST -H 'Origin: http://other.example.test' $any/api/onboarding/reset)\" = 401200200403 ]"
check "a trusted proxy on another computer is asked for the password" within 20 login "[ \"\$($code $via $behind/)\" = 401 ]"
cookie=$(login "curl -s -u x:secret $via -D - -o /dev/null $behind/" | tr -d '\r' | sed -n 's/^set-cookie: \(mss-[^;]*\);.*; Secure$/\1/Ip')
check "and gets a Secure session cookie" test -n "$cookie"
check "and can open the page, change something and get live updates" test "$(login "for request in $behind/ '-X POST $behind/api/onboarding/reset'; do $code $via -H 'Cookie: $cookie' \$request; done; $code $via -H 'Cookie: $cookie' $ws $behind/hubs/status")" = 200200101
check "nobody else gets in, even with the password, the cookie or the name of the proxy" test "$(inside "$code -u x:secret $behind/; $code -H 'Cookie: $cookie' $behind/api/players; $code -u x:secret -H 'X-Real-IP: $proxy' -H 'X-Forwarded-For: $proxy' $behind/")" = 403403403
for turn in 1 2 3; do inside "$code $behind/"; docker exec $name-behind sh -c "$code $behind/"; done >/dev/null # from two addresses in turn
check "the log names everybody who was refused, once" test "$(docker logs $name-behind 2>&1 | grep -o 'Refused [0-9.]*' | sort)" = "$(printf 'Refused %s\n' $(address $name) $(address $name-behind) | sort)"
check "without a password the proxy is not let in and the log says so" sh -c "docker exec $name-open curl -fs --retry 20 --retry-delay 1 --retry-connrefused localhost:8096/api/health && docker logs $name-open 2>&1 | grep -q 'TRUSTED_PROXY is ignored: ' && ! docker exec $name-login curl -s --connect-timeout 2 $open/"
check "the log says that WEB_URL needs https" sh -c "docker logs $name-open 2>&1 | grep -q 'WEB_URL is ignored: '"
start=$SECONDS
docker stop -t 15 $name >/dev/null
check "ends by itself after docker stop" test $((SECONDS - start)) -lt 10 -a "$(docker inspect -f '{{.State.ExitCode}}' $name)" = 0
check "reports the end" sh -c "docker logs $name 2>&1 | grep -q 'Shutting down'"
size=$(docker save "$image" | gzip -6 | wc -c)
check "compressed size $((size / 1000000)) MB of at most 100 MB" test "$size" -le 100000000
[ $failed = 0 ] || docker logs $name 2>&1 | tail -40
clean
exit $failed
