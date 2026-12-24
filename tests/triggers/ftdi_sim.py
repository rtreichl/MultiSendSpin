"""A simulated FT245 relay board on the virtual USB controller of the kernel (vhci_hcd).

Tests the real USB code of a running server, also unplugging. Started by run.sh, which passes the
address of the server and its container. It knows the chip only from its documentation, so a real
board can still behave differently.
"""

import json
import socket
import struct
import subprocess
import sys
import threading
import time
import urllib.request

VHCI = "/sys/devices/platform/vhci_hcd.0/"
STRINGS = ["Denkovi", "FT245R USB FIFO", "SIM00001"]
DEVICE = struct.pack("<BBHBBBBHHHBBBB", 18, 1, 0x0200, 0, 0, 0, 8, 0x0403, 0x6001, 0x0600, 1, 2, 3, 1)
CONFIG = (
    struct.pack("<BBHBBBBB", 9, 2, 32, 1, 1, 0, 0x80, 45)
    + struct.pack("<9B", 9, 4, 0, 0, 2, 255, 255, 255, 2)
    + struct.pack("<BBBBHB", 7, 5, 0x81, 2, 64, 0)
    + struct.pack("<BBBBHB", 7, 5, 0x02, 2, 64, 0)
)
FTDISN = "FTDISN:" + STRINGS[2].encode().hex().upper()


class Board:
    """Plugged in from the start. Without power, pins and mode are lost like on the real chip."""

    def __init__(self):
        self.pins, self.mode, self.unread, self.writes = 0, 0, 0, []
        # Pins that always read as high.
        self.stuck = 0
        ours, theirs = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
        self.socket, self.waiting = ours, {}
        threading.Thread(target=self.serve, daemon=True).start()
        with open(VHCI + "attach", "w") as attach:
            # port, socket, device id, full speed
            attach.write(f"0 {theirs.fileno()} 65538 2")
        theirs.close()

    def unplug(self):
        with open(VHCI + "detach", "w") as detach:
            detach.write("0")

    def read(self, size):
        data = b""
        while len(data) < size:
            part = self.socket.recv(size - len(data))
            if not part:
                raise EOFError
            data += part
        return data

    def reply(self, seq, status, data=b"", length=None):
        length = len(data) if length is None else length
        self.socket.sendall(struct.pack(">5I iIiii 8x", 3, seq, 0, 0, 0, status, length, 0, 0, 0) + data)

    def serve(self):
        try:
            while True:
                command, seq, _, incoming, endpoint, a, size, _, _, _, setup = struct.unpack(
                    ">5I IIiii 8s", self.read(48)
                )
                if command == 2:
                    status = -104 if self.waiting.pop(a, None) else 0
                    self.socket.sendall(struct.pack(">5I i 24x", 4, seq, 0, 0, 0, status))
                    continue
                data = b"" if incoming else self.read(size)
                if endpoint == 0:
                    answer = self.control(setup)
                    if answer is None:
                        self.reply(seq, -32)
                    else:
                        self.reply(seq, 0, answer[:size])
                elif incoming:
                    self.waiting[seq] = True
                else:
                    if self.mode == 4 and data:
                        self.pins = data[-1]
                        self.unread += len(data)
                        self.writes.append(self.pins)
                    self.reply(seq, 0, length=len(data))
        except (EOFError, OSError):
            pass

    def control(self, setup):
        kind, request, value, index, _ = struct.unpack("<BBHHH", setup)
        if kind == 0x80 and request == 6:
            number = value & 0xFF
            if value >> 8 == 1:
                return DEVICE
            if value >> 8 == 2:
                return CONFIG
            if value >> 8 == 3:
                text = STRINGS[number - 1].encode("utf-16-le") if number else b"\x09\x04"
                return bytes([len(text) + 2, 3]) + text
            return None
        if kind == 0x80 and request == 0:
            return b"\0\0"
        if kind in (0, 1, 2):
            return b""
        if kind == 0x40 and request in (0, 3, 9, 11):
            if request == 0 and value in (0, 1):
                self.unread = 0
            if request == 11:
                assert value & 0xFF == 0xFF, "every pin must be an output"
                self.mode = value >> 8
            return b""
        if kind == 0xC0 and request == 12:
            return bytes([self.pins | self.stuck if self.mode == 4 else 0xFF])
        print("unexpected request", setup.hex())
        return None


