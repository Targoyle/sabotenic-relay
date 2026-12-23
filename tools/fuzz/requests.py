import asyncio
import json
import time
from random import Random

from ..nostr.nip86 import encode_request
from ..nostr.nip98 import encode_authorization, make_http_auth_event
from .corpus import ADMIN, KINDS, LENGTHS, RELAY_URL, TEXTS, dump, value_of
from .wire import HOST, TERMINATED_HEAD, Finding, Target, dial, reset, upgrade_request

STATUSES = {101, 200, 204, 400, 401, 403, 404, 405, 411, 413, 415, 426, 429, 431, 501, 505}
METHODS = ["GET", "HEAD", "OPTIONS", "POST", "PUT", "get", "PRI", "G\x00T", "", "X" * 300]
PATHS = [
    "/",
    "/",
    "/",
    "/icon.png",
    "/metrics",
    "*",
    "/?a=b",
    "http://relay.example/",
    "//",
    "/%00",
]
PATHS += ["/../../etc/passwd", "http://", "://", "/" + "a" * 9000, "/\x7f", "?", "#", "/あ"]
VERSIONS = ["HTTP/1.1", "HTTP/1.1", "HTTP/1.1", "HTTP/1.0", "HTTP/2.0", "HTTP/9.9", "HTTP/1.1 ", ""]
HEADERS = [
    (
        "Host",
        [
            "relay.example",
            "",
            "a, b",
            "relay.example\t",
            "[::1]:80",
            "あ",
            '"><script>',
            "x" * 4000,
        ],
    ),
    ("Accept", ["application/nostr+json", "text/html", "*/*", ",,,;;", "image/*;q=9", "x" * 7000]),
    ("Upgrade", ["websocket", "WebSocket, h2c", "h2c", ""]),
    ("Connection", ["Upgrade", "keep-alive, upgrade", "close", ""]),
    ("Sec-WebSocket-Key", ["AAAAAAAAAAAAAAAAAAAAAA==", "", "====", "AAAAAAAAAAAAAAAAAAAAAAAA"]),
    ("Sec-WebSocket-Version", ["13", "8", "13, 8", "0013", ""]),
    ("Sec-WebSocket-Extensions", ["permessage-deflate", ";;;", 'a; b="', "x" * 3000]),
    ("Sec-WebSocket-Protocol", ["nostr", ",,", "\x01"]),
    ("Content-Length", ["0", "5", "-1", "+5", "1e3", "18446744073709551616", "65537", "5, 5"]),
    ("Transfer-Encoding", ["chunked", "identity", "chunked, chunked"]),
    ("Expect", ["100-continue", "200-ok"]),
    ("Origin", ["null", "https://relay.example", "\r"]),
    ("User-Agent", ["x", "\x1b[31m", "あ" * 500]),
    ("X-Forwarded-For", ["192.0.2.1", ",,", "::ffff:192.0.2.1", "x"]),
    ("Access-Control-Request-Method", ["POST"]),
    ("Access-Control-Request-Headers", ["authorization, content-type", "x" * 2000]),
    ("Bad Name", ["x"]),
    ("", ["x"]),
]
RPC_METHODS = ["supportedmethods", "banpubkey", "unbanpubkey", "allowpubkey", "unallowpubkey"]
RPC_METHODS += ["banevent", "unbanevent", "allowevent", "unallowevent", "allowkind", "disallowkind"]
RPC_METHODS += ["blockip", "unblockip", "listbannedpubkeys", "listallowedpubkeys", "listblockedips"]
RPC_METHODS += ["listbannedevents", "listallowedevents", "listallowedkinds", "listdisallowedkinds"]
RPC_METHODS += ["changerelayname", "changerelaydescription", "changerelayicon", "", "\x00"]
ADDRESSES = [
    "192.0.2.7",
    "2001:db8::1",
    "::ffff:192.0.2.9",
    "::",
    "0.0.0.0",
    "300.1.1.1",
    "fe80::1%1",
]
LATE_REQUEST = 0.5


