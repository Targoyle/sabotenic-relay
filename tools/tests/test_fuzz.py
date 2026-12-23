import asyncio
import json
import struct
from collections import Counter
from random import Random

import pytest

from ..fuzz.__main__ import INDEX_BYTES, MUST_RETURN_TO_ZERO, left_over
from ..fuzz.corpus import (
    CROWD,
    Corpus,
    Pairs,
    Raw,
    dump,
    fit,
    make_crowd,
    mutate,
    mutate_text,
)
from ..fuzz.messages import _check_against_crowd, _check_events
from ..fuzz.relay import PROFILES
from ..fuzz.requests import check_response, request_of
from ..fuzz.sequences import NAMES, Obligations, Script
from ..fuzz.wire import (
    CLOSE,
    PING,
    TEXT,
    Finding,
    Peer,
    PeerClosed,
    check_close_code,
    frame,
    is_answer,
    parse_reply,
)


@pytest.fixture(scope="module")
def crowd():
    return make_crowd(40)


def _texts(seed: int, crowd) -> list[str]:
    random = Random(seed)
    corpus = Corpus(random, crowd)
    messages = [corpus.valid_message("challenge") for _ in range(60)]
    return [change(random, message) for message in messages for change in (mutate, _as_text)]


def _as_text(random: Random, message) -> str:
    return mutate_text(random, dump(message))


def test_same_seed_makes_same_identifiers_and_requests(crowd):
    def made(seed):
        random = Random(seed)
        names = [Corpus(random, crowd).identifier() for _ in range(5)]
        return names, [request_of(Random(seed + n))[:20] for n in range(5)]

    assert made(7) == made(7)
    assert made(7) != made(8)


def test_mutated_messages_are_mostly_changed_and_fit(crowd):
    texts = [fit(text) for text in _texts(3, crowd)]
    assert max(len(text.encode("utf-8", "surrogatepass")) for text in texts) <= 131_072
    broken = 0
    for text in texts:
        try:
            json.loads(text)
        except (ValueError, RecursionError):
            broken += 1
    assert 0 < broken < len(texts)


def test_dump_keeps_duplicate_keys_and_raw_tokens():
    value = ["REQ", Pairs((("limit", 1), ("limit", Raw("1e3")))), "\u2028"]
    assert dump(value) == '["REQ",{"limit":1,"limit":1e3},"\u2028"]'


@pytest.mark.parametrize(
    "payload",
    [
        b"not json",
        b"{}",
        b"[]",
        b'["UNKNOWN"]',
        b'["NOTICE","no prefix"]',
        b'["NOTICE","error: No such file (os error 2)"]',
        b'["CLOSED","a","error: cannot open /etc/relay"]',
        b'["OK","00",false,""]',
        b'["COUNT","a",{"count":NaN}]',
        b"\xff",
    ],
)
def test_reply_against_rules_is_a_finding(payload):
    with pytest.raises(Finding):
        parse_reply(payload)


@pytest.mark.parametrize(
    "message",
    [
        ["OK", "00", True, ""],
        ["OK", "00", False, "invalid: bad"],
        ["NOTICE", "invalid: message is not valid JSON"],
        ["EOSE", "a", ["finish"]],
    ],
)
def test_reply_within_rules_is_returned(message):
    assert parse_reply(json.dumps(message).encode()) == message


def test_response_must_match_its_length_and_known_status():
    request = b"GET / HTTP/1.1\r\n\r\n"
    good = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nab"
    check_response(request, good, may_be_empty=False)
    check_response(request, b"", may_be_empty=True)
    for bad in [b"", good + b"c", good.replace(b"200", b"500"), b"HTTP/1.1 200 OK\n\n"]:
        with pytest.raises(Finding):
            check_response(request, bad, may_be_empty=False)


def test_obligations_need_one_ok_per_event_and_the_witness_before_eose(crowd):
    script = Script(Random(1), Corpus(Random(1), crowd))
    script.events = Counter({"e1": 2})
    script.counts = {"c1"}
    witnesses = {name: crowd[0]["id"] for name in NAMES}
    left = Obligations(script, witnesses)
    for name in NAMES:
        left.note(["EOSE", name])
    assert left.unfinished == set(NAMES)
    for name in NAMES:
        left.note(["EVENT", name, crowd[0]])
        left.note(["EOSE", name])
    left.note(["COUNT", "c1", {"count": 1}])
    left.note(["OK", "e1", True, ""])
    assert not left.is_met()
    left.note(["OK", "e1", True, ""])
    assert left.is_met()
    left.note(["OK", "e1", True, ""])
    assert left.surplus == ["e1"]


