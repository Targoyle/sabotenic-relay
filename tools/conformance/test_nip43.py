import contextlib
from collections.abc import AsyncIterator, Iterator
from typing import Any

import pytest

from ..nostr.client import RelayClient
from ..nostr.event import make_event
from ..nostr.nip11 import fetch_relay_info
from ..nostr.nip43 import (
    KIND_JOIN_REQUEST,
    KIND_LEAVE_REQUEST,
    KIND_MEMBER_ADDED,
    KIND_MEMBER_LIST,
    KIND_MEMBER_REMOVED,
    KIND_ROLE,
    KINDS_OF_THE_RELAY,
    PROTECTED,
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
from .admin import Admin
from .helpers import (
    assert_reason_prefix,
    expect_recommended,
    now,
    open_relay,
    query_once,
    skip_unless_supported,
    unique_text,
)

ONE_HOUR = 60 * 60


@pytest.fixture(autouse=True)
def _relay_has_membership(relay_url):
    skip_unless_supported(relay_url, 43)


@pytest.fixture
def info(relay_url) -> dict[str, Any]:
    return fetch_relay_info(relay_url)


@pytest.fixture
def claim(admin: Admin) -> Iterator[str]:
    code = f"conformance-{unique_text()}"
    assert admin.call("createclaim", code) is True
    yield code
    assert admin.call("deleteclaim", code) is True


@contextlib.asynccontextmanager
async def _authenticated(relay_url, service_url, key) -> AsyncIterator[RelayClient]:
    async with await open_relay(relay_url) as client:
        assert (await client.authenticate(key, service_url)).accepted
        yield client


async def _next_list(client: RelayClient, has_arrived) -> dict[str, list[str]]:
    while True:
        members = members_of(await client.next_event("list"))
        if has_arrived(members):
            return members


async def _watch(client: RelayClient, subscription_id: str, *kinds: int) -> None:
    await client.req(subscription_id, {"kinds": list(kinds), "limit": 0})


@pytest.mark.nip("43", level="MUST")
async def test_published_events_are_signed_by_self(relay_url, info):
    assert relay_pubkey(info) is not None
    async with await open_relay(relay_url) as client:
        events = await query_once(client, {"kinds": list(KINDS_OF_THE_RELAY)})
    for event in events:
        check_is_from_relay(event, info)


@pytest.mark.nip("43", level="DEFINITION")
async def test_member_joins_and_leaves(relay_url, service_url, info, claim, key):
    async with _authenticated(relay_url, service_url, key) as client:
        await _watch(client, "list", KIND_MEMBER_LIST)
        await _watch(client, "changes", KIND_MEMBER_ADDED, KIND_MEMBER_REMOVED)
        steps = [
            (make_join_request(key, claim), KIND_MEMBER_ADDED, True),
            (make_leave_request(key), KIND_MEMBER_REMOVED, False),
        ]
        for request, kind_of_change, is_member in steps:
            ok = await client.publish(request)
            assert ok.accepted, ok.message
            assert_reason_prefix(ok, "info")
            await _next_list(
                client, lambda members, expected=is_member: (key.pubkey in members) == expected
            )
            change = await client.next_event("changes")
            check_is_from_relay(change, info)
            assert (change["kind"], changed_member(change)) == (kind_of_change, key.pubkey)
        lists = await query_once(client, {"kinds": [KIND_MEMBER_LIST]})
    assert len(lists) == 1
    check_is_from_relay(lists[0], info)
    assert key.pubkey not in members_of(lists[0])


@pytest.mark.unspecified
async def test_repeated_requests_are_duplicates(relay_url, service_url, claim, key):
    async with _authenticated(relay_url, service_url, key) as client:
        assert (await client.publish(make_join_request(key, claim))).accepted
        again = await client.publish(make_join_request(key, claim, now() - 1))
        assert again.accepted
        assert is_already_done(again.message)
        assert (await client.publish(make_leave_request(key))).accepted
        again = await client.publish(make_leave_request(key, now() - 1))
        assert again.accepted
        assert is_already_done(again.message)


@pytest.mark.nip("43", level="SHOULD")
async def test_wrong_claim_is_restricted(relay_url, service_url, key):
    async with _authenticated(relay_url, service_url, key) as client:
        ok = await client.publish(make_join_request(key, f"wrong-{unique_text()}"))
        assert not ok.accepted
        assert_reason_prefix(ok)
        expect_recommended(ok.message.startswith("restricted: "), "招待コードの誤りに restricted:")
        members = [members_of(e) for e in await query_once(client, {"kinds": [KIND_MEMBER_LIST]})]
    assert all(key.pubkey not in listed for listed in members)


@pytest.mark.nip("43", level="MUST")
@pytest.mark.parametrize("offset", [-ONE_HOUR, ONE_HOUR], ids=["past", "future"])
async def test_request_with_a_wrong_time_is_refused(relay_url, service_url, claim, key, offset):
    async with _authenticated(relay_url, service_url, key) as client:
        for request in (
            make_join_request(key, claim, now() + offset),
            make_leave_request(key, now() + offset),
        ):
            ok = await client.publish(request)
            assert not ok.accepted
            assert_reason_prefix(ok)


@pytest.mark.nip("43", level="MUST")
@pytest.mark.parametrize(
    "kind,tags",
    [(KIND_JOIN_REQUEST, [PROTECTED]), (KIND_LEAVE_REQUEST, [])],
    ids=["join-without-claim", "leave-without-protection"],
)
async def test_request_without_a_required_tag_is_refused(relay_url, service_url, key, kind, tags):
    async with _authenticated(relay_url, service_url, key) as client:
        ok = await client.publish(make_event(key, kind=kind, tags=tags))
        assert not ok.accepted
        assert_reason_prefix(ok)


@pytest.mark.unspecified
async def test_request_needs_authentication_of_its_author(
    relay_url, service_url, claim, key, other_key
):
    async with await open_relay(relay_url) as client:
        ok = await client.publish(make_join_request(key, claim))
        assert not ok.accepted
        assert_reason_prefix(ok, "auth-required")
    async with _authenticated(relay_url, service_url, other_key) as client:
        ok = await client.publish(make_join_request(key, claim))
        assert not ok.accepted
        assert_reason_prefix(ok, "restricted")


@pytest.mark.unspecified
async def test_requests_are_not_shown_to_others(relay_url, service_url, claim, key):
    kinds = [KIND_JOIN_REQUEST, KIND_LEAVE_REQUEST]
    async with (
        await open_relay(relay_url) as watcher,
        _authenticated(relay_url, service_url, key) as client,
    ):
        await _watch(watcher, "requests", *kinds)
        for request in (make_join_request(key, claim), make_leave_request(key)):
            assert (await client.publish(request)).accepted
        await watcher.expect_no_event("requests")
        assert await query_once(watcher, {"kinds": kinds, "authors": [key.pubkey]}) == []


@pytest.mark.unspecified
@pytest.mark.parametrize("kind", KINDS_OF_THE_RELAY)
async def test_kinds_of_the_relay_are_refused_from_users(relay_url, service_url, key, kind):
    tags = [PROTECTED, ["d", "role"], ["p", key.pubkey], ["member", key.pubkey]]
    async with _authenticated(relay_url, service_url, key) as client:
        ok = await client.publish(make_event(key, kind=kind, tags=tags))
        assert not ok.accepted
        assert_reason_prefix(ok)


@pytest.mark.nip("43", "86", level="DEFINITION")
async def test_roles_are_defined_and_assigned(admin, relay_url, info, key):
    role = Role(unique_text(), "king", "ruler of the relay", 37, 1)
    async with await open_relay(relay_url) as client:
        await _watch(client, "list", KIND_MEMBER_LIST)
        await client.req("roles", {"kinds": [KIND_ROLE], "#d": [role.id], "limit": 0})
        created = (role.id, role.label, role.description, role.color, role.order)
        assert admin.call("createrole", *created) is True
        definition = await client.next_event("roles")
        check_is_from_relay(definition, info)
        assert role_of(definition) == role
        assert admin.call("allowpubkey", key.pubkey) is True
        assert admin.call("assignrole", key.pubkey, role.id) is True
        await _next_list(client, lambda members: members.get(key.pubkey) == [role.id])
        assert admin.call("deleterole", role.id) is True
        await _next_list(client, lambda members: members.get(key.pubkey) == [])
        assert admin.call("unallowpubkey", key.pubkey) is True
        await _next_list(client, lambda members: key.pubkey not in members)


@pytest.mark.nip("86", level="DEFINITION")
def test_claims_are_listed_until_deleted(admin):
    code = f"conformance-{unique_text()}"
    assert admin.call("createclaim", code) is True
    assert code in admin.call("listclaims")
    assert admin.call("deleteclaim", code) is True
    assert code not in admin.call("listclaims")
