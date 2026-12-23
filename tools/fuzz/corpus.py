import json
import time
from collections.abc import Callable
from dataclasses import dataclass
from random import Random
from typing import Any

from ..nostr.event import MAX_TIMESTAMP, Key, sign_fields_unchecked
from ..nostr.negentropy import NegentropyClient, encode_varint, item_of
from ..nostr.nip42 import KIND_CLIENT_AUTH

RELAY_URL = "ws://relay.example/"
ADMIN = Key.from_label("sabotenic fuzz admin")
CROWD = Key.from_label("sabotenic fuzz crowd")
WRITERS = [Key.from_label(f"sabotenic fuzz writer {number}") for number in range(16)]
CROWD_KINDS = (1, 7, 30023, 4, 1059)
READABLE_KINDS = [1, 7, 30023]
MAX_MESSAGE_BYTES = 131_072

KINDS = [0, 1, 2, 3, 4, 5, 6, 7, 13, 14, 16, 17, 40, 41, 62, 1018, 1059, 1984, 9734, 9735]
KINDS += [9999, 10000, 10002, 10050, 13534, 19999, 20000, 22242, 27235, 28934, 29999, 30000]
KINDS += [30023, 30078, 31234, 39999, 40000, 65534, 65535]
TIMES = [0, 1, 2**31 - 1, 2**31, 2**32, 2**53, 2**53 + 1, 2**63 - 1, 2**63]
TIMES += [MAX_TIMESTAMP - 1, MAX_TIMESTAMP]
LENGTHS = [0, 1, 2, 31, 32, 33, 63, 64, 65, 127, 128, 254, 255, 256, 257, 480, 500, 510, 511, 512]
LENGTHS += [513, 1000, 1023, 1024, 1025, 4095, 4096, 4097, 8191, 16384, 65535, 65536, 100_000]
TEXTS = [
    "",
    " ",
    "\x00",
    "\x00\x01\x1f\x7f",
    '"\\\b\f\n\r\t/',
    "\u2028\u2029",
    "\ufeff",
    "\ufffd\ufffe\uffff",
    "\u202e\u200d\u0301",
    "\U0010ffff\U0001f335",
    "e\u0301" * 40,
    "\ud7ff\ue000",
    "ﷺ" * 30,
    "İıſK",
    "あ" * 64,
    "x" * 64,
    "x" * 65,
    "null",
    "-1",
    "1e400",
    "0" * 64,
    "f" * 64,
    "F" * 64,
    "g" * 64,
]


@dataclass(frozen=True)
class Raw:
    text: str


@dataclass(frozen=True)
class Pairs:
    items: tuple[tuple[str, Any], ...]


NUMBERS = ["-0", "-1", "0.0", "1.0", "1e3", "1E400", "-1e-400", "65535", "65536", "4294967296"]
NUMBERS += ["9007199254740993", "9223372036854775808", "18446744073709551615"]
NUMBERS += ["18446744073709551616", "1" * 400, "0." + "1" * 400, "01", "+1", "NaN", "Infinity"]
RAWS = [Raw(text) for text in NUMBERS]
RAWS += [Raw(text) for text in ('"\\ud800"', '"\\udc00\\ud800"', '"\\u0000"', '"\\x41"', "'a'")]
RAWS += [Raw(text) for text in ("", ",", "tru", "[1,]", "{1:2}", '{"a"}', "/**/", '"\n"')]
RAWS += [Raw("[" * depth + "]" * depth) for depth in (2, 127, 128, 129, 5000, 60_000)]
RAWS += [Raw('{"a":' * depth + "1" + "}" * depth) for depth in (127, 128, 5000)]
SCALARS: list[Any] = [None, True, False, 0, 1, -1, 1.5, [], {}, [[]], [None], {"": ""}]


def dump(value: Any) -> str:
    match value:
        case Raw(text):
            return text
        case Pairs(items):
            return "{" + ",".join(f"{dump(key)}:{dump(item)}" for key, item in items) + "}"
        case dict():
            return dump(Pairs(tuple(value.items())))
        case list() | tuple():
            return "[" + ",".join(dump(item) for item in value) + "]"
        case _:
            return json.dumps(value, ensure_ascii=False)


