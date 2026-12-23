import pytest

from ..nostr.event import Key, make_event
from ..nostr.nip43 import (
    KIND_MEMBER_ADDED,
    KIND_MEMBER_LIST,
    KIND_MEMBER_REMOVED,
    KIND_ROLE,
    NotFromTheRelay,
    Role,
    changed_member,
    check_is_from_relay,
    is_already_done,
    make_join_request,
    make_leave_request,
    members_of,
    relay_pubkey,
    role_of,
)

RELAY = Key.from_label("relay")
ALICE = Key.from_label("alice")
BOB = Key.from_label("bob")
INFO = {"self": RELAY.pubkey, "pubkey": ALICE.pubkey}


def test_requests_have_the_tags_of_the_specification():
    join = make_join_request(ALICE, "invite-code", 1)
    assert (join["kind"], join["tags"]) == (28934, [["-"], ["claim", "invite-code"]])
    leave = make_leave_request(ALICE, 1)
    assert (leave["kind"], leave["tags"]) == (28936, [["-"]])
    assert {join["created_at"], leave["created_at"]} == {1}


def test_relay_key_is_read_from_self_and_not_from_the_contact_key():
    assert relay_pubkey(INFO) == RELAY.pubkey
    for info in ({}, {"pubkey": ALICE.pubkey}, {"self": None}, {"self": "abc"}):
        assert relay_pubkey(info) is None


def test_only_protected_events_signed_by_the_relay_are_trusted():
    event = make_event(RELAY, kind=KIND_MEMBER_LIST, tags=[["-"]])
    check_is_from_relay(event, INFO)
    untrusted = [
        make_event(ALICE, kind=KIND_MEMBER_LIST, tags=[["-"]]),
        make_event(RELAY, kind=KIND_MEMBER_LIST),
        {**event, "pubkey": ALICE.pubkey},
        {**event, "tags": [["-"], ["member", ALICE.pubkey]]},
        {**event, "sig": "0" * 128},
        {"id": event["id"]},
    ]
    for other in untrusted:
        with pytest.raises(NotFromTheRelay):
            check_is_from_relay(other, INFO)
    with pytest.raises(NotFromTheRelay):
        check_is_from_relay(event, {"pubkey": RELAY.pubkey})


def test_member_list_is_read_with_roles():
    tags = [
        ["-"],
        ["member", ALICE.pubkey],
        ["member", BOB.pubkey, "28b7e50f", "other"],
        ["member"],
        ["member", "not a key"],
        ["p", RELAY.pubkey],
    ]
    event = make_event(RELAY, kind=KIND_MEMBER_LIST, tags=tags)
    assert members_of(event) == {ALICE.pubkey: [], BOB.pubkey: ["28b7e50f", "other"]}
    with pytest.raises(ValueError):
        members_of(make_event(RELAY, kind=KIND_ROLE, tags=tags))


@pytest.mark.parametrize(
    "tags,expected",
    [
        (
            [
                ["d", "28b7e50f"],
                ["label", "king"],
                ["description", "ruler of the relay"],
                ["color", "37"],
                ["order", "1"],
            ],
            Role("28b7e50f", "king", "ruler of the relay", 37, 1),
        ),
        ([["d", "a"]], Role("a")),
        ([["d", "a"], ["d", "b"], ["color", "361"], ["order", "first"]], Role("a")),
        ([["d", "a"], ["color", "red"], ["order", "-1"]], Role("a", order=-1)),
    ],
)
def test_role_is_read_from_its_tags(tags, expected):
    assert role_of(make_event(RELAY, kind=KIND_ROLE, tags=[["-"], *tags])) == expected


def test_member_is_read_from_changes():
    for kind in (KIND_MEMBER_ADDED, KIND_MEMBER_REMOVED):
        event = make_event(RELAY, kind=kind, tags=[["-"], ["p", ALICE.pubkey]])
        assert changed_member(event) == ALICE.pubkey
        assert changed_member(make_event(RELAY, kind=kind, tags=[["-"]])) is None


def test_reply_to_a_repeated_request_is_recognized():
    assert is_already_done("duplicate: you are already a member of this relay.")
    assert not is_already_done("info: welcome to wss://relay.example/")
