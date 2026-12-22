import re
from dataclasses import dataclass, field
from typing import Any

from ..nostr.event import HEX64, MAX_KIND, MAX_TIMESTAMP, is_utf8_encodable

TAG_KEY = re.compile(r"#[a-zA-Z]")
HEX_VALUE_TAG_KEYS = ("#e", "#p")


class FilterError(ValueError):
    pass


@dataclass(frozen=True)
class Filter:
    ids: frozenset[str] | None = None
    authors: frozenset[str] | None = None
    kinds: frozenset[int] | None = None
    tags: dict[str, frozenset[str]] = field(default_factory=dict)
    since: int | None = None
    until: int | None = None
    limit: int | None = None


def _integer(value: Any, name: str, maximum: int = MAX_TIMESTAMP) -> int:
    if not isinstance(value, int) or isinstance(value, bool) or not 0 <= value <= maximum:
        raise FilterError(f"invalid: {name} must be a non-negative integer")
    return value


def _strings(value: Any, name: str) -> frozenset[str]:
    if not isinstance(value, list) or not all(
        isinstance(v, str) and is_utf8_encodable(v) for v in value
    ):
        raise FilterError(f"invalid: {name} must be an array of strings")
    return frozenset(value)


def _hex_list(value: Any, name: str) -> frozenset[str]:
    values = _strings(value, name)
    if not all(HEX64.fullmatch(v) for v in values):
        raise FilterError(f"invalid: {name} must contain 64 lowercase hex characters")
    return values


def parse_filter(raw: Any) -> Filter:
    if not isinstance(raw, dict):
        raise FilterError("invalid: filter must be an object")
    fields: dict[str, Any] = {}
    tags: dict[str, frozenset[str]] = {}
    for key, value in raw.items():
        if key in ("ids", "authors"):
            fields[key] = _hex_list(value, key)
        elif key == "kinds":
            if not isinstance(value, list):
                raise FilterError("invalid: kinds must be an array")
            fields[key] = frozenset(_integer(v, "kind", MAX_KIND) for v in value)
        elif key in ("since", "until", "limit"):
            fields[key] = _integer(value, key)
        elif TAG_KEY.fullmatch(key):
            parse = _hex_list if key in HEX_VALUE_TAG_KEYS else _strings
            tags[key[1]] = parse(value, key)
        else:
            raise FilterError("unsupported: filter contains unknown elements")
    return Filter(tags=tags, **fields)


def matches(filter_: Filter, event: dict[str, Any]) -> bool:
    if filter_.ids is not None and event["id"] not in filter_.ids:
        return False
    if filter_.authors is not None and event["pubkey"] not in filter_.authors:
        return False
    if filter_.kinds is not None and event["kind"] not in filter_.kinds:
        return False
    if filter_.since is not None and event["created_at"] < filter_.since:
        return False
    if filter_.until is not None and event["created_at"] > filter_.until:
        return False
    return all(
        any(len(tag) >= 2 and tag[0] == name and tag[1] in values for tag in event["tags"])
        for name, values in filter_.tags.items()
    )
