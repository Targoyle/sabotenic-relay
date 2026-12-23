import asyncio
import base64
import contextlib
import json
import os
import socket
import struct
from collections.abc import AsyncIterator, Callable
from random import Random
from typing import Any

from ..nostr.event import to_json
from .settings import CLIENT_ADDRESS_HEADER, MIB

OPCODE_CONTINUATION, OPCODE_TEXT, OPCODE_BINARY = 0, 1, 2
OPCODE_CLOSE, OPCODE_PING = 8, 9
FIN = 0x80
MASKED = 0x80
RESET_ON_CLOSE = struct.pack("ii", 1, 0)
SMALL_RECEIVE_BUFFER = 4096
MOST_HEAD_BYTES = 16 * 1024


def frame(payload: bytes, opcode: int = OPCODE_TEXT, *, fin: bool = True) -> bytes:
    return frame_head(len(payload), opcode, fin=fin) + masked(payload)


def frame_head(length: int, opcode: int, *, fin: bool = True, is_masked: bool = True) -> bytes:
    first = opcode | (FIN if fin else 0)
    mask = MASKED if is_masked else 0
    if length < 126:
        return struct.pack("!BB", first, mask | length)
    if length < 65536:
        return struct.pack("!BBH", first, mask | 126, length)
    return struct.pack("!BBQ", first, mask | 127, length)


def masked(payload: bytes) -> bytes:
    key = os.urandom(4)
    repeated = (key * (len(payload) // 4 + 1))[: len(payload)]
    mixed = int.from_bytes(payload) ^ int.from_bytes(repeated)
    return key + mixed.to_bytes(len(payload))


def message(*parts: Any) -> bytes:
    return frame(to_json(list(parts)).encode("utf-8"))


def upgrade_request(source: str) -> bytes:
    key = base64.b64encode(os.urandom(16)).decode("ascii")
    return (
        "GET / HTTP/1.1\r\nHost: relay.example\r\nUpgrade: websocket\r\n"
        f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n"
        f"{CLIENT_ADDRESS_HEADER}: {source}\r\n\r\n"
    ).encode("ascii")


class RawConnection:
    def __init__(self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter) -> None:
        self.reader = reader
        self.writer = writer

    async def send(self, data: bytes) -> None:
        self.writer.write(data)
        await self.writer.drain()

    async def upgrade(self, source: str) -> bool:
        await self.send(upgrade_request(source))
        head = await asyncio.wait_for(self.reader.readuntil(b"\r\n\r\n"), 20)
        return b" 101 " in head.split(b"\r\n", 1)[0]

    async def is_closed_within(self, seconds: float) -> bool:
        try:
            async with asyncio.timeout(seconds):
                while await self.reader.read(65536):
                    pass
        except TimeoutError:
            return False
        except OSError:
            return True
        return True

    def reset(self) -> None:
        raw = self.writer.get_extra_info("socket")
        if raw is not None:
            with contextlib.suppress(OSError):
                raw.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, RESET_ON_CLOSE)
        self.writer.transport.abort()


@contextlib.asynccontextmanager
async def raw_connection(
    address: str, receive_buffer: int | None = None
) -> AsyncIterator[RawConnection]:
    host, _, port = address.rpartition(":")
    raw = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        raw.setblocking(False)
        if receive_buffer is not None:
            raw.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, receive_buffer)
        await asyncio.wait_for(asyncio.get_running_loop().sock_connect(raw, (host, int(port))), 20)
        reader, writer = await asyncio.open_connection(sock=raw, limit=MOST_HEAD_BYTES)
    except BaseException:
        raw.close()
        raise
    connection = RawConnection(reader, writer)
    try:
        yield connection
    finally:
        connection.reset()


GARBAGE_BEFORE_UPGRADE = (
    b"\x16\x03\x01\x02\x00\x01\x00\x01\xfc\x03\x03" + bytes(range(256)),
    b"\x00" * 9000,
    b"GET\r\n\r\n",
    b"GET / HTTP/9.9\r\n\r\n",
    b"GET / HTTP/1.1\r\nHost: relay.example\r\nUpgrade: websocket\r\n\r\n",
    b"GET / HTTP/1.1\r\n" + b"x: y\r\n" * 2000 + b"\r\n",
    b"POST / HTTP/1.1\r\nContent-Length: 99999999999999999999\r\n\r\n",
    b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\n",
)

