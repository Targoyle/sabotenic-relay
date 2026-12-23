import json
import re
from collections.abc import Callable, Iterable
from dataclasses import dataclass
from enum import Enum
from typing import Any, NamedTuple

from ..nostr.event import HEX64
from ..nostr.nip59 import KIND_GIFT_WRAP
from ..nostr.nip62 import KIND_REQUEST_TO_VANISH, asks_relay_to_vanish, named_relays
from .filters import Filter, matches

Event = dict[str, Any]
Pubkey = str
EventId = str


class Address(NamedTuple):
    kind: int
    pubkey: Pubkey
    identifier: str


KIND_DELETION = 5
REPOST_KINDS = (6, 16)
KINDS_UNAFFECTED_BY_DELETION = (KIND_DELETION, KIND_REQUEST_TO_VANISH)
DIGITS = re.compile(r"[0-9]+")


class KindClass(Enum):
    REGULAR = "regular"
    REPLACEABLE = "replaceable"
    EPHEMERAL = "ephemeral"
    ADDRESSABLE = "addressable"


def classify(kind: int) -> KindClass:
    if kind in (0, 3) or 10000 <= kind < 20000:
        return KindClass.REPLACEABLE
    if 20000 <= kind < 30000:
        return KindClass.EPHEMERAL
    if 30000 <= kind < 40000:
        return KindClass.ADDRESSABLE
    return KindClass.REGULAR


def tag_value(event: Event, name: str) -> str | None:
    for tag in event["tags"]:
        if tag and tag[0] == name:
            return tag[1] if len(tag) >= 2 else None
    return None


def address_of(event: Event) -> Address | None:
    match classify(event["kind"]):
        case KindClass.REPLACEABLE:
            return Address(event["kind"], event["pubkey"], "")
        case KindClass.ADDRESSABLE:
            return Address(event["kind"], event["pubkey"], tag_value(event, "d") or "")
        case _:
            return None


def parse_address(value: str) -> Address | None:
    parts = value.split(":", 2)
    if len(parts) != 3:
        return None
    kind_text, pubkey, identifier = parts
    if not DIGITS.fullmatch(kind_text) or len(kind_text) > 5 or not HEX64.fullmatch(pubkey):
        return None
    kind = int(kind_text)
    if kind > 65535:
        return None
    match classify(kind):
        case KindClass.REPLACEABLE if identifier == "":
            return Address(kind, pubkey, "")
        case KindClass.ADDRESSABLE:
            return Address(kind, pubkey, identifier)
        case _:
            return None


def is_expired(event: Event, now: float) -> bool:
    value = tag_value(event, "expiration")
    if value is None or not DIGITS.fullmatch(value) or len(value) > 20:
        return False
    return int(value) <= now


def is_protected(event: Event) -> bool:
    return _has_protected_tag(event["tags"])


def embeds_protected_event(event: Event) -> bool:
    if event["kind"] not in REPOST_KINDS:
        return False
    try:
        embedded = json.loads(event["content"])
    except (ValueError, RecursionError):
        return False
    return isinstance(embedded, dict) and _has_protected_tag(embedded.get("tags"))


def _has_protected_tag(tags: object) -> bool:
    return isinstance(tags, list) and any(
        isinstance(tag, list) and tag[:1] == ["-"] for tag in tags
    )


def is_gift_wrap_for(event: Event, pubkey: Pubkey) -> bool:
    return event["kind"] == KIND_GIFT_WRAP and any(
        len(tag) >= 2 and tag[0] == "p" and tag[1] == pubkey for tag in event["tags"]
    )


def visible_to_everyone(_event: Event) -> bool:
    return True


def sort_key(event: Event) -> tuple[int, str]:
    return (-event["created_at"], event["id"])


@dataclass
class AddResult:
    accepted: bool
    message: str = ""
    broadcast: bool = False


