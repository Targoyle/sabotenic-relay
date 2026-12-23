import asyncio
import struct
from random import Random

from .corpus import MAX_MESSAGE_BYTES, Corpus, dump
from .wire import (
    BINARY,
    CLOSE,
    CONTINUATION,
    NORMAL,
    PING,
    PONG,
    TEXT,
    Finding,
    Peer,
    PeerClosed,
    Target,
    check_close_code,
    frame,
    is_answer,
)

PROTOCOL_ERROR, INVALID_DATA, TOO_LARGE = 1002, 1007, 1009
VALID_CLOSE_CODES = [1000, 1001, 1002, 1003, 1007, 1011, 3000, 4999]
INVALID_CLOSE_CODES = [0, 999, 1004, 1005, 1006, 1015, 1016, 2999, 5000, 65535]
BROKEN_UTF8 = [b"\xff", b"\xc0\x80", b"\xed\xa0\x80", b"\xf4\x90\x80\x80", b"\xe3\x81", b"a\x80"]


def _split(random: Random, payload: bytes, opcode: int, between: list[bytes]) -> bytes:
    count = random.choice([1, 2, 3, 20])
    cuts = sorted(random.randrange(len(payload) + 1) for _ in range(count))
    out = b""
    start = 0
    for index, cut in enumerate([*cuts, len(payload)]):
        is_last = index == len(cuts)
        kind = opcode if index == 0 else CONTINUATION
        out += frame(kind, payload[start:cut], fin=is_last)
        start = cut
        if not is_last and between and random.random() < 0.5:
            out += between.pop()
    return out + b"".join(between)


def _violation(random: Random) -> tuple[bytes, int | None]:
    small = random.randbytes(random.choice([0, 1, 125]))
    broken = random.choice(BROKEN_UTF8)
    too_large = random.choice([MAX_MESSAGE_BYTES + 1, 2**32, 2**63 - 1])
    code = random.choice(INVALID_CLOSE_CODES)
    return random.choice(
        [
            (frame(TEXT, small, reserved=random.randrange(1, 8)), PROTOCOL_ERROR),
            (frame(PING, small, reserved=random.randrange(1, 8)), PROTOCOL_ERROR),
            (frame(random.choice([3, 7, 11, 15]), small), PROTOCOL_ERROR),
            (frame(TEXT, b"[]", masked=False), PROTOCOL_ERROR),
            (frame(PING, b"x" * 126), PROTOCOL_ERROR),
            (frame(random.choice([PING, PONG, CLOSE]), b"", fin=False), PROTOCOL_ERROR),
            (frame(CONTINUATION, small), PROTOCOL_ERROR),
            (frame(TEXT, b"a", fin=False) + frame(TEXT, b"b"), PROTOCOL_ERROR),
            (frame(TEXT, b"a" * 5, wide=2), PROTOCOL_ERROR),
            (frame(TEXT, b"a" * 200, wide=8), PROTOCOL_ERROR),
            (frame(TEXT, b"", declared=2**63, wide=8), PROTOCOL_ERROR),
            (frame(TEXT, b"", declared=too_large, wide=8), TOO_LARGE),
            (frame(TEXT, b"x" * (MAX_MESSAGE_BYTES + 1)), TOO_LARGE),
            (
                frame(TEXT, b"x" * MAX_MESSAGE_BYTES, fin=False) + frame(CONTINUATION, b"x"),
                TOO_LARGE,
            ),
            (frame(TEXT, b'["REQ","' + broken + b'"]'), INVALID_DATA),
            (_split(random, "あ".encode() * 9 + broken, TEXT, []), INVALID_DATA),
            (frame(CLOSE, b"\x03"), PROTOCOL_ERROR),
            (frame(CLOSE, struct.pack(">H", code)), PROTOCOL_ERROR),
            (frame(CLOSE, struct.pack(">H", 1000) + broken), INVALID_DATA),
            (frame(CLOSE, b""), None),
            (frame(CLOSE, struct.pack(">H", 1000) + b"x" * 123), NORMAL),
        ]
    )


async def _send_in_pieces(peer: Peer, random: Random, data: bytes) -> None:
    if len(data) > 4000 or random.random() < 0.5:
        peer.send(data)
        return
    size = random.choice([1, 2, 7, 100])
    for start in range(0, len(data), size):
        peer.send(data[start : start + size])
        if start < 20:
            await asyncio.sleep(0)


async def fuzz_frames(target: Target, random: Random, source: str, corpus: Corpus) -> int:
    peer = await Peer.open(target, source)
    pings = []
    answers = 0
    out = b""
    steps = random.choice([0, 1, 3, 8])
    for _ in range(steps):
        between = []
        for _ in range(random.choice([0, 0, 1, 3])):
            token = random.randbytes(random.choice([0, 1, 125]))
            if random.random() < 0.7:
                between.append(frame(PING, token))
                pings.append(token)
            else:
                between.append(frame(PONG, token))
        match random.randrange(5):
            case 0:
                payload = random.randbytes(random.choice([0, 10, 5000]))
                out += _split(random, payload, BINARY, between)
            case 1:
                out += _split(random, b" " * MAX_MESSAGE_BYTES, TEXT, between)
            case 2:
                out += _split(random, b"", TEXT, between)
            case _:
                name = corpus.identifier()
                text = dump(["REQ", name, {"authors": [corpus.crowd[0]["pubkey"]], "limit": 3}])
                out += _split(random, text.encode(), TEXT, between)
        answers += 1
    ending = random.choice(["violation"] * 5 + ["cut", "abort", "finish"])
    expected: int | None = NORMAL
    ignored = b""
    if ending == "violation":
        broken, expected = _violation(random)
        out += broken
        ignored = random.choice([b"", b"", frame(TEXT, b"[]"), random.randbytes(300)])
    elif ending == "cut":
        out += frame(TEXT, b"x" * 100)[: random.randrange(1, 100)]
    await _send_in_pieces(peer, random, out)
    peer.send(ignored)
    if ending in ("cut", "abort"):
        await asyncio.sleep(random.choice([0, 0.001]))
        peer.abort()
        return 1
    if ending == "finish":
        peer.send(frame(CLOSE, struct.pack(">H", NORMAL)))
    await _expect_closing(peer, pings, answers, expected)
    return 1


async def _expect_closing(
    peer: Peer, pings: list[bytes], answers: int, expected: int | None
) -> None:
    pongs = []
    final = 0
    try:
        while True:
            opcode, value = await peer.receive()
            if opcode == PONG:
                pongs.append(value)
            elif opcode == TEXT:
                final += is_answer(value)
            elif opcode == CLOSE:
                break
        await peer.expect_end()
    except TimeoutError:
        raise Finding(f"閉じるフレームが時間内に届かない（期待 {expected}）") from None
    except PeerClosed as closed:
        raise closed.without_close_frame(expected) from None
    finally:
        peer.abort()
    check_close_code(value, expected)
    if sorted(pongs) != sorted(pings):
        raise Finding(f"ping {len(pings)} 件に対して pong が {len(pongs)} 件か、内容が異なる")
    if final > answers:
        raise Finding(f"メッセージ {answers} 件に対して応答が {final} 件")
