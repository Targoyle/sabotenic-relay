import hashlib
from bisect import bisect_left
from collections.abc import Iterable, Sequence
from dataclasses import dataclass, field
from enum import IntEnum
from itertools import pairwise
from typing import Any

PROTOCOL_VERSION = 0x61
INFINITY = 2**64 - 1
ID_SIZE = 32
FINGERPRINT_SIZE = 16
MAX_VARINT_DIGITS = 10

BUCKETS_PER_SPLIT = 16
MAX_IDS_WITHOUT_SPLIT = 32


class Mode(IntEnum):
    SKIP = 0
    FINGERPRINT = 1
    ID_LIST = 2


class NegentropyError(ValueError):
    pass


class UnsupportedVersion(NegentropyError):
    def __init__(self, version: int):
        super().__init__(f"unsupported protocol version 0x{version:02x}")
        self.version = version


@dataclass(frozen=True, order=True)
class Item:
    timestamp: int
    id: bytes

    def __post_init__(self) -> None:
        if not 0 <= self.timestamp < INFINITY:
            raise NegentropyError("timestamp is out of range")
        if len(self.id) != ID_SIZE:
            raise NegentropyError("id must be 32 bytes")


@dataclass(frozen=True)
class Bound:
    timestamp: int
    id_prefix: bytes = b""

    @property
    def position(self) -> tuple[int, bytes]:
        return self.timestamp, self.id_prefix.ljust(ID_SIZE, b"\x00")


START = Bound(0)
END = Bound(INFINITY)


@dataclass(frozen=True)
class Skip:
    pass


@dataclass(frozen=True)
class Fingerprint:
    digest: bytes


@dataclass(frozen=True)
class IdList:
    ids: tuple[bytes, ...]


@dataclass(frozen=True)
class Range:
    upper: Bound
    payload: Skip | Fingerprint | IdList


def item_of(event: dict[str, Any]) -> Item:
    return Item(event["created_at"], bytes.fromhex(event["id"]))


def decode_hex(text: str) -> bytes:
    try:
        data = bytes.fromhex(text)
    except ValueError:
        raise NegentropyError("message is not hex") from None
    if len(text) != 2 * len(data):
        raise NegentropyError("message is not hex")
    return data


def encode_varint(value: int) -> bytes:
    digits = [value & 0x7F]
    while value := value >> 7:
        digits.append(value & 0x7F | 0x80)
    return bytes(reversed(digits))


class Reader:
    def __init__(self, data: bytes) -> None:
        self._data = data
        self._offset = 0

    @property
    def at_end(self) -> bool:
        return self._offset == len(self._data)

    def read_bytes(self, count: int) -> bytes:
        if count > len(self._data) - self._offset:
            raise NegentropyError("message ends too early")
        start, self._offset = self._offset, self._offset + count
        return self._data[start : self._offset]

    def read_varint(self) -> int:
        value = 0
        for position in range(MAX_VARINT_DIGITS):
            (digit,) = self.read_bytes(1)
            if position == 0 and digit == 0x80:
                raise NegentropyError("varint has a leading zero digit")
            value = value << 7 | digit & 0x7F
            if digit < 0x80:
                if value > INFINITY:
                    raise NegentropyError("varint does not fit in 64 bits")
                return value
        raise NegentropyError("varint is too long")


def fingerprint(ids: Iterable[bytes]) -> bytes:
    total = count = 0
    for id_ in ids:
        total += int.from_bytes(id_, "little")
        count += 1
    total_bytes = (total % 2 ** (8 * ID_SIZE)).to_bytes(ID_SIZE, "little")
    return hashlib.sha256(total_bytes + encode_varint(count)).digest()[:FINGERPRINT_SIZE]


@dataclass
class MessageWriter:
    data: bytearray = field(default_factory=lambda: bytearray([PROTOCOL_VERSION]))
    previous_timestamp: int = 0

    def encode(self, *ranges: Range) -> bytes:
        previous = self.previous_timestamp
        encoded = bytearray()
        for range_ in ranges:
            timestamp = range_.upper.timestamp
            if timestamp == INFINITY:
                encoded += encode_varint(0)
            else:
                encoded += encode_varint(1 + timestamp - previous)
                previous = timestamp
            encoded += encode_varint(len(range_.upper.id_prefix)) + range_.upper.id_prefix
            match range_.payload:
                case Skip():
                    encoded += encode_varint(Mode.SKIP)
                case Fingerprint(digest):
                    encoded += encode_varint(Mode.FINGERPRINT) + digest
                case IdList(ids):
                    encoded += encode_varint(Mode.ID_LIST) + encode_varint(len(ids))
                    encoded += b"".join(ids)
        return bytes(encoded)

    def write(self, *ranges: Range) -> None:
        self.data += self.encode(*ranges)
        if ranges:
            self.previous_timestamp = ranges[-1].upper.timestamp