class Store:
    def __init__(self, relay_urls: Iterable[str] = ()) -> None:
        self.relay_urls = tuple(relay_urls)
        self.events: dict[str, Event] = {}
        self.addresses: dict[Address, EventId] = {}
        self.ids_deleted_by_author: set[tuple[Pubkey, EventId]] = set()
        self.address_deleted_until: dict[Address, int] = {}
        self.vanished_until: dict[Pubkey, int] = {}
        self.vanished_ids: set[EventId] = set()

    def add(self, event: Event, now: float) -> AddResult:
        event_id, pubkey, kind = event["id"], event["pubkey"], event["kind"]
        if is_protected(event):
            return AddResult(False, "blocked: this relay does not accept protected events")
        if embeds_protected_event(event):
            return AddResult(
                False, "blocked: reposts of protected events must not embed the reposted event"
            )
        if is_expired(event, now):
            return AddResult(False, "invalid: event has expired")
        if event_id in self.vanished_ids:
            return AddResult(False, "blocked: this event was removed by a request to vanish")
        if kind == KIND_REQUEST_TO_VANISH and not named_relays(event):
            return AddResult(False, "invalid: a request to vanish needs a relay tag")
        if kind != KIND_REQUEST_TO_VANISH and event["created_at"] <= self.vanished_until.get(
            pubkey, -1
        ):
            return AddResult(False, "blocked: the author asked this relay to vanish")
        if (
            kind not in KINDS_UNAFFECTED_BY_DELETION
            and (pubkey, event_id) in self.ids_deleted_by_author
        ):
            return AddResult(False, "blocked: this event was deleted by its author")
        address = address_of(event)
        if address is not None and event["created_at"] <= self.address_deleted_until.get(
            address, -1
        ):
            return AddResult(False, "blocked: this address was deleted by its author")
        if classify(kind) is KindClass.EPHEMERAL:
            return AddResult(True, broadcast=True)
        if event_id in self.events:
            return AddResult(True, "duplicate: already have this event")
        if address is not None:
            current = self.addresses.get(address)
            if current is not None:
                if sort_key(self.events[current]) < sort_key(event):
                    return AddResult(True, "duplicate: a newer version is already stored")
                self._remove(current)
            self.addresses[address] = event_id
        if kind == KIND_DELETION:
            self._apply_deletion(event)
        if asks_relay_to_vanish(event, self.relay_urls):
            self._apply_vanish(event)
        self.events[event_id] = event
        return AddResult(True, broadcast=True)

    def _remove(self, event_id: str) -> None:
        event = self.events.pop(event_id)
        address = address_of(event)
        if address is not None and self.addresses.get(address) == event_id:
            del self.addresses[address]

    def _apply_deletion(self, request: Event) -> None:
        pubkey = request["pubkey"]
        for tag in request["tags"]:
            if len(tag) < 2:
                continue
            name, value = tag[0], tag[1]
            if name == "e" and HEX64.fullmatch(value):
                self.ids_deleted_by_author.add((pubkey, value))
                target = self.events.get(value)
                if (
                    target
                    and target["pubkey"] == pubkey
                    and target["kind"] not in KINDS_UNAFFECTED_BY_DELETION
                ):
                    self._remove(value)
            elif name == "a":
                address = parse_address(value)
                if address is None or address.pubkey != pubkey:
                    continue
                until = max(self.address_deleted_until.get(address, -1), request["created_at"])
                self.address_deleted_until[address] = until
                current = self.addresses.get(address)
                if current and self.events[current]["created_at"] <= request["created_at"]:
                    self._remove(current)

    def _apply_vanish(self, request: Event) -> None:
        pubkey, until = request["pubkey"], request["created_at"]
        self.vanished_until[pubkey] = max(self.vanished_until.get(pubkey, -1), until)
        for event in list(self.events.values()):
            written_before = event["pubkey"] == pubkey and event["created_at"] <= until
            if written_before or is_gift_wrap_for(event, pubkey):
                self._remove(event["id"])
                self.vanished_ids.add(event["id"])

    def _servable(self, now: float, visible: Callable[[Event], bool]) -> Iterable[Event]:
        return (
            event for event in self.events.values() if not is_expired(event, now) and visible(event)
        )

    def query(
        self,
        filters: list[Filter],
        now: float,
        visible: Callable[[Event], bool] = visible_to_everyone,
    ) -> list[Event]:
        found: dict[str, Event] = {}
        for filter_ in filters:
            matched = sorted(
                (e for e in self._servable(now, visible) if matches(filter_, e)), key=sort_key
            )
            if filter_.limit is not None:
                matched = matched[: filter_.limit]
            found.update((event["id"], event) for event in matched)
        return sorted(found.values(), key=sort_key)

    def count(
        self,
        filters: list[Filter],
        now: float,
        visible: Callable[[Event], bool] = visible_to_everyone,
    ) -> int:
        return sum(
            1 for event in self._servable(now, visible) if any(matches(f, event) for f in filters)
        )