def text_of(random: Random) -> str:
    match random.randrange(4):
        case 0:
            return random.choice(TEXTS)
        case 1:
            return "x" * random.choice(LENGTHS)
        case 2:
            return random.choice("あ🌵é\u0301") * (random.choice(LENGTHS) // 4)
        case _:
            count = random.randrange(40)
            return "".join(chr(random.choice(PLANES)(random)) for _ in range(count))


PLANES: list[Callable[[Random], int]] = [
    lambda random: random.randrange(0x80),
    lambda random: random.randrange(0x80, 0xD800),
    lambda random: random.randrange(0xE000, 0x110000),
]


def value_of(random: Random) -> Any:
    pick = random.randrange(6)
    if pick == 0:
        return random.choice(RAWS)
    if pick == 1:
        return text_of(random)
    if pick == 2:
        return random.choice(TIMES)
    if pick == 3:
        return [text_of(random) for _ in range(random.randrange(4))]
    return random.choice(SCALARS)


def _paths(value: Any, path: tuple[Any, ...] = ()) -> list[tuple[Any, ...]]:
    found = [path]
    if isinstance(value, dict):
        for key, item in value.items():
            found += _paths(item, (*path, key))
    elif isinstance(value, list):
        for index, item in enumerate(value[:40]):
            found += _paths(item, (*path, index))
    return found


def _rewrite(value: Any, path: tuple[Any, ...], change: Callable[[Any], Any]) -> Any:
    if not path:
        return change(value)
    if isinstance(value, dict):
        return {k: _rewrite(v, path[1:], change) if k == path[0] else v for k, v in value.items()}
    copy = list(value)
    copy[path[0]] = _rewrite(copy[path[0]], path[1:], change)
    return copy


def _change_node(random: Random, node: Any) -> Any:
    if isinstance(node, dict) and node:
        keys = list(node)
        key = random.choice(keys)
        match random.randrange(4):
            case 0:
                return {k: v for k, v in node.items() if k != key}
            case 1:
                return Pairs((*node.items(), (key, value_of(random))))
            case 2:
                return Pairs((*node.items(), (key, node[key])))
            case _:
                return {**node, random.choice(FILTER_KEYS): value_of(random)}
    if isinstance(node, list) and node:
        at = random.randrange(len(node))
        match random.randrange(5):
            case 0:
                return node[:at] + node[at + 1 :]
            case 1:
                return [*node[:at], value_of(random), *node[at:]]
            case 2:
                return node[: at + 1] * random.choice([2, 3, 50, 700])
            case 3:
                return random.sample(node, len(node))
            case _:
                return node[:at]
    return value_of(random)


FILTER_KEYS = ["ids", "authors", "kinds", "since", "until", "limit", "search", "#e", "#p", "#t"]
FILTER_KEYS += ["#d", "#a", "#E", "#-", "#tt", "#", "", "&t", "#あ", "id", "Limit"]


def mutate(random: Random, message: list[Any]) -> str:
    for _ in range(random.choice([1, 1, 1, 2, 3])):
        path = random.choice(_paths(message))
        changed = _rewrite(message, path, lambda node: _change_node(random, node))
        if not isinstance(changed, list):
            return dump(changed)
        message = changed
        if any(isinstance(node, Pairs) for node in message):
            break
    return dump(message)


def mutate_text(random: Random, text: str) -> str:
    for _ in range(random.choice([1, 1, 2, 5])):
        at = random.randrange(len(text) + 1)
        match random.randrange(5):
            case 0:
                text = text[:at]
            case 1:
                text = text[:at] + text[at + random.choice([1, 2, 10]) :]
            case 2:
                text = text[:at] + random.choice('[]{}",:\\ \t\n\x00e-0') + text[at:]
            case 3:
                text = text[:at] + text_of(random)[:50] + text[at:]
            case _:
                text = text[:at] + text[max(0, at - 20) : at] * random.choice([1, 3]) + text[at:]
    return text


def fit(text: str) -> str:
    return text if len(text.encode("utf-8")) <= MAX_MESSAGE_BYTES else text[:20_000]


def tag_of(random: Random) -> list[str]:
    writer = random.choice(WRITERS).pubkey
    other = random.randbytes(32).hex()
    fixed = [
        [],
        [""],
        ["", ""],
        ["-"],
        ["-", "x"],
        ["e"],
        ["e", ""],
        ["e", other],
        ["e", other.upper()],
        ["p", writer],
        ["p", ""],
        ["d"],
        ["d", ""],
        ["a"],
        ["a", f"30023:{writer}:"],
        ["a", f"30023:{writer}:x:y"],
        ["a", f"65536:{writer}:x"],
        ["a", f"-1:{writer}:x"],
        ["a", "::"],
        ["k", "1059"],
        ["relay", RELAY_URL],
        ["relay", "ALL_RELAYS"],
        ["h", "group"],
        ["nonce", "1", "256"],
        ["nonce"],
        ["t"],
        ["あ", "x"],
        ["\x00", "\x00"],
        ["expiration"],
        ["expiration", ""],
        ["expiration", "0"],
        ["expiration", "-1"],
        ["expiration", "1e3"],
        ["expiration", str(MAX_TIMESTAMP)],
        ["expiration", str(MAX_TIMESTAMP + 1)],
        ["expiration", str(int(time.time()) + 1)],
        ["expiration", "9" * 5000],
    ]
    match random.randrange(4):
        case 0:
            return [random.choice("abdegpqtzATZ"), text_of(random)]
        case 1:
            return [random.choice("dtr"), "x" * random.choice(LENGTHS), *[""] * random.randrange(3)]
        case 2:
            return [text_of(random)[:300] for _ in range(random.randrange(5))]
        case _:
            return random.choice(fixed)


def created_at_of(random: Random) -> int:
    now = int(time.time())
    near = [now, now, now, now - 1, now + 1, now - 600, now + 890, now + 910, now - 86400 * 365]
    return random.choice(near if random.random() < 0.7 else TIMES)


def event_of(random: Random, key: Key | None = None) -> dict[str, Any]:
    if random.random() < 0.04:
        many = random.choice([500, 1999, 2000, 2001, 3000])
        tags = [["t", str(number)] for number in range(many)]
    else:
        tags = [tag_of(random) for _ in range(random.choice([0, 0, 1, 2, 5, 30]))]
    fields = {
        "created_at": created_at_of(random),
        "kind": random.choice(KINDS) if random.random() < 0.8 else random.randrange(65536),
        "tags": tags,
        "content": text_of(random),
    }
    return sign_fields_unchecked(fields, key or random.choice(WRITERS))


def auth_of(random: Random, challenge: str) -> dict[str, Any]:
    tags = [["relay", RELAY_URL], ["challenge", challenge], ["n", str(random.random())]]
    fields = {"created_at": int(time.time()), "kind": KIND_CLIENT_AUTH, "tags": tags, "content": ""}
    return sign_fields_unchecked(fields, random.choice(WRITERS))


def filter_of(random: Random, known: list[dict[str, Any]]) -> dict[str, Any]:
    made: dict[str, Any] = {}
    for name in random.sample(FILTER_KEYS[:12], random.choice([0, 1, 2, 2, 3, 5])):
        event = random.choice(known)
        match name:
            case "ids":
                made[name] = [event["id"]] * random.choice([0, 1, 2])
            case "authors":
                keys = [CROWD, *WRITERS]
                made[name] = [key.pubkey for key in random.sample(keys, random.randrange(17))]
            case "kinds":
                made[name] = random.sample(KINDS, random.choice([0, 1, 3, len(KINDS)]))
            case "since" | "until":
                made[name] = created_at_of(random)
            case "limit":
                made[name] = random.choice([0, 1, 2, 499, 500, 501, 10**6, MAX_TIMESTAMP])
            case "search":
                made[name] = random.choice([text_of(random)[:100], "crowd", "サボテン", 'a "b" -c'])
            case "#e" | "#p":
                many = random.choice([0, 1, 1, 20, 1999, 2000, 2001])
                made[name] = [f"{number:064x}" for number in range(many)]
            case _:
                made[name] = [text_of(random) for _ in range(random.choice([0, 1, 1, 3]))]
    if random.random() < 0.05:
        made = {"authors": [f"{n:064x}" for n in range(1900)], **made}
    return made


def hostile_sync_bytes(random: Random, base: bytes) -> bytes:
    match random.randrange(8):
        case 0:
            return base[: random.randrange(len(base) + 1)]
        case 1:
            at = random.randrange(len(base) + 1)
            return base[:at] + random.randbytes(random.choice([1, 2, 16, 40])) + base[at:]
        case 2:
            changed = bytearray(base)
            for _ in range(random.choice([1, 3, 20])):
                if changed:
                    changed[random.randrange(len(changed))] = random.randrange(256)
            return bytes(changed)
        case 3:
            return bytes([random.randrange(256)]) + base[1:]
        case 4:
            bound = encode_varint(random.choice([0, 1, 2, 2**32, 2**64 - 1, 2**64, 2**70]))
            prefix = random.randbytes(random.choice([0, 1, 32, 33]))
            mode = encode_varint(random.choice([0, 1, 2, 3, 2**63]))
            count = encode_varint(random.choice([0, 1, 1000, 2**32, 2**64 - 1, 2**64]))
            body = random.randbytes(random.choice([0, 16, 32, 64]))
            return b"\x61" + (bound + bytes([len(prefix)]) + prefix + mode + count + body)
        case 5:
            step = b"\x02\x00\x00"
            return b"\x61" + step * random.choice([1, 100, 10_000])
        case 6:
            each = b"\x02\x00\x01" + random.randbytes(16)
            return b"\x61" + each * random.choice([1, 100, 1500])
        case _:
            return base


@dataclass
class Corpus:
    random: Random
    crowd: list[dict[str, Any]]

    def sync_message(self) -> bytes:
        random = self.random
        many = random.choice([0, 1, 30, 300, len(self.crowd)])
        known = random.sample(self.crowd, min(many, len(self.crowd)))
        limit = random.choice([None, 4096, 60_000])
        return NegentropyClient([item_of(event) for event in known], limit).initiate()

    def identifier(self) -> str:
        unique = f"s{self.random.getrandbits(40):x}"
        is_plain = self.random.random() < 0.7
        return unique if is_plain else unique + text_of(self.random)[:50]

    def crowd_filter(self) -> dict[str, Any]:
        random = self.random
        oldest, newest = self.crowd[-1]["created_at"], self.crowd[0]["created_at"]
        made: dict[str, Any] = {"authors": [CROWD.pubkey]}
        made["kinds"] = random.sample(READABLE_KINDS, random.choice([1, 2, 3]))
        if random.random() < 0.4:
            made["#t"] = random.sample([f"t{number}" for number in range(8)], random.choice([1, 3]))
        if random.random() < 0.3:
            made["#p"] = [key.pubkey for key in random.sample(WRITERS, random.choice([1, 5]))]
        if random.random() < 0.4:
            made["since"] = random.choice([0, random.randint(oldest, newest), newest, 2**63])
        if random.random() < 0.4:
            made["until"] = random.choice([random.randint(oldest, newest), MAX_TIMESTAMP, 0])
        if random.random() < 0.6:
            made["limit"] = random.choice([1, 2, 50, 499, 500, 501, MAX_TIMESTAMP])
        if random.random() < 0.2:
            made["ids"] = [event["id"] for event in random.sample(self.crowd, 5)]
        return made

    def valid_message(self, challenge: str | None) -> list[Any]:
        random = self.random
        pick = random.choices(
            ["EVENT", "REQ", "COUNT", "CLOSE", "AUTH", "NEG-OPEN", "NEG-MSG", "NEG-CLOSE"],
            [30, 25, 10, 5, 8, 14, 5, 3],
        )[0]
        name = self.identifier()
        match pick:
            case "EVENT":
                return [pick, event_of(random)]
            case "REQ" | "COUNT":
                if random.random() < 0.4:
                    return [pick, name, self.crowd_filter()]
                many = random.choice([1, 1, 1, 2, 10, 11])
                return [pick, name, *(filter_of(random, self.crowd) for _ in range(many))]
            case "CLOSE" | "NEG-CLOSE":
                return [pick, name]
            case "AUTH":
                text = challenge if challenge and random.random() < 0.8 else text_of(random)[:99]
                return [pick, auth_of(random, text)]
            case "NEG-OPEN":
                chosen = random.choice([{"authors": [CROWD.pubkey]}, {}, {"kinds": [1]}])
                filter_ = chosen if random.random() < 0.6 else filter_of(random, self.crowd)
                message = self.sync_message()
                if random.random() < 0.5:
                    message = hostile_sync_bytes(random, message)
                return [pick, name, filter_, message.hex()]
            case _:
                return [pick, name, hostile_sync_bytes(random, self.sync_message()).hex()]


def make_crowd(count: int) -> list[dict[str, Any]]:
    now = int(time.time())
    events = []
    for number in range(count):
        kind = CROWD_KINDS[number % len(CROWD_KINDS)] if number % 4 == 0 else 1
        tags = [["d", str(number)], ["t", f"t{number % 7}"], ["p", WRITERS[number % 16].pubkey]]
        fields = {
            "created_at": now - 10 - number // 3,
            "kind": kind,
            "tags": tags,
            "content": f"crowd サボテン {number} " + "x" * 1500,
        }
        events.append(sign_fields_unchecked(fields, CROWD))
    return events
