import hashlib
import random

import pytest

from ..nostr.hll import HllError, decode_hll, estimate, merge, offset_of_filter, sketch_of

FOLLOWER_COUNT_IN_NIP45_EXAMPLE = 16578
FOLLOWER_HLL_IN_NIP45_EXAMPLE = (
    "0607070505060806050508060707070706090d080b0605090607070b07090606"
    "060b0705070709050807080805080407060906080707080507070805060509040a0b"
    "06060704060405070706080607050907070b08060808080b080607090a0606080506"
    "0604070908050607060805050d05060906090809080807050e070507050706090706"
    "0606070708080b0807070708080706060609080705060604060409070a0808050a05"
    "06050b0810060a0908070709080b0a07050806060508060607080606080707050806"
    "080c0a0707070a080808050608080f070506070706070a0908090c08070808080609"
    "0508060606090906060d07050708080405070708"
)
RELATIVE_STANDARD_ERROR = 1.04 / 16
HEX_WITH_7_AT_32 = "0" * 32 + "7" + "f" * 31


def random_pubkeys(seed, count):
    rng = random.Random(seed)
    return [rng.randbytes(32).hex() for _ in range(count)]


def test_nip45_example_estimate_is_near_its_count():
    registers = decode_hll(FOLLOWER_HLL_IN_NIP45_EXAMPLE)
    assert registers[:4] == bytes([6, 7, 7, 5])
    count = FOLLOWER_COUNT_IN_NIP45_EXAMPLE
    assert estimate(registers) == pytest.approx(count, rel=3 * RELATIVE_STANDARD_ERROR)


@pytest.mark.parametrize("text", ["", "00" * 255, "00" * 257, "zz" * 256, "00 " * 256])
def test_bad_hll_is_rejected(text):
    with pytest.raises(HllError):
        decode_hll(text)


@pytest.mark.parametrize("count", [0, 1, 30, 1000, 50_000])
def test_estimate_is_close_to_the_number_of_pubkeys(count):
    got = estimate(sketch_of(random_pubkeys(count, count), 11))
    assert got == pytest.approx(count, rel=3 * RELATIVE_STANDARD_ERROR)


def test_merge_equals_the_sketch_of_the_union():
    pubkeys = random_pubkeys("union", 3000)
    parts = [sketch_of(part, 8) for part in (pubkeys[:2000], pubkeys[1000:], [])]
    assert merge(*parts) == sketch_of(pubkeys, 8)
    assert merge() == bytes(256)


def test_register_holds_leading_zeros_after_the_index_byte_plus_one():
    def registers(pubkey, offset):
        return {i: v for i, v in enumerate(sketch_of([pubkey.hex()], offset)) if v}

    pubkey = bytearray(b"\xff" * 32)
    pubkey[10:14] = b"\x2a\x00\x00\x10"
    assert registers(pubkey, 10) == {0x2A: 8 + 8 + 3 + 1}
    assert registers(pubkey, 9) == {0xFF: 2 + 1}
    assert registers(pubkey, 14) == {0xFF: 1}
    assert registers(bytes(32), 23) == {0: 8 * 8 + 1}
    assert registers(bytes(32), 8) == {0: 8 * 23 + 1}


@pytest.mark.parametrize(
    ("filter_", "expected"),
    [
        ({"kinds": [3], "#p": [HEX_WITH_7_AT_32]}, 7 + 8),
        ({"#a": [f"30023:{HEX_WITH_7_AT_32}:some:thing"]}, 7 + 8),
        ({"#e": ["f" * 64, HEX_WITH_7_AT_32], "#p": [HEX_WITH_7_AT_32]}, 15 + 8),
        ({"#t": ["cactus"]}, int(hashlib.sha256(b"cactus").hexdigest()[32], 16) + 8),
    ],
)
def test_offset_comes_from_the_first_tag_value(filter_, expected):
    assert offset_of_filter(filter_) == expected


@pytest.mark.parametrize("filter_", [{}, {"kinds": [1]}, {"#e": []}])
def test_offset_needs_a_tag_condition(filter_):
    with pytest.raises(HllError):
        offset_of_filter(filter_)