def _head(random: Random) -> bytes:
    lines = [f"{random.choice(METHODS)} {random.choice(PATHS)} {random.choice(VERSIONS)}"]
    if random.random() < 0.8:
        lines.append("Host: relay.example")
    many = random.choice([0, 1, 2, 3, 6, 6, 63, 64, 65, 200])
    for _ in range(many):
        name, values = random.choice(HEADERS)
        lines.append(f"{name}: {random.choice(values)}")
    newline = random.choice(["\r\n"] * 8 + ["\n", "\r"])
    return (newline.join(lines) + newline * 2).encode("utf-8")


def _mutate(random: Random, data: bytes) -> bytes:
    for _ in range(random.choice([1, 1, 2, 4])):
        at = random.randrange(len(data) + 1)
        match random.randrange(5):
            case 0:
                data = data[:at]
            case 1:
                data = data[:at] + random.randbytes(random.choice([1, 3, 200])) + data[at:]
            case 2:
                data = data[:at] + data[at + 1 :]
            case 3:
                data = data[:at] + random.choice([b"\r\n", b"\n", b"\x00", b" ", b":"]) + data[at:]
            case _:
                data = data[:at] + data[at : at + 60] * random.choice([2, 90]) + data[at:]
    return data


def _call_body(random: Random) -> bytes:
    method = random.choice(RPC_METHODS)
    first = random.choice(
        [
            random.randbytes(32).hex(),
            random.choice(ADDRESSES),
            random.choice([kind for kind in KINDS if kind > 40_000] + [65536, -1, 1.0]),
            random.choice(TEXTS),
            "x" * random.choice(LENGTHS),
            "https://relay.example/x.png",
        ]
    )
    params = [
        first,
        *random.choice([[], [], ["reason"], [None], [random.choice(TEXTS)], ["a", "b"]]),
    ]
    if random.random() < 0.6:
        return encode_request(method, tuple(params))
    return dump(
        random.choice(
            [
                {"method": method, "params": value_of(random)},
                {"method": value_of(random), "params": params},
                {"method": method},
                {"method": method, "params": params, "extra": value_of(random)},
                value_of(random),
            ]
        )
    ).encode("utf-8")


def _call(random: Random) -> bytes:
    body = _call_body(random)
    event = make_http_auth_event(ADMIN, RELAY_URL, "POST", body)
    authorization = encode_authorization(event)
    if random.random() < 0.2:
        at = random.randrange(len(authorization))
        authorization = authorization[:at] + random.choice("=A-_ %") + authorization[at + 1 :]
    if random.random() < 0.1:
        body = _mutate(random, body)
    length = len(body) + random.choice([0] * 12 + [1, -1, 70_000])
    expect = random.choice(["", "", "", "Expect: 100-continue\r\n"])
    head = (
        "POST / HTTP/1.1\r\nHost: relay.example\r\nContent-Type: application/nostr+json+rpc\r\n"
        f"Authorization: {authorization}\r\n{expect}Content-Length: {length}\r\n\r\n"
    )
    return head.encode("utf-8") + body


def request_of(random: Random) -> bytes:
    pick = random.random()
    if pick < 0.35:
        return _head(random)
    if pick < 0.6:
        return _call(random)
    plain = random.choice(
        [
            upgrade_request(),
            b"GET / HTTP/1.1\r\nHost: relay.example\r\nAccept: application/nostr+json\r\n\r\n",
            b"GET / HTTP/1.1\r\nHost: relay.example\r\nAccept: text/html\r\n\r\n",
            b"HEAD /icon.png HTTP/1.1\r\nHost: relay.example\r\n\r\n",
            b"GET /icon.png HTTP/1.1\r\nHost: relay.example\r\n\r\n",
            b"OPTIONS / HTTP/1.1\r\nHost: relay.example\r\nOrigin: https://a.example\r\n\r\n",
            b"GET /metrics HTTP/1.1\r\nHost: relay.example\r\n\r\n",
        ]
    )
    return plain if pick < 0.65 else _mutate(random, plain)