def encode_message(ranges: Iterable[Range]) -> bytes:
    writer = MessageWriter()
    writer.write(*ranges)
    return bytes(writer.data)


def _read_bound(reader: Reader, previous: Bound) -> Bound:
    if previous.timestamp == INFINITY:
        raise NegentropyError("range follows the infinity bound")
    encoded_timestamp = reader.read_varint()
    timestamp = previous.timestamp + encoded_timestamp - 1 if encoded_timestamp else INFINITY
    if encoded_timestamp and timestamp >= INFINITY:
        raise NegentropyError("timestamp is out of range")
    prefix_size = reader.read_varint()
    if prefix_size > ID_SIZE:
        raise NegentropyError("id prefix is longer than 32 bytes")
    bound = Bound(timestamp, reader.read_bytes(prefix_size))
    if bound.position < previous.position:
        raise NegentropyError("bounds are not in ascending order")
    return bound


def _read_payload(reader: Reader) -> Skip | Fingerprint | IdList:
    match reader.read_varint():
        case Mode.SKIP:
            return Skip()
        case Mode.FINGERPRINT:
            return Fingerprint(reader.read_bytes(FINGERPRINT_SIZE))
        case Mode.ID_LIST:
            count = reader.read_varint()
            ids = reader.read_bytes(count * ID_SIZE)
            return IdList(tuple(ids[at : at + ID_SIZE] for at in range(0, len(ids), ID_SIZE)))
        case mode:
            raise NegentropyError(f"unknown mode {mode}")


def decode_message(data: bytes) -> list[Range]:
    reader = Reader(data)
    (version,) = reader.read_bytes(1)
    if version != PROTOCOL_VERSION:
        raise UnsupportedVersion(version)
    ranges: list[Range] = []
    previous = START
    while not reader.at_end:
        previous = _read_bound(reader, previous)
        ranges.append(Range(previous, _read_payload(reader)))
    if previous.timestamp != INFINITY:
        ranges.append(Range(END, Skip()))
    return ranges


def bound_between(before: Item, after: Item) -> Bound:
    if before.timestamp != after.timestamp:
        return Bound(after.timestamp)
    common = next(at for at in range(ID_SIZE) if before.id[at] != after.id[at])
    return Bound(after.timestamp, after.id[: common + 1])


def _ids(items: Iterable[Item]) -> tuple[bytes, ...]:
    return tuple(item.id for item in items)


