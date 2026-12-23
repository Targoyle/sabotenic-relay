import hashlib
import random
from itertools import pairwise

import pytest

from ..nostr.negentropy import (
    END,
    INFINITY,
    SMALLEST_FRAME_SIZE_LIMIT,
    Bound,
    Fingerprint,
    IdList,
    Item,
    NegentropyClient,
    NegentropyError,
    NegentropyServer,
    Range,
    Reader,
    Skip,
    UnsupportedVersion,
    bound_between,
    decode_hex,
    decode_message,
    encode_message,
    encode_varint,
    fingerprint,
    merge_adjacent_skips,
    split,
)

MAX_ROUNDS = 20_000


def id_starting_with(*first_bytes):
    return bytes(first_bytes).ljust(32, b"\x00")


def random_items(rng, count, distinct_timestamps):
    return {Item(rng.randrange(distinct_timestamps), rng.randbytes(32)) for _ in range(count)}


def reconcile(client, server):
    message, sizes = client.initiate(), []
    for _ in range(MAX_ROUNDS):
        reply = server.respond(message)
        sizes += [len(message), len(reply)]
        message = client.reconcile(reply)
        if message is None:
            return sizes
    raise AssertionError("reconciliation did not finish")


@pytest.mark.parametrize(
    ("value", "encoded"),
    [
        (0, "00"),
        (1, "01"),
        (127, "7f"),
        (128, "8100"),
        (300, "822c"),
        (16384, "818000"),
        (INFINITY, "81ffffffffffffffff7f"),
    ],
)
def test_varint_is_base_128_with_most_significant_digit_first(value, encoded):
    assert encode_varint(value).hex() == encoded
    reader = Reader(bytes.fromhex(encoded))
    assert reader.read_varint() == value
    assert reader.at_end


@pytest.mark.parametrize(
    "encoded", ["", "80", "8001", "82808080808080808000", "80" * 11, "ff" * 11]
)
def test_bad_varint_is_rejected(encoded):
    with pytest.raises(NegentropyError):
        Reader(bytes.fromhex(encoded)).read_varint()


def test_fingerprint_hashes_little_endian_sum_and_count():
    def expected(total, count):
        return hashlib.sha256(bytes.fromhex(total) + bytes([count])).digest()[:16]

    one, two = id_starting_with(1), id_starting_with(2)
    assert fingerprint([]) == expected("00" * 32, 0)
    assert fingerprint([one, two]) == fingerprint([two, one]) == expected("03" + "00" * 31, 2)
    assert fingerprint([id_starting_with(0xFF), one]) == expected("0001" + "00" * 30, 2)
    assert fingerprint([b"\xff" * 32, two]) == expected("01" + "00" * 31, 2)


def test_message_encoding():
    ranges = [
        Range(Bound(100), Skip()),
        Range(Bound(100, b"\xab"), Fingerprint(b"\x11" * 16)),
        Range(Bound(300, b"\x01\x02"), IdList((b"\x22" * 32,))),
        Range(END, IdList(())),
    ]
    expected = (
        "61"
        + ("65" + "00" + "00")
        + ("01" + "01ab" + "01" + "11" * 16)
        + ("8149" + "020102" + "02" + "01" + "22" * 32)
        + ("00" + "00" + "02" + "00")
    )
    assert encode_message(ranges).hex() == expected
    assert decode_message(bytes.fromhex(expected)) == ranges


def test_missing_end_is_an_implicit_skip():
    assert decode_message(bytes.fromhex("61")) == [Range(END, Skip())]
    assert decode_message(bytes.fromhex("610b0000")) == [
        Range(Bound(10), Skip()),
        Range(END, Skip()),
    ]


@pytest.mark.parametrize(
    "encoded",
    [
        "",
        "6101",
        "610000",
        "61000003",
        "6100000100",
        "6100000201",
        "6100000281ffffffffffffffff7f",
        "610021" + "00" * 34,
        "6100000000000000",
        "610b01050001010400",
        "6181ffffffffffffffff7f0000" + "020000",
    ],
    ids=[
        "empty",
        "bound-without-prefix-length",
        "bound-without-mode",
        "unknown-mode",
        "short-fingerprint",
        "short-id-list",
        "huge-id-list",
        "long-prefix",
        "range-after-infinity",
        "descending-bound",
        "timestamp-overflow",
    ],
)
def test_malformed_message_is_rejected(encoded):
    with pytest.raises(NegentropyError):
        decode_message(bytes.fromhex(encoded))


@pytest.mark.parametrize("text", ["6", "zz", "61 00", "\ud800"])
def test_message_must_be_plain_hex(text):
    with pytest.raises(NegentropyError):
        decode_hex(text)


def test_bound_uses_shortest_separating_prefix():
    early = Item(1, id_starting_with(1, 2, 3))
    assert bound_between(early, Item(2, id_starting_with(9))) == Bound(2)
    assert bound_between(early, Item(1, id_starting_with(2))) == Bound(1, b"\x02")
    assert bound_between(early, Item(1, id_starting_with(1, 2, 4))) == Bound(1, b"\x01\x02\x04")


