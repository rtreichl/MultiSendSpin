"""Compares the REST API with answers recorded from the C# baseline.

record: python contract.py record http://127.0.0.1:18096
check:  python contract.py check  http://127.0.0.1:8096

Both servers must run with MOCK_HARDWARE=true and an empty config folder.
Only status codes, field names and JSON types are compared, not values.
"""

import json
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

FIXTURES = Path(__file__).parent / "fixtures.json"
SINK = "alsa_output.pci-0000_00_1f.3.analog-stereo"
DEVICE = "/devices/" + SINK
CARD = "/cards/alsa_card.pci-0000_05_04.0"
SURROUND = "alsa_output.pci-0000_05_04.0.analog-surround-71"
ZONE = {
    "name": "zone",
    "description": "Küche Süd",
    "masterSink": SURROUND,
    "channels": 2,
    "channelMappings": [
        {"outputChannel": "front-left", "masterChannel": "rear-left"},
        {"outputChannel": "front-right", "masterChannel": "rear-right"},
    ],
    "remix": False,
}

CALLS = [
    ("GET", "", None),
    ("GET", "/health", None),
    ("GET", "/startup", None),
    ("GET", "/onboarding/status", None),
    ("GET", "/players", None),
    ("GET", "/players/formats", None),
    ("GET", "/players/formats?device=" + SINK, None),
    ("GET", "/devices", None),
    ("GET", "/cards", None),
    ("GET", "/sinks", None),
    ("GET", "/triggers", None),
    ("GET", "/line-ins", None),
    ("GET", "/settings/buffer", None),
    ("PUT", "/settings/buffer", {"bufferSeconds": 20}),
    ("PUT", "/settings/buffer", {"bufferSeconds": 7}),
    ("POST", "/players", {"name": "Küche 1", "device": SINK, "volume": 40}),
    ("POST", "/players", {"name": "Küche 1"}),
    ("POST", "/players", {"name": ""}),
    ("GET", "/players", None),
    ("GET", "/players/K%C3%BCche%201", None),
    ("GET", "/players/K%C3%BCche%201/stats", None),
    ("GET", "/players/none", None),
    ("GET", "/players/none/stats", None),
    ("PUT", "/players/K%C3%BCche%201", {"volume": 30}),
    ("PUT", "/players/K%C3%BCche%201", {"name": "Bad", "advertisedFormat": "opus-48000"}),
    ("PUT", "/players/Bad/volume", {"volume": 35}),
    ("PUT", "/players/Bad/volume", {"volume": 135}),
    ("PUT", "/players/Bad/startup-volume", {"volume": 25}),
    ("PUT", "/players/Bad/offset", {"delayMs": 120}),
    ("PUT", "/players/Bad/offset", {"delayMs": 9000}),
    ("PUT", "/players/Bad/mute", {"muted": True}),
    ("PUT", "/players/Bad/auto-resume", {"enabled": True}),
    ("POST", "/players/Bad/restart", None),
    ("POST", "/players/Bad/stop", None),
    ("GET", "/players", None),
    ("POST", "/players/Bad/start", None),
    ("POST", "/players/none/stop", None),
    ("PUT", DEVICE + "/alias", {"alias": "Verstärker"}),
    ("PUT", DEVICE + "/hidden", {"hidden": True}),
    ("PUT", DEVICE + "/max-volume", {"maxVolume": 80}),
    ("PUT", DEVICE + "/max-volume", {"maxVolume": 180}),
    ("PUT", "/devices/none/alias", {"alias": "x"}),
    ("GET", DEVICE + "/hid-status", None),
    ("POST", DEVICE + "/test-tone", {"durationMs": 100}),
    ("POST", "/devices/refresh", None),
    ("GET", "/devices", None),
    ("GET", "/logs?skip=0&take=5&newestFirst=true", None),
    ("GET", "/logs?level=warning&category=Player&search=x&skip=0&take=5&newestFirst=false", None),
    ("DELETE", "/logs", None),
    ("POST", "/onboarding/create-players", {"players": [{"name": "Zwei", "device": SINK}, {"name": "Bad"}]}),
    ("POST", "/onboarding/create-players", {"players": []}),
    ("POST", "/onboarding/complete", {"devicesConfigured": 1, "playersCreated": 1}),
    ("POST", "/onboarding/skip", None),
    ("POST", "/onboarding/reset", None),
    ("DELETE", "/players/Zwei", None),
    ("DELETE", "/players/Bad", None),
    ("DELETE", "/players/Bad", None),
    ("GET", CARD, None),
    ("GET", "/cards/1", None),
    ("GET", "/cards/none", None),
    ("PUT", CARD + "/profile", {"profile": "output:analog-surround-51"}),
    ("PUT", CARD + "/profile", {"profile": "none"}),
    ("PUT", "/cards/none/profile", {"profile": "off"}),
    ("PUT", CARD + "/mute", {"muted": True}),
    ("PUT", CARD + "/boot-mute", {"muted": True}),
    ("PUT", CARD + "/max-volume", {"maxVolume": 60}),
    ("PUT", CARD + "/max-volume", {"maxVolume": 160}),
    ("GET", "/cards/saved", None),
    ("GET", "/cards", None),
    ("DELETE", CARD + "/saved", None),
    ("GET", "/sinks/channels", None),
    ("POST", "/sinks/remap", ZONE),
    ("POST", "/sinks/remap", ZONE),
    ("POST", "/sinks/remap", {**ZONE, "name": "bad name"}),
    ("POST", "/sinks/remap", {**ZONE, "name": "lost", "masterSink": ""}),
    ("POST", "/sinks/combine", {"name": "both", "slaves": [SINK, SURROUND]}),
    ("POST", "/sinks/combine", {"name": "one", "slaves": [SINK]}),
    ("GET", "/sinks", None),
    ("GET", "/sinks/zone", None),
    ("GET", "/sinks/none", None),
    ("GET", "/sinks/zone/status", None),
    ("POST", "/sinks/zone/reload", None),
    ("POST", "/sinks/none/reload", None),
    ("PUT", "/sinks/zone/volume", {"volume": 60}),
    ("PUT", "/sinks/zone/volume", {"volume": 160}),
    ("PUT", "/sinks/none/volume", {"volume": 60}),
    ("POST", "/sinks/zone/test-tone", {"durationMs": 100, "channelName": "front-left"}),
    ("POST", "/sinks/zone/test-tone", {"durationMs": 100}),
    ("GET", "/sinks/import/status", None),
    ("GET", "/sinks/import/scan", None),
    ("POST", "/sinks/import", {"lineNumbers": [9999]}),
    ("GET", "/devices", None),
    ("DELETE", "/sinks/zone", None),
    ("DELETE", "/sinks/zone", None),
    ("DELETE", "/sinks/both", None),
    ("GET", "/triggers/devices/all", None),
    ("PUT", "/triggers/enabled", {"enabled": True}),
    ("POST", "/triggers/boards", {"boardId": "MOCK001", "displayName": "Rack", "channelCount": 8, "boardType": "Ftdi"}),
    ("POST", "/triggers/boards", {"boardId": "MOCK001", "channelCount": 8, "boardType": "Ftdi"}),
    ("POST", "/triggers/boards", {"channelCount": 8, "boardType": "Ftdi"}),
    ("POST", "/triggers/boards", {"boardId": "MOCK002", "channelCount": 5, "boardType": "Ftdi"}),
    ("PUT", "/triggers/boards/MOCK001", {"startupBehavior": "AllOn"}),
    ("PUT", "/triggers/boards/none", {"startupBehavior": "AllOn"}),
    ("PUT", "/triggers/boards/MOCK001/2", {"channel": 2, "customSinkNames": [SINK], "offDelaySeconds": 5, "onDelaySeconds": 0.5}),
    ("PUT", "/triggers/boards/MOCK001/9", {"channel": 9, "customSinkNames": [], "offDelaySeconds": 5}),
    ("PUT", "/triggers/boards/MOCK001/2", {"channel": 2, "customSinkNames": [], "offDelaySeconds": 4000}),
    ("POST", "/triggers/boards/MOCK001/1/test", {"channel": 1, "on": True}),
    ("POST", "/triggers/boards/MOCK001/9/test", {"channel": 9, "on": True}),
    ("PUT", "/triggers/boards/MOCK001/2/override", {"channel": 2, "on": True}),
    ("GET", "/triggers", None),
    ("PUT", "/triggers/boards/MOCK001/2/override", {"channel": 2, "on": False}),
    ("POST", "/triggers/boards/MOCK001/reconnect", None),
    ("DELETE", "/triggers/boards/MOCK001/2", None),
    ("POST", "/triggers/boards", {"boardId": "MODBUS:/dev/ttyUSB0", "channelCount": 16, "boardType": "Modbus"}),
    ("PUT", "/triggers/boards/channel?boardId=MODBUS%3A%2Fdev%2FttyUSB0&channel=16", {"channel": 16, "customSinkNames": [SINK], "offDelaySeconds": 0}),
    ("POST", "/triggers/boards/test?boardId=MODBUS%3A%2Fdev%2FttyUSB0&channel=16", {"channel": 16, "on": True}),
    ("DELETE", "/triggers/boards/remove?boardId=MODBUS%3A%2Fdev%2FttyUSB0", None),
    ("POST", "/triggers/boards", {"channelCount": 2, "boardType": "Virtual"}),
    ("POST", "/triggers/boards", {"boardId": "GPIO:test", "boardType": "Gpio", "gpio": {"lines": [17, 27, 22], "activeLow": True}}),
    ("POST", "/triggers/boards", {"boardId": "GPIO:other", "boardType": "Gpio", "gpio": {"lines": [17], "activeLow": True}}),
    ("POST", "/triggers/boards", {"boardId": "GPIO:other", "boardType": "Gpio", "gpio": {"lines": [40], "activeLow": True}}),
    ("DELETE", "/triggers/boards/GPIO%3Atest", None),
    ("DELETE", "/triggers/boards/MOCK001", None),
    ("DELETE", "/triggers/boards/MOCK001", None),
    ("PUT", "/triggers/enabled", {"enabled": False}),
    ("GET", "/line-ins/devices", None),
    ("POST", "/line-ins", {"name": "Vinyl", "device": "mock.line-in", "serverId": "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE"}),
    ("POST", "/line-ins", {"name": "Tape", "device": "mock.line-in", "server": "ws://127.0.0.1:9", "serverId": "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE"}),
    ("POST", "/line-ins", {"name": " ", "device": "mock.line-in"}),
    ("POST", "/line-ins", {"name": "x" * 65, "device": "mock.line-in"}),
    ("POST", "/line-ins", {"name": "Tape", "device": "none", "serverId": "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE"}),
    ("POST", "/line-ins", {"name": "Tape", "device": "mock.line-in", "server": "http://127.0.0.1:9"}),
    ("POST", "/line-ins", {"name": "Tape", "device": "mock.line-in", "server": "ws://me@127.0.0.1:9"}),
    ("GET", "/line-ins", None),
    ("DELETE", "/line-ins/00000000-0000-0000-0000-000000000001", None),
    ("DELETE", "/line-ins/none", None),
    ("POST", "/line-ins/00000000-0000-0000-0000-000000000001/pair", None),
]