def _peer(data: bytes, *, ends: bool = True) -> Peer:
    reader = asyncio.StreamReader()
    reader.feed_data(data)
    if ends:
        reader.feed_eof()
    return Peer(reader, None, 0.05)


def test_frames_without_mask_are_read_as_relay_frames():
    async def read():
        close = struct.pack(">H", 1002)
        long = json.dumps(["NOTICE", "error: " + "x" * 70_000]).encode()
        data = frame(TEXT, long, masked=False) + frame(CLOSE, close, masked=False)
        peer = _peer(data)
        return await peer.receive(), await peer.receive()

    (kind, notice), closed = asyncio.run(read())
    assert (kind, notice[0], len(notice[1])) == (TEXT, "NOTICE", 70_007)
    assert closed == (CLOSE, 1002)


@pytest.mark.parametrize(
    "data",
    [
        frame(TEXT, b"[]"),
        frame(PING, b"", reserved=4, masked=False),
        frame(TEXT, b"x" * 5, wide=2, masked=False),
    ],
    ids=["masked", "reserved-bit", "longer-length"],
)
def test_broken_relay_frames_are_findings(data):
    async def read():
        await _peer(data).receive()

    with pytest.raises(Finding):
        asyncio.run(read())


def test_results_over_the_crowd_must_be_complete_and_ordered(crowd):
    corpus = Corpus(Random(1), crowd)
    message = ["REQ", "a", {"authors": [CROWD.pubkey], "kinds": [1], "limit": 5}]
    notes = [event for event in crowd if event["kind"] == 1]
    notes.sort(key=lambda event: (-event["created_at"], event["id"]))
    replies = [["EVENT", "a", event] for event in notes[:5]]
    assert len(replies) == 5
    live = ["EVENT", "a", notes[0]]
    for check in (
        lambda received: _check_against_crowd(message, received, corpus),
        lambda received: _check_events(message, received),
    ):
        check([*replies, ["EOSE", "a"], live])
        with pytest.raises(Finding):
            check([*replies, live, ["EOSE", "a"]])
    with pytest.raises(Finding):
        _check_against_crowd(message, [*replies[1:], ["EOSE", "a"]], corpus)


def test_count_over_the_crowd_must_be_exact(crowd):
    corpus = Corpus(Random(1), crowd)
    message = ["COUNT", "a", {"authors": [CROWD.pubkey], "kinds": [1]}]
    right = sum(event["kind"] == 1 for event in crowd)
    _check_against_crowd(message, [["COUNT", "a", {"count": right}]], corpus)
    with pytest.raises(Finding):
        _check_against_crowd(message, [["COUNT", "a", {"count": right + 1}]], corpus)


@pytest.mark.parametrize(
    ("message", "expected"),
    [
        (["EOSE", "a"], True),
        (["EVENT", "a", {}], False),
        (["NEG-ERR", "a", "closed: unknown subscription"], True),
        (["NEG-ERR", "a", "closed: you took too long to respond!"], False),
    ],
)
def test_sync_timeouts_are_not_answers(message, expected):
    assert is_answer(message) == expected


def test_only_a_clean_end_without_close_frame_is_a_finding():
    assert isinstance(PeerClosed("EOF").without_close_frame(1000), Finding)
    assert isinstance(PeerClosed("ConnectionResetError").without_close_frame(1000), PeerClosed)
    check_close_code(1002, 1002)
    with pytest.raises(PeerClosed):
        check_close_code(1008, 1002)
    with pytest.raises(Finding):
        check_close_code(1000, 1002)


def test_only_gauges_must_return_to_zero():
    shared = 'memory_bytes{use="subscriptions_and_queries"}'
    names = [name for name in MUST_RETURN_TO_ZERO if name != "memory_of_queries"]
    idle = {**dict.fromkeys(names, 0.0), INDEX_BYTES: 2500.0, shared: 2500.0}
    assert left_over({**idle, "connections_opened_total": 9.0}, workers=2) == {}
    assert left_over({**idle, "syncs_open": 1.0}, workers=2) == {"syncs_open": 1.0}
    assert left_over({**idle, shared: 2600.0}, workers=2) == {"memory_of_queries": 100.0}
    assert left_over(idle, workers=1) == {INDEX_BYTES: 2500.0}


def test_profiles_cover_the_defaults_and_every_nip():
    assert set(PROFILES) == {"default", "everything", "tight"}
    assert PROFILES["default"].limits == ""
