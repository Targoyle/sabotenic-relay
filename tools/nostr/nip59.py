from typing import Any

from .event import Key, make_event

KIND_GIFT_WRAP = 1059
UNENCRYPTED_PLACEHOLDER = "placeholder instead of an encrypted seal"


def make_gift_wrap(
    recipient_pubkey: str, created_at: int | None = None, one_time_key: Key | None = None
) -> dict[str, Any]:
    return make_event(
        one_time_key or Key.random(),
        kind=KIND_GIFT_WRAP,
        content=UNENCRYPTED_PLACEHOLDER,
        tags=[["p", recipient_pubkey]],
        created_at=created_at,
    )