# Where we answer differently on purpose: call -> (status, compare the answer too).
INTENDED = {
    # The baseline creates the player and then fails to build its Location header.
    'POST /players {"name": "Küche 1", "device": "%s", "volume": 40}' % SINK: (201, False),
    # The baseline accepts values that amplify above 100 %.
    'PUT /players/Bad/volume {"volume": 135}': (400, False),
    'PUT %s/max-volume {"maxVolume": 180}' % DEVICE: (400, False),
    'PUT %s/max-volume {"maxVolume": 160}' % CARD: (400, False),
    # The baseline cannot do these in mock mode.
    "GET %s " % CARD: (200, False),
    "GET /cards/1 ": (200, False),
    'PUT /sinks/zone/volume {"volume": 60}': (200, False),
    'PUT /sinks/zone/volume {"volume": 160}': (400, False),
    # The baseline saves all cards at the start, this version only what the user changed.
    "GET /cards/saved ": (200, False),
    "DELETE %s/saved " % CARD: (200, False),
    # The baseline accepts a combination of one output.
    'POST /sinks/combine {"name": "one", "slaves": ["%s"]}' % SINK: (400, False),
    "POST /sinks/remap " + json.dumps({**ZONE, "name": "lost", "masterSink": ""}, ensure_ascii=False): (400, False),
}
# Not part of version 1, see docs/design.md.
DROPPED = {"$.endpoints.swagger is missing", "$.endpoints.providers is missing"}
# Line-ins that start by themselves and know their server.
NEW = {f"$[{i}].{field} is new" for i in range(2) for field in ("autoStart", "unknownServer")}
# How the relays of an FTDI board are wired.
NEW |= {"$.pinsInOrder is new", "$.boards[0].pinsInOrder is new"}


