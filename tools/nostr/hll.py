import hashlib
import math
from collections.abc import Iterable
from typing import Any

from .event import HEX64

REGISTER_COUNT = 256
PUBKEY_BITS = 256
ADDRESS_PUBKEY_POSITION = 1
OFFSET_CHARACTER = 32
OFFSET_BASE = 8
ALPHA = 0.7213 / (1 + 1.079 / REGISTER_COUNT)


class HllError(ValueError):
    pass


def decode_hll(text: str) -> bytes:
    try:
        registers = bytes.fromhex(text)
    except ValueError:
        raise HllError("hll must be hex") from None
    if len(text) != 2 * REGISTER_COUNT or len(registers) != REGISTER_COUNT:
        raise HllError(f"hll must be {2 * REGISTER_COUNT} hex characters")
    return registers


def merge(*sketches: bytes) -> bytes:
    return bytes(map(max, zip(bytes(REGISTER_COUNT), *sketches, strict=True)))


def estimate(registers: bytes) -> float:
    raw = ALPHA * REGISTER_COUNT**2 / sum(2.0**-value for value in registers)
    empty = registers.count(0)
    if raw <= 2.5 * REGISTER_COUNT and empty:
        return REGISTER_COUNT * math.log(REGISTER_COUNT / empty)
    return raw


def _hex_of_tag_value(value: str) -> str:
    if HEX64.fullmatch(value):
        return value
    parts = value.split(":", 2)
    if len(parts) == 3 and parts[0].isdecimal() and HEX64.fullmatch(parts[ADDRESS_PUBKEY_POSITION]):
        return parts[ADDRESS_PUBKEY_POSITION]
    return hashlib.sha256(value.encode("utf-8")).hexdigest()


def offset_of_filter(filter_: dict[str, Any]) -> int:
    for name, values in filter_.items():
        if name.startswith("#") and values:
            return int(_hex_of_tag_value(values[0])[OFFSET_CHARACTER], 16) + OFFSET_BASE
    raise HllError("filter has no tag condition")


def sketch_of(pubkeys: Iterable[str], offset: int) -> bytes:
    registers = bytearray(REGISTER_COUNT)
    for pubkey in map(bytes.fromhex, pubkeys):
        rest = pubkey[offset + 1 :]
        leading_zeros = 8 * len(rest) - int.from_bytes(rest).bit_length()
        index = pubkey[offset]
        registers[index] = max(registers[index], leading_zeros + 1)
    return bytes(registers)
