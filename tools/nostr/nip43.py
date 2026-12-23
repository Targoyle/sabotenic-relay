from dataclasses import dataclass
from typing import Any

from .event import HEX64, Key, compute_id, make_event, structure_error, verify_signature_over_id
from .nip42 import reason_prefix

KIND_MEMBER_LIST = 13534
KIND_ROLE = 33534
KIND_MEMBER_ADDED = 8000
KIND_MEMBER_REMOVED = 8001
KIND_JOIN_REQUEST = 28934
KIND_LEAVE_REQUEST = 28936
KINDS_OF_THE_RELAY = (KIND_MEMBER_LIST, KIND_ROLE, KIND_MEMBER_ADDED, KIND_MEMBER_REMOVED)
PROTECTED = ["-"]
ALREADY = "duplicate"
MAX_HUE = 360


class NotFromTheRelay(ValueError):
    pass


@dataclass(frozen=True)
class Role:
    id: str
    label: str | None = None
    description: str | None = None
    color: int | None = None
    order: int | None = None


def make_join_request(key: Key, claim: str, created_at: int | None = None) -> dict[str, Any]:
    tags = [PROTECTED, ["claim", claim]]
    return make_event(key, kind=KIND_JOIN_REQUEST, tags=tags, created_at=created_at)


def make_leave_request(key: Key, created_at: int | None = None) -> dict[str, Any]:
    return make_event(key, kind=KIND_LEAVE_REQUEST, tags=[PROTECTED], created_at=created_at)


def is_already_done(message: str) -> bool:
    return reason_prefix(message) == ALREADY


def relay_pubkey(info: dict[str, Any]) -> str | None:
    pubkey = info.get("self")
    return pubkey if isinstance(pubkey, str) and HEX64.fullmatch(pubkey) else None


def check_is_from_relay(event: dict[str, Any], info: dict[str, Any]) -> None:
    error = structure_error(event)
    if error is not None:
        raise NotFromTheRelay(error)
    if event["id"] != compute_id(event) or not verify_signature_over_id(event):
        raise NotFromTheRelay("event has a wrong id or signature")
    if event["pubkey"] != relay_pubkey(info):
        raise NotFromTheRelay("event is not signed by the key in `self`")
    if PROTECTED not in event["tags"]:
        raise NotFromTheRelay("event has no `-` tag")


def _expect_kind(event: dict[str, Any], *kinds: int) -> None:
    if event["kind"] not in kinds:
        raise ValueError(f"unexpected kind: {event['kind']}")


def _first_values(event: dict[str, Any]) -> dict[str, str]:
    return {tag[0]: tag[1] for tag in reversed(event["tags"]) if len(tag) >= 2}


def members_of(event: dict[str, Any]) -> dict[str, list[str]]:
    _expect_kind(event, KIND_MEMBER_LIST)
    return {
        tag[1]: tag[2:]
        for tag in event["tags"]
        if len(tag) >= 2 and tag[0] == "member" and HEX64.fullmatch(tag[1])
    }


def _integer(text: str | None) -> int | None:
    try:
        return None if text is None else int(text)
    except ValueError:
        return None


def role_of(event: dict[str, Any]) -> Role:
    _expect_kind(event, KIND_ROLE)
    values = _first_values(event)
    color = _integer(values.get("color"))
    return Role(
        id=values.get("d", ""),
        label=values.get("label"),
        description=values.get("description"),
        color=color if color is not None and 0 <= color <= MAX_HUE else None,
        order=_integer(values.get("order")),
    )


def changed_member(event: dict[str, Any]) -> str | None:
    _expect_kind(event, KIND_MEMBER_ADDED, KIND_MEMBER_REMOVED)
    return _first_values(event).get("p")
