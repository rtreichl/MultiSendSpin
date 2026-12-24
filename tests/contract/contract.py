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
]

# Where we answer differently on purpose: call -> (status, compare the answer too).
INTENDED = {
    # The baseline creates the player and then fails to build its Location header.
    'POST /players {"name": "Küche 1", "device": "%s", "volume": 40}' % SINK: (201, False),
    # The baseline accepts values that amplify above 100 %.
    'PUT /players/Bad/volume {"volume": 135}': (400, False),
    'PUT %s/max-volume {"maxVolume": 180}' % DEVICE: (400, False),
}
# Not part of version 1, see docs/design.md.
DROPPED = {"$.endpoints.swagger is missing", "$.endpoints.providers is missing"}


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
        problems = [problem for problem in problems if problem not in DROPPED]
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
