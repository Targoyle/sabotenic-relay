import hashlib
import json

import pytest

from ..nostr.event import (
    Key,
    compute_id,
    make_event,
    serialize,
    structure_error,
    verify_signature_over_id,
)

GENERATOR_X_AS_PUBKEY = "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798"


def test_serialization_of_minimal_event():
    expected = f'[0,"{GENERATOR_X_AS_PUBKEY}",0,1,[],""]'.encode()
    assert serialize(GENERATOR_X_AS_PUBKEY, 0, 1, [], "") == expected
    event = {"pubkey": GENERATOR_X_AS_PUBKEY, "created_at": 0, "kind": 1, "tags": [], "content": ""}
    assert compute_id(event) == "1d60156c7d5c3d752ed401ba085300ea90869712b4acc88edff9601de4c0b15c"


def test_serialization_of_nip01_tag_example():
    tags = [
        [
            "e",
            "5c83da77af1dec6d7289834998ad7aafbd9e2191396d75ec3cc27f5a77226f36",
            "wss://nostr.example.com",
        ],
        ["p", "f7234bd4c1394dda46d09f35bd384dd30cc552ad5541990f98844fb06676e9ca"],
        ["alt", "reply"],
    ]
    expected = (
        f'[0,"{GENERATOR_X_AS_PUBKEY}",1700000000,1,[["e",'
        '"5c83da77af1dec6d7289834998ad7aafbd9e2191396d75ec3cc27f5a77226f36",'
        '"wss://nostr.example.com"],["p",'
        '"f7234bd4c1394dda46d09f35bd384dd30cc552ad5541990f98844fb06676e9ca"],'
        '["alt","reply"]],"hi"]'
    )
    assert serialize(GENERATOR_X_AS_PUBKEY, 1700000000, 1, tags, "hi") == expected.encode()


def test_seven_characters_are_escaped():
    got = serialize(GENERATOR_X_AS_PUBKEY, 1, 1, [], '\n"\\\r\t\b\f')
    assert got.endswith(rb',"\n\"\\\r\t\b\f"]')


def test_other_characters_are_verbatim():
    content = "\x00\x01\x0b\x1f\x7f/<>é日🌵\u2028"
    got = serialize(GENERATOR_X_AS_PUBKEY, 1, 1, [], content)
    assert got.endswith(b',"' + content.encode() + b'"]')


def test_escaped_form_matches_json_library():
    content = '\x00\x01\x08\x0b\x0c\x1f\x7f\n"\\\r\té🌵'
    tags = [["t", content]]
    expected = json.dumps(
        [0, GENERATOR_X_AS_PUBKEY, 1, 1, tags, content],
        separators=(",", ":"),
        ensure_ascii=False,
    )
    got = serialize(GENERATOR_X_AS_PUBKEY, 1, 1, tags, content, escape_other_controls=True)
    assert got == expected.encode()


def test_matches_json_library_without_control_characters():
    tags = [["t", 'a"b\\c\n'], [], ["x", "日本語", ""]]
    content = 'line1\nline2\t"quoted" 🌵 \u2029'
    expected = json.dumps(
        [0, GENERATOR_X_AS_PUBKEY, 1700000000, 30023, tags, content],
        separators=(",", ":"),
        ensure_ascii=False,
    )
    assert serialize(GENERATOR_X_AS_PUBKEY, 1700000000, 30023, tags, content) == expected.encode()


def test_made_event_is_consistent():
    key = Key.from_label("sabotenic-test-key-1")
    event = make_event(key, kind=7, content="+", tags=[("e", "0" * 64)], created_at=1700000000)
    assert structure_error(event) is None
    assert (
        event["id"]
        == hashlib.sha256(serialize(key.pubkey, 1700000000, 7, [["e", "0" * 64]], "+")).hexdigest()
    )
    assert verify_signature_over_id(event)


def test_labelled_key_is_stable_and_hides_secret():
    first = Key.from_label("sabotenic-test-key-1")
    assert first == Key.from_label("sabotenic-test-key-1")
    assert first != Key.from_label("sabotenic-test-key-2")
    assert first.secret.hex() not in repr(first)


@pytest.mark.parametrize(
    "change",
    [
        {"id": "A" * 64},
        {"pubkey": "0" * 63},
        {"sig": "0" * 127},
        {"created_at": -1},
        {"created_at": True},
        {"created_at": 1.0},
        {"created_at": 2**64},
        {"kind": 65536},
        {"kind": "1"},
        {"tags": "e"},
        {"tags": ["e"]},
        {"tags": [[1]]},
        {"tags": [[]]},
        {"tags": [["t", "x"], []]},
        {"tags": [["t", "\ud800"]]},
        {"content": None},
        {"content": "\ud800"},
    ],
    ids=lambda change: f"{next(iter(change))}={next(iter(change.values()))!r:.20}",
)
def test_structure_errors(change):
    event = make_event(Key.from_label("sabotenic-test-key-1"))
    assert structure_error({**event, **change}) is not None


def test_structure_error_for_missing_field_and_non_object():
    event = make_event(Key.from_label("sabotenic-test-key-1"))
    del event["sig"]
    assert structure_error(event) == "missing field"
    assert structure_error([]) is not None
