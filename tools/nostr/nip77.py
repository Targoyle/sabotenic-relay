from collections.abc import Iterable
from dataclasses import dataclass
from typing import Any

from .client import RelayClient
from .negentropy import Item, NegentropyClient

MAX_ROUNDS = 10_000


class SyncDidNotFinish(Exception):
    pass


@dataclass(frozen=True)
class Difference:
    have: set[str]
    need: set[str]
    rounds: int


async def synchronize(
    client: RelayClient,
    subscription_id: str,
    filter_: dict[str, Any],
    items: Iterable[Item],
    *,
    frame_size_limit: int | None = None,
    max_rounds: int = MAX_ROUNDS,
) -> Difference:
    negentropy = NegentropyClient(items, frame_size_limit)
    reply = await client.neg_open(subscription_id, filter_, negentropy.initiate())
    for rounds in range(1, max_rounds + 1):
        message = negentropy.reconcile(reply)
        if message is None:
            await client.neg_close(subscription_id)
            return Difference(
                have={id_.hex() for id_ in negentropy.have},
                need={id_.hex() for id_ in negentropy.need},
                rounds=rounds,
            )
        reply = await client.neg_msg(subscription_id, message)
    raise SyncDidNotFinish(f"sync did not finish in {max_rounds} rounds")
