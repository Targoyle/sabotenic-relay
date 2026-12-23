import itertools
import time
from collections.abc import Callable, Iterable
from random import Random
from typing import Any

from ..nostr.event import Key, compute_id, sign_with_id
from ..nostr.nip59 import KIND_GIFT_WRAP, UNENCRYPTED_PLACEHOLDER
from ..nostr.nip62 import ALL_RELAYS, KIND_REQUEST_TO_VANISH
from .ledger import Event, Ledger, Plan
from .settings import SERVICE_URL

WORDS = (
    "サボテン",
    "リレー",
    "夕焼け",
    "珈琲",
    "散歩",
    "新幹線",
    "温泉",
    "図書館",
    "cactus",
    "relay",
    "coffee",
    "sunset",
)
TOPICS = tuple(f"topic{number}" for number in range(200))
KIND_NOTE = 1
KIND_DELETION = 5
KIND_REACTION = 7
KIND_LARGE_EPHEMERAL = 20_001
KIND_ARTICLE = 30_023
KIND_APP_DATA = 30_078
KIND_DRAFT = 31_234
REPLACEABLE_KINDS = (0, 3, 10_002)
FIRST_IDEOGRAPH, LAST_IDEOGRAPH = 0x4E00, 0x9FA5
BACKDATE_SECONDS = 1_000_000
MOST_RECENT_NOTES = 400

Tags = list[list[str]]


def random_ideographs(rng: Random, count: int) -> str:
    return "".join(chr(rng.randint(FIRST_IDEOGRAPH, LAST_IDEOGRAPH)) for _ in range(count))


def sentence(rng: Random, words: int = 8) -> str:
    return " ".join(rng.choices(WORDS, k=words)) + " " + random_ideographs(rng, 6)


def mined_event(
    key: Key, kind: int, content: str = "", tags: Iterable[list[str]] = (), created_at: int = 0
) -> Event:
    base = [list(tag) for tag in tags]
    for nonce in itertools.count():
        fields: dict[str, Any] = {
            "pubkey": key.pubkey,
            "created_at": created_at or int(time.time()),
            "kind": kind,
            "tags": [*base, ["nonce", str(nonce), "1"]],
            "content": content,
        }
        event_id = compute_id(fields)
        if int(event_id[0], 16) < 8:
            return sign_with_id(event_id, fields, key)
    raise AssertionError("unreachable")


class Author:
    def __init__(self, key: Key, rng: Random, ledger: Ledger) -> None:
        self.key = key
        self.rng = rng
        self._ledger = ledger
        self._recent: list[str] = []
        self._versions: dict[tuple[int, str], list[str]] = {}
        self._clock = int(time.time()) - BACKDATE_SECONDS

    def _event(self, kind: int, content: str = "", tags: Tags | None = None, at: int = 0) -> Event:
        return mined_event(self.key, kind, content, tags or [], at)

    def _tick(self) -> int:
        self._clock += 1
        return self._clock

    def note(self, content: str | None = None) -> Plan:
        rng = self.rng
        tags = [["t", topic] for topic in rng.sample(TOPICS, rng.randint(0, 4))]
        event = self._event(KIND_NOTE, sentence(rng) if content is None else content, tags)
        self._recent.append(event["id"])
        del self._recent[:-MOST_RECENT_NOTES]
        return Plan(event)

    def long_note(self) -> Plan:
        return self.note(random_ideographs(self.rng, self.rng.randint(3_000, 18_000)))

    def reaction(self) -> Plan:
        target = self.rng.choice(self._recent) if self._recent else "0" * 64
        return Plan(self._event(KIND_REACTION, "+", [["e", target], ["p", self.key.pubkey]]))

    def replacement(self, kind: int, identifier: str = "") -> Plan:
        rng = self.rng
        tags = [["d", identifier]] if identifier else []
        tags += [["p", f"{rng.getrandbits(256):064x}"] for _ in range(rng.randint(0, 60))]
        event = self._event(kind, sentence(rng, 30), tags, self._tick())
        versions = self._versions.setdefault((kind, identifier), [])
        previous = [id_ for id_ in versions if id_ not in self._ledger.gone]
        versions[:] = [*previous, event["id"]]
        return Plan(event, removes=tuple(previous))

    def expiring(self, seconds: int) -> Plan:
        expires_at = int(time.time()) + seconds
        event = self._event(KIND_NOTE, sentence(self.rng), [["expiration", str(expires_at)]])
        return Plan(event, expires_at=expires_at)

    def deletion(self, targets: Iterable[str]) -> Plan:
        targets = tuple(targets)
        event = self._event(KIND_DELETION, "", [["e", target] for target in targets])
        return Plan(event, removes=targets)

    def deletion_of_recent_notes(self, most: int) -> Plan:
        settled = [id_ for id_ in self._recent if id_ in self._ledger.kept]
        targets = self.rng.sample(settled, min(len(settled), self.rng.randint(1, most)))
        self._recent = [id_ for id_ in self._recent if id_ not in targets]
        return self.deletion(targets)

    def gift_wrap(self, recipient: str) -> Plan:
        one_time_key = Key.from_secret(self.rng.randbytes(32))
        tags = [["p", recipient]]
        return Plan(mined_event(one_time_key, KIND_GIFT_WRAP, UNENCRYPTED_PLACEHOLDER, tags))

    def large_ephemeral(self, characters: int) -> Plan:
        content = random_ideographs(self.rng, 1_000) * (characters // 1_000)
        return Plan(self._event(KIND_LARGE_EPHEMERAL, content), is_stored=False)

    def vanish_request(self, targets: Iterable[str]) -> Plan:
        relay = self.rng.choice((ALL_RELAYS, SERVICE_URL))
        event = self._event(KIND_REQUEST_TO_VANISH, "", [["relay", relay]])
        return Plan(event, removes=tuple(targets))


def mixed_batch(author: Author, recipients: list[str], size: int) -> list[Plan]:
    rng = author.rng
    choices: list[tuple[Callable[[], Plan], int]] = [
        (author.note, 40),
        (author.long_note, 4),
        (author.reaction, 15),
        (lambda: author.expiring(rng.randint(2, 15)), 8),
        (lambda: author.gift_wrap(rng.choice(recipients)), 10),
        (lambda: author.large_ephemeral(18_000), 3),
    ]
    makers, weights = zip(*choices, strict=True)
    batch = [make() for make in rng.choices(makers, weights, k=size)]
    batch.append(author.replacement(rng.choice(REPLACEABLE_KINDS)))
    batch.append(author.replacement(KIND_ARTICLE, f"article{rng.randint(0, 20)}"))
    batch.append(author.deletion_of_recent_notes(10))
    return batch


def broken_event(author: Author) -> Event:
    event = mined_event(author.key, KIND_NOTE, "the signature is of another event")
    return {**event, "content": "changed after signing"}