BROKEN_FRAMES: tuple[Callable[[Random], bytes], ...] = (
    lambda rng: rng.randbytes(rng.randint(1, 4000)),
    lambda _: frame_head(2, OPCODE_TEXT, is_masked=False) + b"[]",
    lambda _: bytes([0x70 | FIN | OPCODE_TEXT, MASKED]) + os.urandom(4),
    lambda rng: frame(b"", rng.choice((3, 4, 5, 6, 7, 11, 12, 13, 14, 15))),
    lambda _: struct.pack("!BBQ", FIN | OPCODE_TEXT, MASKED | 127, 2**63 + 5) + bytes(8),
    lambda _: struct.pack("!BBQ", FIN | OPCODE_TEXT, MASKED | 127, 2**62) + bytes(8),
    lambda _: struct.pack("!BBQ", FIN | OPCODE_TEXT, MASKED | 127, 5) + bytes(9),
    lambda _: frame(bytes(126), OPCODE_PING),
    lambda _: frame(b"x", OPCODE_PING, fin=False),
    lambda _: frame(b"[]", OPCODE_CONTINUATION),
    lambda _: frame(b"[", fin=False) + frame(b"[]", OPCODE_TEXT),
    lambda _: frame(b'["REQ","\xff\xfe",{}]'),
    lambda _: frame(b'["REQ","\xe3\x81', fin=False) + frame(b'"]', OPCODE_CONTINUATION),
    lambda _: frame(b"\x03", OPCODE_CLOSE),
    lambda _: frame(struct.pack("!H", 1005), OPCODE_CLOSE),
    lambda _: frame(b"\x03\xe8\xff\xfe", OPCODE_CLOSE),
    lambda _: frame(bytes(MIB)),
)

ODD_MESSAGES = (
    "",
    "[]",
    "{}",
    "null",
    "[" * 30_000,
    '{"a":' * 10_000,
    '["REQ"]',
    '["REQ","s"]',
    '["REQ",1,{}]',
    '["REQ","",{}]',
    f'["REQ","{"s" * 5000}",{{}}]',
    '["REQ","s",[]]',
    '["REQ","s",{"kinds":[1e999]}]',
    '["REQ","s",{"kinds":[-1]}]',
    '["REQ","s",{"kinds":[1.5]}]',
    '["REQ","s",{"kinds":[99999999999999999999999]}]',
    '["REQ","s",{"since":18446744073709551616}]',
    '["REQ","s",{"since":18446744073709551615,"until":0,"limit":18446744073709551615}]',
    '["REQ","s",{"ids":["\\ud800"]}]',
    '["REQ","s",{"#t":["\\u0000"]}]',
    '["REQ","s",{"search":"\\ud83d"}]',
    '["REQ","s",{"search":""}]',
    f'["REQ","s",{{"search":"{"a " * 2000}"}}]',
    '["REQ","s",' + ",".join(["{}"] * 500) + "]",
    '["COUNT","s"]',
    '["COUNT","s",{"#e":["x"]}]',
    '["COUNT","s",{"limit":0,"#e":[""]}]',
    '["CLOSE"]',
    '["CLOSE",{}]',
    '["AUTH"]',
    '["AUTH","x"]',
    '["AUTH",{}]',
    '["EVENT"]',
    '["EVENT",{}]',
    '["EVENT",{"id":"","pubkey":"","created_at":0,"kind":1,"tags":[],"content":"","sig":""}]',
    '["NEG-OPEN","s"]',
    '["NEG-OPEN","s",{},""]',
    '["NEG-OPEN","s",{},"6"]',
    '["NEG-OPEN","s",{},"60"]',
    '["NEG-OPEN","s",{},"61ffffffffffffffffffffffff"]',
    '["NEG-OPEN","s",{},"6100000200"]',
    '["NEG-OPEN","s",{},"610000028080808080808080808080"]',
    '["NEG-MSG","unknown","61"]',
    '["NEG-CLOSE","unknown"]',
    '["UNKNOWN","s"]',
    "\ufeff[]",
)


def mutated(rng: Random, valid: Any) -> str:
    data = bytearray(json.dumps(valid, ensure_ascii=False).encode("utf-8"))
    for _ in range(rng.randint(1, 6)):
        position = rng.randrange(len(data)) if data else 0
        length = rng.randint(1, 20)
        match rng.randrange(5):
            case 0:
                data[position : position + 1] = bytes([rng.randrange(256)])
            case 1:
                del data[position : position + length]
            case 2:
                data[position:position] = data[position : position + length] * rng.randint(1, 50)
            case 3:
                data[position:position] = rng.choice((b'"', b"[", b"{", b"\\", b"\\u", b",", b"-"))
            case _:
                del data[position:]
    return data.decode("utf-8", "replace")
