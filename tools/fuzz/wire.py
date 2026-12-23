import asyncio
import base64
import json
import os
import re
import socket
import struct
import time
from dataclasses import dataclass, field
from typing import Any

HOST = "127.0.0.1"
READ_LIMIT = 4 * 1024 * 1024

CONTINUATION, TEXT, BINARY, CLOSE, PING, PONG = 0, 1, 2, 8, 9, 10
FINAL_REPLIES = ("NOTICE", "OK", "CLOSED", "EOSE", "COUNT", "NEG-ERR", "NEG-MSG")
SYNC_TIMED_OUT = "closed: you took too long"
NORMAL, POLICY_VIOLATION = 1000, 1008
KNOWN_REPLIES = (*FINAL_REPLIES, "EVENT", "AUTH")
REASON = re.compile(r"[a-z][a-z-]*: \S.*", re.DOTALL)
INTERNAL_DETAIL = re.compile(
    r"os error|panicked|\.rs\b|src[/\\]|/(home|root|etc|tmp|var|usr)\b|\.build|"
    r"\bMDB_|\bSome\(|\bErr\(|\bNone\b|line \d+ column"
)
TERMINATED_HEAD = re.compile(rb"HTTP/1\.1 (\d{3}) [^\r\n]*\r\n(?:[A-Za-z0-9-]+: [^\r\n]*\r\n)*\r\n")


class Finding(Exception):
    pass


class PeerClosed(Exception):
    def without_close_frame(self, expected: int | None) -> Exception:
        if str(self) != "EOF":
            return self
        return Finding(f"閉じるフレームを返さずに切断した（期待 {expected}）")


def check_close_code(code: int | None, expected: int | None) -> None:
    if code == POLICY_VIOLATION:
        raise PeerClosed(f"リレーが接続を閉じた: {code}")
    if code != expected:
        raise Finding(f"閉じるコードが異なる: 期待 {expected}、実際 {code}")


def is_answer(message: list[Any]) -> bool:
    has_timed_out = message[0] == "NEG-ERR" and message[2].startswith(SYNC_TIMED_OUT)
    return message[0] in FINAL_REPLIES and not has_timed_out


@dataclass(frozen=True)
class Target:
    port: int
    metrics_port: int
    patience: float = 10.0


async def dial(
    port: int, source: str, receive_buffer: int | None = None
) -> tuple[asyncio.StreamReader, asyncio.StreamWriter]:
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        if receive_buffer is not None:
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, receive_buffer)
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        sock.bind((source, 0))
        sock.setblocking(False)
        await asyncio.get_running_loop().sock_connect(sock, (HOST, port))
    except BaseException:
        sock.close()
        raise
    limit = READ_LIMIT if receive_buffer is None else receive_buffer
    return await asyncio.open_connection(sock=sock, limit=limit)


def reset(writer: asyncio.StreamWriter) -> None:
    sock = writer.get_extra_info("socket")
    if sock is not None and sock.fileno() >= 0:
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))
    writer.transport.abort()


