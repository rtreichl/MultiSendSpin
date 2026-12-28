"""Simulated relay boards on the virtual USB controller of the kernel (vhci_hcd): usb_sim.py ftdi|hid URL

Tests the real USB code of a running server, also unplugging. Started by run.sh, which passes the
address of the server. It knows the boards only from their documentation, so a real one can still
behave differently.
"""

import glob
import hashlib
import json
import socket
import struct
import subprocess
import sys
import threading
import time
import urllib.request

VHCI = "/sys/devices/platform/vhci_hcd.0/"


def interface(kind, *parts):
    """The configuration of a device with one interface."""
    body = b"".join(parts)
    endpoints = sum(part[1] == 5 for part in parts)
    return (
        struct.pack("<BBHBBBBB", 9, 2, 18 + len(body), 1, 1, 0, 0x80, 45)
        + struct.pack("<9B", 9, 4, 0, 0, endpoints, *kind, 0)
        + body
    )


def endpoint(address, kind, size, interval=0):
    return struct.pack("<BBBBHB", 7, 5, address, kind, size, interval)


class Board:
    """Plugged in from the start. Without power, the relays are lost like on a real board."""

    # Speeds: 1 is low, 2 is full.
    port, speed = 0, 2

    def __init__(self):
        self.pins, self.mode, self.unread, self.writes = 0, 0, 0, []
        # Pins that always read as high.
        self.stuck = 0
        ours, theirs = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
        self.socket, self.waiting = ours, {}
        threading.Thread(target=self.serve, daemon=True).start()
        with open(VHCI + "attach", "w") as attach:
            attach.write(f"{self.port} {theirs.fileno()} {65538 + self.port} {self.speed}")
        theirs.close()

    def unplug(self):
        with open(VHCI + "detach", "w") as detach:
            detach.write(str(self.port))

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
                command, seq, _, incoming, number, a, size, _, _, _, setup = struct.unpack(
                    ">5I IIiii 8s", self.read(48)
                )
                if command == 2:
                    status = -104 if self.waiting.pop(a, None) else 0
                    self.socket.sendall(struct.pack(">5I i 24x", 4, seq, 0, 0, 0, status))
                    continue
                data = b"" if incoming else self.read(size)
                if number == 0:
                    answer = self.control(setup, data)
                    if answer is None:
                        self.reply(seq, -32)
                    elif incoming:
                        self.reply(seq, 0, answer[:size])
                    else:
                        self.reply(seq, 0, length=len(data))
                elif incoming:
                    self.waiting[seq] = True
                else:
                    self.output(data)
                    self.reply(seq, 0, length=len(data))
        except (EOFError, OSError):
            pass

    def control(self, setup, data):
        kind, request, value, _, _ = struct.unpack("<BBHHH", setup)
        if kind == 0x80 and request == 6:
            number = value & 0xFF
            if value >> 8 == 1:
                return self.device
            if value >> 8 == 2:
                return self.config
            if value >> 8 == 3:
                text = self.strings[number - 1].encode("utf-16-le") if number else b"\x09\x04"
                return bytes([len(text) + 2, 3]) + text
            return None
        if kind == 0x80 and request == 0:
            return b"\0\0"
        if kind in (0, 1, 2):
            return b""
        answer = self.request(kind, request, value, data)
        if answer is None:
            print("unexpected request", setup.hex())
        return answer


class Ftdi(Board):
    strings = ["Denkovi", "FT245R USB FIFO", "SIM00001"]
    device = struct.pack("<BBHBBBBHHHBBBB", 18, 1, 0x0200, 0, 0, 0, 8, 0x0403, 0x6001, 0x0600, 1, 2, 3, 1)
    config = interface((255, 255, 255), endpoint(0x81, 2, 64), endpoint(0x02, 2, 64))

    def output(self, data):
        if self.mode == 4 and data:
            self.pins = data[-1]
            self.unread += len(data)
            self.writes.append(self.pins)

    def request(self, kind, request, value, _):
        if kind == 0x40 and request in (0, 3, 9, 11):
            if request == 0 and value in (0, 1):
                self.unread = 0
            if request == 11:
                assert value & 0xFF == 0xFF, "every pin must be an output"
                self.mode = value >> 8
            return b""
        if kind == 0xC0 and request == 12:
            return bytes([self.pins | self.stuck if self.mode == 4 else 0xFF])
        return None