def call(method, path, body=None):
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(BASE + "/api/triggers" + path, data, method=method)
    request.add_header("Content-Type", "application/json")
    with urllib.request.urlopen(request, timeout=10) as response:
        return json.load(response)


def wait(what, check, seconds=15):
    end = time.time() + seconds
    while time.time() < end:
        try:
            if check():
                print("ok  ", what, flush=True)
                return
        except OSError:
            pass
        time.sleep(0.1)
    print("FAIL", what, "pins", hex(board.pins), call("GET", ""), flush=True)
    board.unplug()
    sys.exit(1)


BASE = sys.argv[1]
board = Board()
try:
    wait("the server finds the board", lambda: any(d["boardId"] == FTDISN and d["isAccessible"] for d in call("GET", "/devices/all")["devices"]), 40)
    call("PUT", "/enabled", {"enabled": True})
    call("POST", "/boards", {"boardId": FTDISN, "boardType": "Ftdi", "channelCount": 4})
    wait("it is connected and off", lambda: call("GET", "")["boards"][0]["isConnected"] and board.mode == 4 and board.writes == [0])
    for channel, pins in enumerate([0x02, 0x08, 0x20, 0x80], 1):
        call("POST", f"/boards/{FTDISN}/{channel}/test", {"channel": channel, "on": True})
        wait(f"channel {channel} switches its own pin", lambda: board.pins == pins, 1)
        call("POST", f"/boards/{FTDISN}/{channel}/test", {"channel": channel, "on": False})
    for _ in range(200):
        call("POST", f"/boards/{FTDISN}/1/test", {"channel": 1, "on": True})
        call("POST", f"/boards/{FTDISN}/1/test", {"channel": 1, "on": False})
    wait("400 switches leave no unread bytes behind", lambda: board.pins == 0 and board.unread <= 1, 1)
    call("PUT", f"/boards/{FTDISN}/2/override", {"channel": 2, "on": True})
    wait("the override holds channel 2", lambda: board.pins == 0x08, 1)
    for round in range(3):
        board.unplug()
        if round < 2:
            wait("the board is reported as missing", lambda: not call("GET", "")["boards"][0]["isConnected"])
        else:
            time.sleep(0.3)
        board = Board()
        wait("after plugging in, channel 2 is on again", lambda: board.pins == 0x08)
        assert board.writes == [0x08], board.writes
    # Relays that read back wrongly must not be switched again and again.
    status = lambda: call("GET", "")["boards"][0]
    for stuck, warns in [(0x01, False), (0x02, True)]:
        board.stuck = stuck
        call("PUT", f"/boards/{FTDISN}/3/override", {"channel": 3, "on": not warns})
        call("PUT", f"/boards/{FTDISN}/4/override", {"channel": 4, "on": True})
        call("PUT", f"/boards/{FTDISN}/4", {"channel": 4, "customSinkNames": [], "offDelaySeconds": 0})
        call("PUT", f"/boards/{FTDISN}/4/override", {"channel": 4, "on": False})
        before = len(board.writes)
        time.sleep(5)
        ok = len(board.writes) == before and status()["isConnected"] and bool(status()["errorMessage"]) == warns
        wait(f"stuck pin {stuck:#x} {'is reported once' if warns else 'without a relay does not matter'}", lambda: ok, 0.1)
    board.stuck = 0
    call("PUT", f"/boards/{FTDISN}", {"startupBehavior": "AllOn"})
    subprocess.run(["touch", "/control/stop"], check=True)
    wait("the end of the program switches everything off", lambda: board.pins == 0)
    wait("the next start switches everything on", lambda: board.pins == 0xAA, 40)
finally:
    try:
        board.unplug()
    except OSError:
        pass
print("all good")
