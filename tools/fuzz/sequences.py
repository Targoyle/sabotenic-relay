import asyncio
from collections import Counter
from random import Random
from typing import Any

from ..nostr.event import sign_fields_unchecked
from .corpus import CROWD, WRITERS, Corpus, auth_of, created_at_of, dump, hostile_sync_bytes
from .wire import CLOSE, PONG, TEXT, Finding, Peer, PeerClosed, Target, frame

NAMES = ("a", "b", "c")
ZERO = "0" * 64


class Script:
    def __init__(self, random: Random, corpus: Corpus) -> None:
        self.random = random
        self.corpus = corpus
        self.events = Counter[str]()
        self.counts: set[str] = set()

    def _large_filter(self) -> dict[str, Any]:
        random = self.random
        filters = [
            {"authors": [CROWD.pubkey], "limit": 500},
            {"kinds": [1], "limit": 500},
            {"#t": [f"t{number}" for number in range(7)], "limit": 400},
            {"authors": [f"{n:064x}" for n in range(random.choice([300, 900]))], "limit": 5},
            {"authors": [CROWD.pubkey], "#e": [f"{n:064x}" for n in range(800)]},
            {"search": "crowd", "limit": 100},
            {"limit": 0},
            {},
        ]
        return random.choice(filters)

    def _event(self) -> dict[str, Any]:
        random = self.random
        fields = {
            "created_at": created_at_of(random),
            "kind": random.choice([1, 1, 1, 0, 5, 1059, 20000, 30023, 30078]),
            "tags": [
                ["t", "t1"],
                ["p", WRITERS[0].pubkey],
                ["e", ZERO],
                ["n", str(random.random())],
            ],
            "content": "x" * random.choice([0, 100, 20_000]),
        }
        return sign_fields_unchecked(fields, random.choice(WRITERS))

    def message(self, challenge: str | None) -> str:
        random = self.random
        name = random.choice(NAMES)
        match random.randrange(14):
            case 0 | 1 | 2:
                return dump(["REQ", name, self._large_filter()])
            case 3:
                return dump(["REQ", name, self._large_filter(), self._large_filter()])
            case 4 | 5:
                return dump(["CLOSE", name])
            case 6:
                count = f"c-{self.corpus.identifier()}"
                self.counts.add(count)
                return dump(["COUNT", count, self._large_filter()])
            case 7 | 8:
                event = self._event()
                self.events[event["id"]] += 1
                return dump(["EVENT", event])
            case 9 | 10:
                message = self.corpus.sync_message()
                return dump(["NEG-OPEN", name, {"authors": [CROWD.pubkey]}, message.hex()])
            case 11:
                message = hostile_sync_bytes(random, self.corpus.sync_message())
                return dump(["NEG-MSG", name, message.hex()])
            case 12:
                broken = [["NEG-CLOSE", name], ["REQ", name], ["REQ", name, {"kinds": "x"}]]
                return dump(random.choice(broken))
            case _:
                event = auth_of(random, challenge or "x")
                self.events[event["id"]] += 1
                return dump(["AUTH", event])


async def fuzz_sequence(target: Target, random: Random, source: str, corpus: Corpus) -> int:
    receive_buffer = random.choice([None, None, 4096])
    peer = await Peer.open(target, source, receive_buffer)
    script = Script(random, corpus)
    steps = random.choice([3, 10, 30, 60])
    replies: list[list[Any]] = []
    pause = random.choice([0, 0, 0.001, 0.02])
    try:
        for number in range(steps):
            data = frame(TEXT, script.message(peer.challenge).encode("utf-8"))
            if random.random() < 0.1 and len(data) > 10:
                cut = random.randrange(1, len(data))
                peer.send(data[:cut])
                await asyncio.sleep(0.001)
                data = data[cut:]
            peer.send(data)
            if pause:
                await asyncio.sleep(pause)
            if random.random() < 0.2:
                replies += await _read_some(peer, random.randrange(40))
            if number % 10 == 9:
                peer.send(frame(9, b"mid"))
        match random.choice(["drain", "drain", "drain", "abort", "cut", "eof", "close", "stall"]):
            case "abort":
                peer.abort()
            case "cut":
                peer.send(frame(TEXT, b"x" * 1000)[: random.randrange(1, 900)])
                await asyncio.sleep(0.001)
                peer.abort()
            case "eof":
                peer.end_sending()
                await _read_until_end(peer)
            case "close":
                await peer.finish()
            case "stall":
                await asyncio.sleep(random.choice([0.1, 0.5]))
                peer.abort()
            case _:
                await _drain(peer, script, corpus, replies)
    finally:
        peer.abort()
    return steps