class Hid(Board):
    port, speed = 1, 1
    strings = ["www.dcttech.com", "USBRelay4"]
    device = struct.pack("<BBHBBBBHHHBBBB", 18, 1, 0x0110, 0, 0, 0, 8, 0x16C0, 0x05DF, 0x0100, 1, 2, 0, 1)
    # One feature report of eight bytes without a number.
    report = bytes.fromhex("0600ff0901a101150026ff00750895080900b20201c0")
    config = interface(
        (3, 0, 0),
        struct.pack("<BBHBBBH", 9, 0x21, 0x0101, 0, 1, 0x22, len(report)),
        endpoint(0x81, 3, 8, 20),
    )

    def request(self, kind, request, value, data):
        if kind == 0x81 and request == 6 and value >> 8 == 0x22:
            return self.report
        if kind == 0x21 and request == 0x0A:  # idle rate
            return b""
        if kind == 0xA1 and request == 1 and value == 0x0300:
            return b"QAAMZ\0\0" + bytes([self.pins | self.stuck])
        if kind == 0x21 and request == 9 and value == 0x0300 and len(data) == 8:
            command, channel = data[:2]
            assert command in (0xFF, 0xFD) and 1 <= channel <= 4, data.hex()
            bit = 1 << (channel - 1)
            self.pins = self.pins | bit if command == 0xFF else self.pins & ~bit
            self.writes.append(self.pins)
            return b""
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
    sys.exit(1)


def status():
    return call("GET", "")["boards"][0]


def test(board_id, channel, on):
    call("POST", f"/boards/{board_id}/{channel}/test", {"channel": channel, "on": on})


def hold(board_id, channel, on):
    call("PUT", f"/boards/{board_id}/{channel}/override", {"channel": channel, "on": on})


def add(kind, board_id, channels, name=None):
    """`name` is another id for the same board."""
    def listed():
        devices = call("GET", "/devices/all")["devices"]
        return any(d["boardId"] == board_id and d["isAccessible"] and d["boardType"] == kind for d in devices)

    wait("the server finds the board", listed, 40)
    call("PUT", "/enabled", {"enabled": True})
    call("POST", "/boards", {"boardId": name or board_id, "boardType": kind, "channelCount": channels})
    wait("it is saved by its id", lambda: status()["boardId"] == board_id, 1)


def replug(make, pins):
    global board
    for round in range(3):
        board.unplug()
        if round < 2:
            wait("the board is reported as missing", lambda: not status()["isConnected"])
        else:
            time.sleep(0.3)
        board = make()
        wait("after plugging in, the relays are as before", lambda: board.pins == pins)


def restart(board_id, pins):
    call("PUT", f"/boards/{board_id}", {"startupBehavior": "AllOn"})
    subprocess.run(["touch", "/control/stop"], check=True)
    wait("the end of the program switches everything off", lambda: board.pins == 0)
    wait("the next start switches everything on", lambda: board.pins == pins, 40)
    call("PUT", f"/boards/{board_id}", {"startupBehavior": "AllOff"})
    subprocess.run(["touch", "/control/kill"], check=True)
    wait("the start after a crash switches everything off", lambda: board.pins == 0, 40)


