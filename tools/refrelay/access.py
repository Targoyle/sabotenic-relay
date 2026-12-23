from dataclasses import dataclass
from typing import Any

from ..nostr.nip62 import asks_relay_to_vanish
from .filters import Filter

NEEDS_AUTH = "auth-required: authenticate first"
NOT_ALLOWED = "restricted: this key is not allowed to do that"


@dataclass(frozen=True)
class Settings:
    relay_urls: tuple[str, ...] = ()
    auth_required: bool = False
    auth_read_kinds: frozenset[int] = frozenset()
    auth_write_kinds: frozenset[int] = frozenset()
    allowed_pubkeys: frozenset[str] = frozenset()
    sync_frame_size_limit: int = 60_000


def _refusal(settings: Settings, pubkeys: set[str]) -> str | None:
    if not pubkeys:
        return NEEDS_AUTH
    if settings.allowed_pubkeys and settings.allowed_pubkeys.isdisjoint(pubkeys):
        return NOT_ALLOWED
    return None


def write_refusal(settings: Settings, event: dict[str, Any], pubkeys: set[str]) -> str | None:
    if asks_relay_to_vanish(event, settings.relay_urls):
        return None
    if settings.auth_required or event["kind"] in settings.auth_write_kinds:
        return _refusal(settings, pubkeys)
    return None


def read_refusal(settings: Settings, filters: list[Filter], pubkeys: set[str]) -> str | None:
    names_guarded_kind = any(
        filter_.kinds and filter_.kinds & settings.auth_read_kinds for filter_ in filters
    )
    if settings.auth_required or names_guarded_kind:
        return _refusal(settings, pubkeys)
    return None


def is_visible(settings: Settings, event: dict[str, Any], pubkeys: set[str]) -> bool:
    if event["kind"] not in settings.auth_read_kinds:
        return True
    recipients = {tag[1] for tag in event["tags"] if len(tag) >= 2 and tag[0] == "p"}
    is_party = not pubkeys.isdisjoint({event["pubkey"]} | recipients)
    return is_party and _refusal(settings, pubkeys) is None