def check_response(request: bytes, response: bytes, *, may_be_empty: bool) -> None:
    response = response.removeprefix(b"HTTP/1.1 100 Continue\r\n\r\n")
    if not response:
        if may_be_empty:
            return
        raise Finding(f"完全な要求に応答せずに切断した: {request[:400]!r}")
    head = TERMINATED_HEAD.match(response)
    if head is None:
        raise Finding(f"HTTP の応答の形式が不正: {response[:300]!r}")
    status = int(head[1])
    if status not in STATUSES:
        raise Finding(f"想定しない状態コード {status}: {request[:400]!r}")
    if status == 101:
        return
    body = response[head.end() :]
    fields = dict(
        line.lower().split(b": ", 1) for line in head[0].split(b"\r\n")[1:] if b": " in line
    )
    is_head_request = request.lstrip(b"\r\n").startswith(b"HEAD ")
    if not is_head_request and status != 204:
        if int(fields.get(b"content-length", b"0")) != len(body):
            raise Finding(f"応答の長さが Content-Length と異なる: {head[0]!r}、{len(body)}")
        if b"json" in fields.get(b"content-type", b""):
            json.loads(body)


async def _read_all(reader: asyncio.StreamReader, patience: float) -> bytes:
    received = bytearray()
    try:
        async with asyncio.timeout(patience):
            while chunk := await reader.read(65536):
                received += chunk
                if received.startswith(b"HTTP/1.1 101 ") and b"\r\n\r\n" in received:
                    break
    except TimeoutError:
        raise Finding(f"時間内に切断しない: {bytes(received[:200])!r}") from None
    except ConnectionError:
        pass
    return bytes(received)


def is_complete(request: bytes) -> bool:
    head = request.lstrip(b"\r\n")
    return b"\r\n\r\n" in head and b"content-length" not in head.lower()


async def fuzz_http(target: Target, random: Random, source: str) -> int:
    is_for_metrics = random.random() < 0.1
    port = target.metrics_port if is_for_metrics else target.port
    request = request_of(random)
    ending = random.choice(["wait"] * 6 + ["eof"] * 5 + ["abort"] * 2 + ["stall"])
    pieces = [request]
    if random.random() < 0.3:
        cut = sorted(random.randrange(len(request) + 1) for _ in range(3))
        pieces = [request[: cut[0]], request[cut[0] : cut[1]], request[cut[1] :]]
    if random.random() < 0.2:
        pieces.append(request_of(random))
    reader, writer = await dial(port, source)
    started = time.monotonic()
    try:
        for piece in pieces:
            writer.write(piece)
            if len(pieces) > 1:
                await asyncio.sleep(0.002)
        if ending == "abort":
            return 1
        is_late = time.monotonic() - started > LATE_REQUEST
        if ending == "eof" or (ending == "wait" and not is_complete(request)):
            writer.write_eof()
        response = await _read_all(reader, target.patience + 10)
        may_be_empty = is_late or ending != "wait" or not is_complete(request)
        check_response(request, response, may_be_empty=may_be_empty)
        return 1
    except ConnectionError:
        return 1
    finally:
        reset(writer)


async def check_pages(target: Target, source: str) -> None:
    for port, path, accept, wanted in [
        (target.port, "/", "application/nostr+json", b" 200 "),
        (target.metrics_port, "/metrics", "*/*", b" 200 "),
    ]:
        reader, writer = await dial(port, source)
        request = f"GET {path} HTTP/1.1\r\nHost: {HOST}\r\nAccept: {accept}\r\n\r\n".encode("ascii")
        writer.write(request)
        try:
            response = await _read_all(reader, target.patience)
        finally:
            writer.close()
        check_response(request, response, may_be_empty=False)
        if wanted not in response[:20]:
            raise Finding(f"正常な要求に応答しない: {path}、{response[:100]!r}")