def ftdi():
    board_id = "FTDISN:" + Ftdi.strings[2].encode().hex().upper()
    add("Ftdi", board_id, 4)
    wait("it is connected and off", lambda: status()["isConnected"] and board.mode == 4 and board.writes == [0])
    for channel, pins in enumerate([0x02, 0x08, 0x20, 0x80], 1):
        test(board_id, channel, True)
        wait(f"channel {channel} switches its own pin", lambda: board.pins == pins, 1)
        test(board_id, channel, False)
    hold(board_id, 1, True)
    for in_order, pins in [(True, 0x01), (False, 0x02)]:
        call("PUT", f"/boards/{board_id}", {"channelCount": 4, "pinsInOrder": in_order})
        wait(f"another wiring moves the relay to pin {pins:#04x}", lambda: board.pins == pins, 1)
        if in_order:
            for channel in range(2, 5):
                test(board_id, channel, True)
                wait(f"channel {channel} switches the next pin", lambda: board.pins == 1 | 1 << (channel - 1), 1)
                test(board_id, channel, False)
    hold(board_id, 1, False)
    for _ in range(200):
        test(board_id, 1, True)
        test(board_id, 1, False)
    wait("400 switches leave no unread bytes behind", lambda: board.pins == 0 and board.unread <= 1, 1)
    hold(board_id, 2, True)
    wait("the override holds channel 2", lambda: board.pins == 0x08, 1)
    replug(Ftdi, 0x08)
    assert board.writes == [0x08], board.writes
    # Retry a mismatched relay without resetting the controller or making a false state claim.
    for stuck, warns in [(0x01, False), (0x02, True)]:
        board.stuck = stuck
        hold(board_id, 3, not warns)
        hold(board_id, 4, True)
        call("PUT", f"/boards/{board_id}/4", {"channel": 4, "customSinkNames": [], "offDelaySeconds": 0})
        hold(board_id, 4, False)
        before = len(board.writes)
        time.sleep(5)
        info = status()
        assert info["isConnected"] and bool(info["errorMessage"]) == warns, info
        if warns:
            assert len(board.writes) > before and all(write == board.writes[-1] for write in board.writes[before:])
            assert info["triggers"][0]["relayState"] == "Unknown", info
        else:
            assert len(board.writes) == before, board.writes
    board.stuck = 0
    wait("a settled relay is confirmed again", lambda: not status()["errorMessage"], 4)
    restart(board_id, 0xAA)


def hid():
    # The C# version hashes the path of the interface up to the colon.
    products = lambda: [p for p in glob.glob(VHCI + "usb*/*/idProduct") if open(p).read() == "05df\n"]
    wait("the kernel knows the board", products)
    [path] = products()
    bus, device = path.split("/")[-3:-1]
    board_id = "HID:" + hashlib.md5(f"{bus}/{device}/{device}".encode()).hexdigest()[:8].upper()
    # Old versions used the serial number.
    add("UsbHid", board_id, 4, "HID:QAAMZ")
    [found] = [d for d in call("GET", "/devices/all")["devices"] if d["boardId"] == board_id]
    assert found["channelCount"] == 4 and found["channelCountDetected"] and found["isInUse"], found
    wait("it is connected and off", lambda: status()["isConnected"] and board.writes == [0] * 4)
    for channel in range(1, 5):
        test(board_id, channel, True)
        wait(f"channel {channel} switches", lambda: board.pins == 1 << (channel - 1), 1)
        test(board_id, channel, False)
    wait("only the changed relay gets a command", lambda: len(board.writes) == 12, 1)
    hold(board_id, 2, True)
    replug(Hid, 0b0010)
    wait("no warning so far", lambda: status()["isConnected"] and not status()["errorMessage"], 1)
    board.stuck = 0b1000
    hold(board_id, 3, True)
    wait("a relay that reads back wrongly is reported", lambda: status()["isConnected"] and status()["errorMessage"], 1)
    board.stuck = 0
    restart(board_id, 0b1111)


BASE = sys.argv[2]
board = {"ftdi": Ftdi, "hid": Hid}[sys.argv[1]]()
try:
    {"ftdi": ftdi, "hid": hid}[sys.argv[1]]()
finally:
    try:
        board.unplug()
    except OSError:
        pass
print("all good")
