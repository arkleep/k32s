import socket
import sys
import time

import serial

CHUNK = 512
RESEND_AFTER = 0.4


def checksum(data):
    total = 0
    for byte in data:
        total = (total * 31 + byte) & 0xFFFFFFFF
    return total


def decode(line):
    try:
        payload, expected = line.split(b" ", 1)
        data = bytes.fromhex(payload.decode())
        return data if checksum(data) == int(expected, 16) else None
    except ValueError:
        return None


class Bridge:
    def __init__(self, port, server):
        self.server = server
        self.serial = serial.Serial(None, 115200, timeout=0.005)
        self.serial.port = port
        self.serial.dtr = False
        self.serial.rts = False
        self.serial.open()
        self.reset_board()
        self.input = b""
        self.socket = None
        self.start_stream()

    def reset_board(self):
        self.serial.rts = True
        time.sleep(0.1)
        self.serial.reset_input_buffer()
        self.serial.rts = False

    def start_stream(self):
        self.number = 0
        self.unconfirmed = None
        self.sent_at = 0
        self.pending = b""
        self.server_done = False
        self.end_sent = False

    def send(self, data):
        packet = self.number.to_bytes(4, "big") + data
        self.unconfirmed = b"~%s %08x\n" % (packet.hex().encode(), checksum(packet))
        self.write()

    def write(self):
        self.serial.write(self.unconfirmed)
        self.sent_at = time.time()

    def close(self):
        if self.socket:
            self.socket.close()
        self.socket = None

    def connect(self):
        self.close()
        self.start_stream()
        try:
            self.socket = socket.create_connection(self.server)
            self.socket.setblocking(False)
        except OSError as error:
            print(f"bridge: can't reach the server: {error}", flush=True)
            self.send(b"")

    def packet(self, kind, data):
        if kind == b"+":
            self.connect()
        elif kind == b">" and self.socket:
            try:
                self.socket.setblocking(True)
                self.socket.sendall(data)
                self.socket.setblocking(False)
            except OSError as error:
                print(f"bridge: the server closed the connection: {error}", flush=True)
                self.server_done = True
        elif kind == b"-":
            self.close()
        elif kind == b"." and self.unconfirmed and int.from_bytes(data, "big") == self.number:
            self.number += 1
            self.unconfirmed = None
            if self.end_sent:
                self.close()

    def read_board(self):
        self.input += self.serial.read(4096)
        while b"\n" in self.input:
            line, self.input = self.input.split(b"\n", 1)
            line = line.strip()
            if line[:1] == b"~" and line[1:2] in (b"+", b">", b".", b"-"):
                data = decode(line[2:])
                if data is not None:
                    self.packet(line[1:2], data)
            elif line:
                print(line.decode(errors="replace"), flush=True)

    def read_server(self):
        if self.server_done or len(self.pending) > 65536:
            return
        try:
            data = self.socket.recv(65536)
            self.pending += data
            self.server_done = not data
        except BlockingIOError:
            pass

    def step(self):
        self.read_board()
        if not self.socket:
            return
        try:
            self.read_server()
        except OSError:
            self.server_done = True
        if self.unconfirmed:
            if time.time() - self.sent_at > RESEND_AFTER:
                self.write()
        elif (self.pending or self.server_done) and not self.end_sent:
            part, self.pending = self.pending[:CHUNK], self.pending[CHUNK:]
            self.end_sent = not part
            self.send(part)


if len(sys.argv) not in (2, 3):
    sys.exit("usage: usb-bridge.py <serial port> [server port]")
bridge = Bridge(sys.argv[1], ("127.0.0.1", int(sys.argv[2]) if len(sys.argv) == 3 else 6532))
try:
    while True:
        bridge.step()
except KeyboardInterrupt:
    pass
