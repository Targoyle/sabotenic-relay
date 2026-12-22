import math
import random
import string
from concurrent.futures import ProcessPoolExecutor
from dataclasses import dataclass

from ..nostr.event import Key, make_event, to_json

PARALLEL_SIGNING_THRESHOLD = 5000


@dataclass(frozen=True)
class Spec:
    run_id: str
    authors: int
    tags: int
    kinds: tuple[int, ...]
    content_bytes: int
    created_at: int

    def key(self, index: int) -> Key:
        return Key.from_label(f"sabotenic-loadgen-{self.run_id}-{index}")

    def tag(self, index: int) -> str:
        return f"load-{self.run_id}-{index}"


@dataclass(frozen=True)
class Prepared:
    id: str
    pubkey: str
    kind: int
    tag: str
    message: str


def _build(spec: Spec, start: int, stop: int) -> list[Prepared]:
    keys: dict[int, Key] = {}
    prepared = []
    for number in range(start, stop):
        rng = random.Random(f"{spec.run_id}-{number}")
        author = rng.randrange(spec.authors)
        if author not in keys:
            keys[author] = spec.key(author)
        kind = rng.choice(spec.kinds)
        tag = spec.tag(rng.randrange(spec.tags))
        head = f"{spec.run_id} {number} "
        filler = rng.choices(string.ascii_letters + " ", k=max(0, spec.content_bytes - len(head)))
        event = make_event(
            keys[author],
            kind=kind,
            content=head + "".join(filler),
            tags=[["t", tag]],
            created_at=spec.created_at,
        )
        message = to_json(["EVENT", event])
        prepared.append(Prepared(event["id"], event["pubkey"], kind, tag, message))
    return prepared


def prepare(spec: Spec, count: int, processes: int) -> list[Prepared]:
    if processes <= 1 or count < PARALLEL_SIGNING_THRESHOLD:
        return _build(spec, 0, count)
    size = math.ceil(count / (processes * 4))
    starts = range(0, count, size)
    with ProcessPoolExecutor(max_workers=processes) as pool:
        chunks = pool.map(
            _build, [spec] * len(starts), starts, [min(s + size, count) for s in starts]
        )
        return [event for chunk in chunks for event in chunk]