def test_items_are_sorted_by_timestamp_then_id():
    items = [Item(2, id_starting_with(0)), Item(1, id_starting_with(2)), Item(1, b"\x01" * 32)]
    client = NegentropyClient(items)
    assert client.items == [items[2], items[1], items[0]]


def test_infinity_is_not_a_timestamp():
    with pytest.raises(NegentropyError):
        Item(INFINITY, bytes(32))


def test_large_range_is_split_into_fingerprints_that_cover_it():
    items = sorted(random_items(random.Random(1), 1000, 3))
    ranges = split(items, Bound(7))
    assert len(ranges) == 16
    assert all(isinstance(range_.payload, Fingerprint) for range_ in ranges)
    positions = [range_.upper.position for range_ in ranges]
    assert positions == sorted(set(positions))
    assert ranges[-1].upper == Bound(7)
    assert split(items[:32], END) == [Range(END, IdList(tuple(item.id for item in items[:32])))]


def test_adjacent_skips_are_merged():
    other = Range(Bound(3), IdList(()))
    ranges = [Range(Bound(1), Skip()), Range(Bound(2), Skip()), other, Range(END, Skip())]
    assert merge_adjacent_skips(ranges) == ranges[1:]


def test_equal_sets_finish_in_one_round_trip():
    items = random_items(random.Random(2), 500, 50)
    client = NegentropyClient(items)
    assert NegentropyServer(items).respond(client.initiate()) == b"\x61"
    assert client.reconcile(b"\x61") is None
    assert client.have == client.need == set()


@pytest.mark.parametrize("distinct_timestamps", [1, 20, 10**9])
@pytest.mark.parametrize(
    ("shared", "only_client", "only_server"),
    [
        (0, 0, 0),
        (0, 0, 1),
        (0, 1, 0),
        (0, 0, 400),
        (0, 400, 0),
        (0, 300, 300),
        (300, 0, 0),
        (2000, 0, 3),
        (2000, 3, 0),
        (2000, 40, 40),
        (31, 1, 2),
    ],
)
@pytest.mark.parametrize(
    ("client_limit", "server_limit"),
    [
        (None, None),
        (SMALLEST_FRAME_SIZE_LIMIT, None),
        (None, SMALLEST_FRAME_SIZE_LIMIT),
        (SMALLEST_FRAME_SIZE_LIMIT, SMALLEST_FRAME_SIZE_LIMIT),
        (500, 1000),
    ],
)
def test_differences_are_found(
    distinct_timestamps, shared, only_client, only_server, client_limit, server_limit
):
    rng = random.Random(f"{distinct_timestamps}/{shared}/{only_client}/{only_server}")
    common, mine, theirs = (
        random_items(rng, count, distinct_timestamps)
        for count in (shared, only_client, only_server)
    )
    client = NegentropyClient(common | mine, client_limit)
    server = NegentropyServer(common | theirs, server_limit)
    sizes = reconcile(client, server)
    assert client.have == {item.id for item in mine}
    assert client.need == {item.id for item in theirs}
    assert max(sizes[::2]) <= (client_limit or INFINITY)
    assert max(sizes[1::2]) <= (server_limit or INFINITY)


def test_smallest_limit_holds_at_the_largest_encodable_bounds():
    rng = random.Random(3)
    shared_prefix = rng.randbytes(30)
    items = [Item(INFINITY - 1, shared_prefix + rng.randbytes(2)) for _ in range(300)]
    longest = max(len(bound_between(*pair).id_prefix) for pair in pairwise(sorted(items)))
    assert longest == 32
    mine, theirs = set(items[:200]), set(items[100:])
    client = NegentropyClient(mine, SMALLEST_FRAME_SIZE_LIMIT)
    sizes = reconcile(client, NegentropyServer(theirs, SMALLEST_FRAME_SIZE_LIMIT))
    assert max(sizes) <= SMALLEST_FRAME_SIZE_LIMIT
    assert client.have == {item.id for item in mine - theirs}
    assert client.need == {item.id for item in theirs - mine}


def test_too_small_frame_size_limit_is_refused():
    with pytest.raises(ValueError):
        NegentropyClient([], SMALLEST_FRAME_SIZE_LIMIT - 1)


def test_server_answers_unknown_version_with_its_highest_version():
    server = NegentropyServer([])
    assert server.respond(bytes.fromhex("62abcdef")) == b"\x61"
    for malformed in ("60", "00000200"):
        with pytest.raises(NegentropyError):
            server.respond(bytes.fromhex(malformed))


def test_client_reports_unsupported_version():
    with pytest.raises(UnsupportedVersion) as error:
        NegentropyClient([]).reconcile(b"\x62")
    assert error.value.version == 0x62
