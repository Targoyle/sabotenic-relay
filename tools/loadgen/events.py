import math
import random
import string
from collections.abc import Sequence
from concurrent.futures import ProcessPoolExecutor
from dataclasses import dataclass
from functools import cache
from typing import Any

from ..nostr.event import Key, compute_id, make_event, to_json

PARALLEL_SIGNING_THRESHOLD = 5000
CREATED_AT_ORDERS = ("random", "ascending")


@cache
def _key(run_id: str, index: int) -> Key:
    return Key.from_label(f"sabotenic-loadgen-{run_id}-{index}")


@dataclass(frozen=True)
class Spec:
    run_id: str
    authors: int
    tags: int
    kinds: tuple[int, ...]
    content_bytes: int
    created_at: int
    created_at_spread: int = 0
    batch: str = ""
    created_at_order: str = "random"
    events: int = 0

    def key(self, index: int) -> Key:
        return _key(self.run_id, index)

    def tag(self, index: int) -> str:
        return f"load-{self.run_id}-{index}"


@dataclass(frozen=True)
class Prepared:
    id: str
    pubkey: str
    kind: int
    tag: str
    message: str


def _age(spec: Spec, number: int, rng: random.Random) -> int:
    if not spec.created_at_spread:
        return 0
    if spec.created_at_order == "ascending" and spec.events > 0:
        newest = spec.events - 1
        if number >= newest:
            return 0
        return spec.created_at_spread - spec.created_at_spread * number // newest
    return rng.randrange(spec.created_at_spread + 1)


def _fields(spec: Spec, number: int) -> tuple[int, dict[str, Any]]:
    name = f"{spec.run_id}-{spec.batch}" if spec.batch else spec.run_id
    rng = random.Random(f"{name}-{number}")
    author = rng.randrange(spec.authors)
    kind = rng.choice(spec.kinds)
    tag = spec.tag(rng.randrange(spec.tags))
    head = f"{name} {number} "
    filler = rng.choices(string.ascii_letters + " ", k=max(0, spec.content_bytes - len(head)))
    age = _age(spec, number, rng)
    return author, {
        "kind": kind,
        "content": head + "".join(filler),
        "tags": [["t", tag]],
        "created_at": max(0, spec.created_at - age),
    }


def event_id(spec: Spec, number: int) -> str:
    author, fields = _fields(spec, number)
    return compute_id({"pubkey": spec.key(author).pubkey, **fields})


def build_events(spec: Spec, numbers: Sequence[int]) -> list[Prepared]:
    prepared = []
    for number in numbers:
        author, fields = _fields(spec, number)
        event = make_event(spec.key(author), **fields)
        message = to_json(["EVENT", event])
        prepared.append(
            Prepared(event["id"], event["pubkey"], event["kind"], event["tags"][0][1], message)
        )
    return prepared


def prepare(spec: Spec, count: int, processes: int) -> list[Prepared]:
    if processes <= 1 or count < PARALLEL_SIGNING_THRESHOLD:
        return build_events(spec, range(count))
    size = math.ceil(count / (processes * 4))
    chunks_of_numbers = [range(s, min(s + size, count)) for s in range(0, count, size)]
    with ProcessPoolExecutor(max_workers=processes) as pool:
        chunks = pool.map(build_events, [spec] * len(chunks_of_numbers), chunks_of_numbers)
        return [event for chunk in chunks for event in chunk]