async def _read_some(peer: Peer, most: int) -> list[list[Any]]:
    received = []
    for _ in range(most):
        try:
            opcode, value = await peer.receive(0.005)
        except TimeoutError:
            break
        if opcode == TEXT:
            received.append(value)
        elif opcode == CLOSE:
            raise PeerClosed(f"リレーが接続を閉じた: {value}")
    return received


async def _read_until_end(peer: Peer) -> None:
    try:
        while True:
            await peer.receive()
    except PeerClosed:
        return
    except TimeoutError:
        raise Finding("送信側を閉じても切断しない") from None


class Obligations:
    def __init__(self, script: Script, witnesses: dict[str, str]) -> None:
        self.unseen = dict(witnesses)
        self.unfinished = set(witnesses)
        self.events = Counter(script.events)
        self.counts = set(script.counts)
        self.surplus: list[str] = []

    def is_met(self) -> bool:
        return not (self.unfinished or self.events or self.counts)

    def note(self, message: list[Any]) -> None:
        name = message[1]
        match message[0]:
            case "OK":
                if self.events[name] <= 0:
                    self.surplus.append(name)
                self.events[name] -= 1
                if self.events[name] == 0:
                    del self.events[name]
            case "COUNT":
                self.counts.discard(name)
            case "EVENT" if self.unseen.get(name) == message[2]["id"]:
                del self.unseen[name]
            case "EOSE" if name not in self.unseen:
                self.unfinished.discard(name)
            case "CLOSED":
                self.counts.discard(name)
                if message[2].startswith(("rate-limited:", "error:")):
                    self.unseen.pop(name, None)
                    self.unfinished.discard(name)


async def _drain(peer: Peer, script: Script, corpus: Corpus, replies: list[list[Any]]) -> None:
    witnesses = {name: corpus.random.choice(corpus.crowd[1:400:4])["id"] for name in NAMES}
    left = Obligations(script, witnesses)
    for reply in replies:
        if reply[0] in ("OK", "COUNT", "CLOSED"):
            left.note(reply)
    left.unseen = dict(witnesses)
    left.unfinished = set(witnesses)
    for name, event_id in witnesses.items():
        peer.send_text(dump(["REQ", name, {"ids": [event_id], "limit": 1}]))
    try:
        while not left.is_met():
            opcode, value = await peer.receive()
            if opcode == TEXT:
                left.note(value)
            elif opcode == CLOSE:
                raise PeerClosed(f"リレーが接続を閉じた: {value}")
    except TimeoutError:
        raise Finding(
            f"応答が揃わない: 購読 {sorted(left.unfinished)}、OK {dict(left.events)}、"
            f"COUNT {sorted(left.counts)}"
        ) from None
    if left.surplus:
        raise Finding(f"OK が余分に届いた: {left.surplus[:5]}")
    for name in NAMES:
        peer.send_text(dump(["CLOSE", name]))
        peer.send_text(dump(["NEG-CLOSE", name]))
    peer.send(frame(9, b"closed"))
    while (await peer.receive()) != (PONG, b"closed"):
        pass
    for message in await peer.settle():
        if message[0] in ("EVENT", "OK", "COUNT", "EOSE"):
            raise Finding(f"すべて終えた後に届いた: {message!r:.300}")
