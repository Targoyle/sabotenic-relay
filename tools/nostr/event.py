import hashlib
import json
import re
import secrets
import time
from collections.abc import Iterable
from dataclasses import dataclass, field
from typing import Any

from . import schnorr

FIELDS = ("id", "pubkey", "created_at", "kind", "tags", "content", "sig")
HEX64 = re.compile(r"[0-9a-f]{64}")
HEX128 = re.compile(r"[0-9a-f]{128}")
MAX_KIND = 65535
MAX_TIMESTAMP = 2**64 - 1

_ESCAPES_REQUIRED_BY_NIP01 = str.maketrans(
    {
        "\n": "\\n",
        '"': '\\"',
        "\\": "\\\\",
        "\r": "\\r",
        "\t": "\\t",
        "\b": "\\b",
        "\f": "\\f",
    }
)
_ESCAPES_OF_COMMON_JSON_WRITERS = {
    code: f"\\u{code:04x}" for code in range(0x20)
} | _ESCAPES_REQUIRED_BY_NIP01


def serialize(
    pubkey: str,
    created_at: int,
    kind: int,
    tags: list[list[str]],
    content: str,
    *,
    escape_other_controls: bool = False,
) -> bytes:
    escapes = (
        _ESCAPES_OF_COMMON_JSON_WRITERS if escape_other_controls else _ESCAPES_REQUIRED_BY_NIP01
    )

    def quote(text: str) -> str:
        return f'"{text.translate(escapes)}"'

    tags_json = ",".join("[" + ",".join(quote(value) for value in tag) + "]" for tag in tags)
    text = f"[0,{quote(pubkey)},{created_at:d},{kind:d},[{tags_json}],{quote(content)}]"
    return text.encode("utf-8")


def compute_id(event: dict[str, Any], *, escape_other_controls: bool = False) -> str:
    data = serialize(
        event["pubkey"],
        event["created_at"],
        event["kind"],
        event["tags"],
        event["content"],
        escape_other_controls=escape_other_controls,
    )
    return hashlib.sha256(data).hexdigest()


@dataclass(frozen=True)
class Key:
    secret: bytes = field(repr=False)
    pubkey: str

    @classmethod
    def from_secret(cls, secret: bytes) -> "Key":
        return cls(secret, schnorr.public_key(secret).hex())

    @classmethod
    def random(cls) -> "Key":
        return cls.from_secret(secrets.token_bytes(32))

    @classmethod
    def from_label(cls, label: str) -> "Key":
        return cls.from_secret(hashlib.sha256(label.encode("utf-8")).digest())


def sign_fields_unchecked(fields: dict[str, Any], key: Key) -> dict[str, Any]:
    event = {"pubkey": key.pubkey, **fields}
    return sign_with_id(compute_id(event), event, key)


def sign_with_id(event_id: str, event: dict[str, Any], key: Key) -> dict[str, Any]:
    signature = schnorr.sign(bytes.fromhex(event_id), key.secret)
    return {"id": event_id, **event, "sig": signature.hex()}


def make_event(
    key: Key,
    kind: int = 1,
    content: str = "",
    tags: Iterable[Iterable[str]] = (),
    created_at: int | None = None,
) -> dict[str, Any]:
    fields = {
        "created_at": int(time.time()) if created_at is None else created_at,
        "kind": kind,
        "tags": [list(tag) for tag in tags],
        "content": content,
    }
    return sign_fields_unchecked(fields, key)


def verify_signature_over_id(event: dict[str, Any]) -> bool:
    return schnorr.verify(
        bytes.fromhex(event["id"]),
        bytes.fromhex(event["pubkey"]),
        bytes.fromhex(event["sig"]),
    )


def is_utf8_encodable(text: str) -> bool:
    try:
        text.encode("utf-8")
    except UnicodeEncodeError:
        return False
    return True


def _is_int(value: Any, maximum: int) -> bool:
    return isinstance(value, int) and not isinstance(value, bool) and 0 <= value <= maximum


def _is_hex(value: Any, pattern: re.Pattern[str]) -> bool:
    return isinstance(value, str) and pattern.fullmatch(value) is not None


def structure_error(event: Any) -> str | None:
    if not isinstance(event, dict):
        return "event must be an object"
    if not all(name in event for name in FIELDS):
        return "missing field"
    if not _is_hex(event["id"], HEX64):
        return "id must be 64 lowercase hex characters"
    if not _is_hex(event["pubkey"], HEX64):
        return "pubkey must be 64 lowercase hex characters"
    if not _is_hex(event["sig"], HEX128):
        return "sig must be 128 lowercase hex characters"
    if not _is_int(event["created_at"], MAX_TIMESTAMP):
        return "created_at must be a unix timestamp"
    if not _is_int(event["kind"], MAX_KIND):
        return "kind must be an integer between 0 and 65535"
    tags = event["tags"]
    if not isinstance(tags, list) or not all(isinstance(tag, list) for tag in tags):
        return "tags must be an array of arrays"
    if not all(tags):
        return "tags must have at least one element"
    if not all(
        isinstance(value, str) and is_utf8_encodable(value) for tag in tags for value in tag
    ):
        return "tag values must be strings"
    if not isinstance(event["content"], str) or not is_utf8_encodable(event["content"]):
        return "content must be a string"
    return None


def to_json(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"))