def xor(data: bytes, key: bytes) -> bytes:
    repeated = (key * (len(data) // 4 + 1))[: len(data)]
    mixed = int.from_bytes(data, "big") ^ int.from_bytes(repeated, "big")
    return mixed.to_bytes(len(data), "big")


def frame(
    opcode: int,
    payload: bytes = b"",
    *,
    fin: bool = True,
    reserved: int = 0,
    masked: bool = True,
    declared: int | None = None,
    wide: int | None = None,
) -> bytes:
    length = len(payload) if declared is None else declared
    head = bytes([(0x80 if fin else 0) | reserved << 4 | opcode])
    flag = 0x80 if masked else 0
    if wide == 8 or (wide is None and length > 0xFFFF):
        head += bytes([flag | 127]) + struct.pack(">Q", length)
    elif wide == 2 or (wide is None and length > 125):
        head += bytes([flag | 126]) + struct.pack(">H", length)
    else:
        head += bytes([flag | length])
    if not masked:
        return head + payload
    key = os.urandom(4)
    return head + key + xor(payload, key)


def upgrade_request(extra: str = "") -> bytes:
    key = base64.b64encode(os.urandom(16)).decode("ascii")
    return (
        "GET / HTTP/1.1\r\nHost: relay.example\r\nUpgrade: websocket\r\n"
        f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\n"
        f"Sec-WebSocket-Version: 13\r\n{extra}\r\n"
    ).encode("ascii")


def check_reason(message: list[Any]) -> None:
    reason = {"NOTICE": 1, "OK": 3, "CLOSED": 2, "NEG-ERR": 2}.get(message[0])
    if reason is None:
        return
    text = message[reason] if len(message) > reason else None
    if not isinstance(text, str):
        raise Finding(f"理由の文字列が無い: {message!r:.300}")
    is_plain_success = message[0] == "OK" and message[2] is True and text == ""
    if not is_plain_success and not REASON.fullmatch(text):
        raise Finding(f"理由の形式が規約に反する: {message!r:.300}")
    if INTERNAL_DETAIL.search(text):
        raise Finding(f"理由に内部の情報が含まれる: {message!r:.300}")


def _refuse_constant(name: str) -> None:
    raise ValueError(name)


def parse_reply(payload: bytes) -> list[Any]:
    try:
        message = json.loads(payload.decode("utf-8"), parse_constant=_refuse_constant)
    except ValueError as error:
        raise Finding(f"応答が JSON ではない（{error}）: {payload!r:.300}") from None
    if not isinstance(message, list) or not message or message[0] not in KNOWN_REPLIES:
        raise Finding(f"応答の種類が不明: {payload!r:.300}")
    check_reason(message)
    return message


@dataclass
class Peer:
    reader: asyncio.StreamReader
    writer: asyncio.StreamWriter
    patience: float
    challenge: str | None = None
    pings_sent: int = 0
    has_ended_sending: bool = False
    unread: bytearray = field(default_factory=bytearray)

    @classmethod
    async def open(
        cls, target: Target, source: str, receive_buffer: int | None = None, extra: str = ""
    ) -> "Peer":
        reader, writer = await dial(target.port, source, receive_buffer)
        peer = cls(reader, writer, target.patience)
        writer.write(upgrade_request(extra))
        head = await peer.read_head()
        if not head.startswith(b"HTTP/1.1 101 "):
            reset(writer)
            raise PeerClosed(f"接続できない: {head[:60]!r}")
        return peer

    async def read_head(self) -> bytes:
        try:
            async with asyncio.timeout(self.patience):
                return await self.reader.readuntil(b"\r\n\r\n")
        except TimeoutError:
            raise Finding("アップグレードの応答が時間内に届かない") from None
        except (asyncio.IncompleteReadError, ConnectionError) as error:
            raise PeerClosed(str(error)) from None

    def send(self, data: bytes) -> None:
        self.writer.write(data)

    def send_text(self, text: str) -> None:
        self.writer.write(frame(TEXT, text.encode("utf-8")))

    async def read_frame(self, patience: float | None = None) -> tuple[int, bytes]:
        async with asyncio.timeout(self.patience if patience is None else patience):
            while True:
                found = self._take_frame()
                if found is not None:
                    return found
                try:
                    received = await self.reader.read(65536)
                except ConnectionError as error:
                    raise PeerClosed(type(error).__name__) from None
                if not received:
                    raise PeerClosed("EOF")
                self.unread += received

    def _take_frame(self) -> tuple[int, bytes] | None:
        unread = self.unread
        if len(unread) < 2:
            return None
        first, second = unread[0], unread[1]
        if first & 0x70 or second & 0x80 or not first & 0x80:
            raise Finding(f"リレーのフレームが不正: {first:#x} {second:#x}")
        length = second & 0x7F
        start = 2
        if length >= 126:
            start = 4 if length == 126 else 10
            if len(unread) < start:
                return None
            length = int.from_bytes(unread[2:start], "big")
            if length < (126 if start == 4 else 0x10000):
                raise Finding(f"リレーのフレームの長さの表現が最短でない: {length}")
        if len(unread) < start + length:
            return None
        payload = bytes(unread[start : start + length])
        del unread[: start + length]
        return first & 0x0F, payload

    async def receive(self, patience: float | None = None) -> tuple[int, Any]:
        opcode, payload = await self.read_frame(patience)
        if opcode == TEXT:
            message = parse_reply(payload)
            if message[0] == "AUTH":
                self.challenge = message[1]
            return TEXT, message
        if opcode == PING:
            if not self.has_ended_sending:
                self.send(frame(PONG, payload))
        elif opcode == CLOSE:
            code = int.from_bytes(payload[:2], "big") if payload else None
            return CLOSE, code
        return opcode, payload

    async def settle(self, wanted: int = 0) -> list[list[Any]]:
        self.pings_sent += 1
        token = f"settle-{self.pings_sent}".encode("ascii")
        self.send(frame(PING, token))
        received: list[list[Any]] = []
        final = 0
        has_pong = False
        deadline = time.monotonic() + self.patience
        while not has_pong or final < wanted:
            try:
                opcode, value = await self.receive(max(0.0, deadline - time.monotonic()))
            except TimeoutError:
                raise Finding(
                    f"時間内に応答しない（pong {has_pong}、応答 {final}/{wanted}）: "
                    f"{received!r:.300}"
                ) from None
            if opcode == PONG:
                has_pong = has_pong or value == token
            elif opcode == CLOSE:
                raise PeerClosed(f"リレーが接続を閉じた: {value}")
            elif opcode == TEXT:
                received.append(value)
                final += is_answer(value)
        return received

    async def finish(self) -> None:
        self.send(frame(CLOSE, struct.pack(">H", NORMAL)))
        try:
            while True:
                opcode, value = await self.receive()
                if opcode == CLOSE:
                    check_close_code(value, NORMAL)
                    break
            await self.expect_end()
        except TimeoutError:
            raise Finding("閉じる手順が時間内に終わらない") from None
        except PeerClosed as closed:
            raise closed.without_close_frame(NORMAL) from None
        finally:
            self.writer.close()

    def end_sending(self) -> None:
        self.has_ended_sending = True
        self.writer.write_eof()

    async def expect_end(self) -> None:
        try:
            async with asyncio.timeout(self.patience):
                if self.unread or await self.reader.read(1):
                    raise Finding("閉じるフレームの後にデータが届いた")
        except TimeoutError:
            raise Finding("閉じるフレームの後も切断しない") from None
        except ConnectionError:
            pass

    def abort(self) -> None:
        reset(self.writer)