def split(items: Sequence[Item], upper: Bound) -> list[Range]:
    if len(items) <= MAX_IDS_WITHOUT_SPLIT:
        return [Range(upper, IdList(_ids(items)))]
    edges = [len(items) * bucket // BUCKETS_PER_SPLIT for bucket in range(BUCKETS_PER_SPLIT + 1)]
    return [
        Range(
            upper if end == len(items) else bound_between(items[end - 1], items[end]),
            Fingerprint(fingerprint(_ids(items[start:end]))),
        )
        for start, end in pairwise(edges)
    ]


def merge_adjacent_skips(ranges: Iterable[Range]) -> list[Range]:
    merged: list[Range] = []
    for range_ in ranges:
        if merged and merged[-1].payload == range_.payload == Skip():
            merged.pop()
        merged.append(range_)
    return merged


VERSION_SIZE = 1
MAX_BOUND_SIZE = MAX_VARINT_DIGITS + 1 + ID_SIZE
MODE_SIZE = 1
END_BOUND_SIZE = 2
FINAL_FINGERPRINT_SIZE = END_BOUND_SIZE + MODE_SIZE + FINGERPRINT_SIZE
SINGLE_ID_LIST_SIZE = MAX_BOUND_SIZE + MODE_SIZE + 1 + ID_SIZE
SMALLEST_FRAME_SIZE_LIMIT = (
    VERSION_SIZE + MAX_BOUND_SIZE + MODE_SIZE + SINGLE_ID_LIST_SIZE + FINAL_FINGERPRINT_SIZE
)


class Reconciler:
    def __init__(self, items: Iterable[Item], frame_size_limit: int | None = None) -> None:
        if frame_size_limit is not None and frame_size_limit < SMALLEST_FRAME_SIZE_LIMIT:
            raise ValueError(f"frame size limit must be at least {SMALLEST_FRAME_SIZE_LIMIT}")
        self.items = sorted(set(items))
        self.frame_size_limit = frame_size_limit

    def _between(self, lower: Bound, upper: Bound) -> list[Item]:
        def index(bound: Bound) -> int:
            return bisect_left(
                self.items, bound.position, key=lambda item: (item.timestamp, item.id)
            )

        return self.items[index(lower) : index(upper)]

    def _answer(self, message: bytes) -> list[Range]:
        answers: list[Range] = []
        lower = START
        for range_ in decode_message(message):
            items = self._between(lower, range_.upper)
            match range_.payload:
                case Fingerprint(digest) if digest != fingerprint(_ids(items)):
                    answers += split(items, range_.upper)
                case IdList(ids):
                    answers += self._answer_id_list(items, set(ids), range_.upper)
                case _:
                    answers.append(Range(range_.upper, Skip()))
            lower = range_.upper
        return answers

    def _answer_id_list(
        self, items: list[Item], other_ids: set[bytes], upper: Bound
    ) -> list[Range]:
        raise NotImplementedError

    def _frame(self, ranges: Iterable[Range]) -> bytes:
        merged = merge_adjacent_skips(ranges)
        if merged and merged[-1].payload == Skip():
            merged.pop()
        if self.frame_size_limit is None:
            return encode_message(merged)
        return self._limited_frame(merged, self.frame_size_limit - FINAL_FINGERPRINT_SIZE)

    def _limited_frame(self, ranges: list[Range], limit: int) -> bytes:
        writer = MessageWriter()
        lower = START
        for range_ in ranges:
            if len(writer.data) + len(writer.encode(range_)) > limit:
                shortened = self._shortened_id_list(writer, lower, range_, limit)
                if shortened is not None:
                    writer.write(shortened)
                    lower = shortened.upper
                rest = self._between(lower, END)
                writer.write(Range(END, Fingerprint(fingerprint(_ids(rest)))))
                break
            writer.write(range_)
            lower = range_.upper
        return bytes(writer.data)

    def _shortened_id_list(
        self, writer: MessageWriter, lower: Bound, range_: Range, limit: int
    ) -> Range | None:
        if not isinstance(range_.payload, IdList):
            return None
        items = self._between(lower, range_.upper)
        most_that_could_fit = min(len(items) - 1, (limit - len(writer.data)) // ID_SIZE)
        for count in range(most_that_could_fit, 0, -1):
            upper = bound_between(items[count - 1], items[count])
            shortened = Range(upper, IdList(_ids(items[:count])))
            if len(writer.data) + len(writer.encode(shortened)) <= limit:
                return shortened
        return None


class NegentropyServer(Reconciler):
    def respond(self, message: bytes) -> bytes:
        try:
            return self._frame(self._answer(message))
        except UnsupportedVersion as error:
            if error.version < PROTOCOL_VERSION:
                raise
            return bytes([PROTOCOL_VERSION])

    def _answer_id_list(
        self, items: list[Item], other_ids: set[bytes], upper: Bound
    ) -> list[Range]:
        ids = _ids(items)
        return [Range(upper, Skip() if set(ids) == other_ids else IdList(ids))]


class NegentropyClient(Reconciler):
    def __init__(self, items: Iterable[Item], frame_size_limit: int | None = None) -> None:
        super().__init__(items, frame_size_limit)
        self.have: set[bytes] = set()
        self.need: set[bytes] = set()

    def initiate(self) -> bytes:
        return self._frame(split(self.items, END))

    def reconcile(self, message: bytes) -> bytes | None:
        answer = self._frame(self._answer(message))
        return None if answer == bytes([PROTOCOL_VERSION]) else answer

    def _answer_id_list(
        self, items: list[Item], other_ids: set[bytes], upper: Bound
    ) -> list[Range]:
        ids = set(_ids(items))
        self.have |= ids - other_ids
        self.need |= other_ids - ids
        return [Range(upper, Skip())]