def call(base, method, path, body):
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(base + "/api" + path, data, method=method)
    if data is not None:
        request.add_header("Content-Type", "application/json")
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            status, raw = response.status, response.read()
    except urllib.error.HTTPError as error:
        status, raw = error.code, error.read()
    try:
        return status, json.loads(raw)
    except ValueError:
        return status, None


def differences(want, got, where="$"):
    """null in the recording says nothing about the type, so it matches anything."""
    if want is None or got is None:
        return []
    if isinstance(want, bool) or isinstance(got, bool):
        same = isinstance(want, bool) and isinstance(got, bool)
        return [] if same else [f"{where}: {want!r} became {got!r}"]
    if isinstance(want, (int, float)) and isinstance(got, (int, float)):
        return []
    if type(want) is not type(got):
        return [f"{where}: {want!r} became {got!r}"]
    found = []
    if isinstance(want, dict):
        found += [f"{where}.{key} is missing" for key in want.keys() - got.keys()]
        found += [f"{where}.{key} is new" for key in got.keys() - want.keys()]
        for key in want.keys() & got.keys():
            found += differences(want[key], got[key], f"{where}.{key}")
    if isinstance(want, list) and want and got:
        found += differences(want[0], got[0], where + "[0]")
    return found


def main():
    mode, base = sys.argv[1], sys.argv[2].rstrip("/")
    for _ in range(60):
        try:
            if call(base, "GET", "/startup", None)[1]["complete"]:
                break
        except (OSError, TypeError, KeyError):
            pass
        time.sleep(0.5)
    recorded = [] if mode == "record" else json.loads(FIXTURES.read_text("utf-8"))
    results, failed = [], 0
    for index, (method, path, body) in enumerate(CALLS):
        status, answer = call(base, method, path, body)
        name = f"{method} {urllib.parse.unquote(path)} {'' if body is None else json.dumps(body, ensure_ascii=False)}"
        if mode == "record":
            results.append({"call": name, "status": status, "answer": answer})
            print(status, name)
            continue
        want = recorded[index]
        assert want["call"] == name, "the recording is older than the list of calls"
        expected, compare = INTENDED.get(name, (want["status"], True))
        problems = differences(want["answer"], answer) if compare else []
        problems = [problem for problem in problems if problem not in DROPPED | NEW]
        if method == "POST" and path == "/onboarding/create-players" and body["players"]:
            problems = [problem for problem in problems if problem != "$.createdIndices is new"]
            if not isinstance(answer, dict) or answer.get("createdIndices") != [0]:
                problems.append("expected the batch to identify the first request entry as created")
        if expected != status:
            problems.insert(0, f"status {expected} became {status}: {answer}")
        failed += bool(problems)
        print("FAIL" if problems else "ok  ", name)
        for problem in problems:
            print("      ", problem)
    if mode == "record":
        FIXTURES.write_text(json.dumps(results, ensure_ascii=False, indent=1) + "\n", "utf-8")
    else:
        print(f"{len(CALLS) - failed} of {len(CALLS)} calls match")
        sys.exit(failed > 0)


if __name__ == "__main__":
    main()
