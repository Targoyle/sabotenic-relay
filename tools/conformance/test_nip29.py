import asyncio
import contextlib
import time

import pytest

from ..nostr.client import Closed
from ..nostr.event import Key
from ..nostr.nip11 import fetch_relay_info
from ..nostr.nip29 import (
    KIND_CREATE_GROUP,
    KIND_CREATE_INVITE,
    KIND_DELETE_EVENT,
    KIND_EDIT_METADATA,
    KIND_GROUP_ADMINS,
    KIND_GROUP_MEMBERS,
    KIND_GROUP_METADATA,
    KIND_JOIN_REQUEST,
    KIND_LEAVE_REQUEST,
    KIND_PUT_USER,
    KIND_REMOVE_USER,
    make_group_event,
    tag_names,
    users_in,
)
from .helpers import (
    authenticate_if_challenged,
    expect_recommended,
    ids,
    ids_still_returned,
    now,
    open_relay,
    publish_accepted,
    query_once,
    skip_unless_supported,
    unique_text,
)

UPDATE_PATIENCE = 5.0
POLL_INTERVAL = 0.05
SECS_LONG_AGO = 7 * 24 * 60 * 60


@pytest.fixture(autouse=True)
def _relay_supports_groups(relay_url):
    skip_unless_supported(relay_url, 29)


class Person:
    def __init__(self, client, key: Key, group: str):
        self.client = client
        self.key = key
        self.group = group

    def event(self, kind, *tags, created_at=None):
        return make_group_event(
            self.key, self.group, kind, *tags, content=unique_text(), created_at=created_at
        )

    async def attempt(self, kind, *tags, created_at=None):
        return await self.client.publish(self.event(kind, *tags, created_at=created_at))

    async def send(self, kind, *tags):
        event = self.event(kind, *tags)
        await publish_accepted(self.client, event)
        return event

    async def state(self, kind):
        return await query_once(self.client, {"kinds": [kind], "#d": [self.group]})

    async def state_when(self, kind, is_expected):
        deadline = time.monotonic() + UPDATE_PATIENCE
        while True:
            states = await self.state(kind)
            if (states and is_expected(states[0])) or time.monotonic() > deadline:
                assert len(states) == 1, states
                return states[0]
            await asyncio.sleep(POLL_INTERVAL)

    async def readable(self, filter_):
        try:
            return ids(await query_once(self.client, filter_))
        except Closed:
            return []


@contextlib.asynccontextmanager
async def _founder_and_stranger(relay_url, service_url, key, other_key):
    group = unique_text()
    async with await open_relay(relay_url) as first, await open_relay(relay_url) as second:
        founder, stranger = Person(first, key, group), Person(second, other_key, group)
        for person in (founder, stranger):
            await authenticate_if_challenged(person.client, service_url, person.key)
        created = await founder.attempt(KIND_CREATE_GROUP)
        if not created.accepted:
            pytest.skip(f"対象リレーは誰でもグループを作成できる設定ではない: {created.message}")
        yield founder, stranger


@pytest.fixture
def people(relay_url, service_url, key, other_key):
    return _founder_and_stranger(relay_url, service_url, key, other_key)


@pytest.mark.nip("29", level="MUST")
async def test_state_is_signed_by_the_relay_and_kept_as_one(relay_url, people):
    async with people as (founder, _):
        relay_pubkey = fetch_relay_info(relay_url)["self"]
        await founder.send(KIND_EDIT_METADATA, ["name", "first"])
        await founder.send(KIND_EDIT_METADATA, ["name", "second"])
        metadata = await founder.state_when(
            KIND_GROUP_METADATA, lambda state: ["name", "second"] in state["tags"]
        )
        assert ["name", "second"] in metadata["tags"]
        admins = await founder.state_when(KIND_GROUP_ADMINS, users_in)
        assert users_in(admins).get(founder.key.pubkey)
        assert {metadata["pubkey"], admins["pubkey"]} == {relay_pubkey}


@pytest.mark.nip("29", level="SHOULD")
@pytest.mark.parametrize("kind", [KIND_GROUP_METADATA, KIND_GROUP_ADMINS, KIND_GROUP_MEMBERS])
async def test_state_signed_by_others_is_refused(people, kind):
    async with people as (founder, _):
        forged = make_group_event(founder.key, founder.group, kind, ["d", founder.group])
        await founder.client.publish(forged)
        assert await ids_still_returned(founder.client, forged) == set()


@pytest.mark.nip("29", level="DEFINITION")
async def test_only_members_can_write_to_a_restricted_group(people):
    async with people as (founder, stranger):
        await founder.send(KIND_EDIT_METADATA, ["name", "x"], ["restricted"])
        assert not (await stranger.attempt(9)).accepted
        await stranger.send(KIND_JOIN_REQUEST)
        await stranger.send(9)


@pytest.mark.nip("29", level="MUST")
async def test_joining_twice_is_a_duplicate(people):
    async with people as (_, stranger):
        await stranger.send(KIND_JOIN_REQUEST)
        again = await stranger.attempt(KIND_JOIN_REQUEST)
        assert not again.accepted
        assert again.message.startswith("duplicate: "), again.message


@pytest.mark.nip("29", level="DEFINITION")
async def test_latest_put_or_remove_tells_the_membership(people):
    async with people as (founder, stranger):
        pubkey = stranger.key.pubkey
        about_stranger = {
            "kinds": [KIND_PUT_USER, KIND_REMOVE_USER],
            "#h": [founder.group],
            "#p": [pubkey],
        }
        for request, expected in (
            (KIND_JOIN_REQUEST, KIND_PUT_USER),
            (KIND_LEAVE_REQUEST, KIND_REMOVE_USER),
            (KIND_JOIN_REQUEST, KIND_PUT_USER),
        ):
            await stranger.send(request)
            records = await query_once(founder.client, about_stranger)
            assert records[0]["kind"] == expected
            is_member = expected == KIND_PUT_USER
            members = await founder.state_when(
                KIND_GROUP_MEMBERS,
                lambda state, wanted=is_member: (pubkey in users_in(state)) == wanted,
            )
            assert (pubkey in users_in(members)) == is_member


@pytest.mark.nip("29", level="DEFINITION")
async def test_closed_group_admits_only_those_with_an_invite(people):
    async with people as (founder, stranger):
        await founder.send(KIND_EDIT_METADATA, ["name", "x"], ["closed"])
        code = unique_text()
        await founder.send(KIND_CREATE_INVITE, ["code", code])
        assert not (await stranger.attempt(KIND_JOIN_REQUEST)).accepted
        assert not (await stranger.attempt(KIND_JOIN_REQUEST, ["code", unique_text()])).accepted
        await stranger.send(KIND_JOIN_REQUEST, ["code", code])


@pytest.mark.nip("29", level="DEFINITION")
async def test_messages_of_a_private_group_are_only_for_members(people):
    async with people as (founder, stranger):
        await founder.send(KIND_EDIT_METADATA, ["name", "x"], ["private"], ["closed"])
        message = await founder.send(9)
        live = {"kinds": [9], "authors": [founder.key.pubkey]}
        await stranger.client.req("live", live)
        later = await founder.send(9)
        for filter_ in ({"#h": [founder.group], "kinds": [9]}, live, {"ids": [message["id"]]}):
            assert await stranger.readable(filter_) == []
        await founder.send(KIND_PUT_USER, ["p", stranger.key.pubkey])
        joined = await founder.send(9)
        assert await stranger.client.next_event("live") == joined
        assert set(await stranger.readable(live)) == {message["id"], later["id"], joined["id"]}
        await founder.send(KIND_REMOVE_USER, ["p", stranger.key.pubkey])
        assert await stranger.readable(live) == []


@pytest.mark.nip("29", level="SHOULD")
async def test_metadata_of_a_hidden_group_is_only_for_members(people):
    async with people as (founder, stranger):
        await founder.send(KIND_EDIT_METADATA, ["name", "x"], ["hidden"], ["private"], ["closed"])
        await founder.state_when(KIND_GROUP_METADATA, lambda state: "hidden" in tag_names(state))
        expect_recommended(
            await stranger.state(KIND_GROUP_METADATA) == [],
            "隠したグループの公開情報をメンバー以外に返さない",
        )


@pytest.mark.nip("29", level="SHOULD")
async def test_moderation_by_others_is_refused(people):
    async with people as (founder, stranger):
        message = await founder.send(9)
        await stranger.send(KIND_JOIN_REQUEST)
        for kind, tag in (
            (KIND_PUT_USER, ["p", stranger.key.pubkey, "admin"]),
            (KIND_REMOVE_USER, ["p", founder.key.pubkey]),
            (KIND_EDIT_METADATA, ["name", "taken"]),
            (KIND_DELETE_EVENT, ["e", message["id"]]),
        ):
            assert not (await stranger.attempt(kind, tag)).accepted, kind
        assert await ids_still_returned(founder.client, message) == {message["id"]}


@pytest.mark.nip("29", level="DEFINITION")
async def test_deleted_message_is_gone(people):
    async with people as (founder, stranger):
        message = await stranger.send(9)
        await founder.send(KIND_DELETE_EVENT, ["e", message["id"]])
        assert await ids_still_returned(founder.client, message) == set()


@pytest.mark.nip("29", level="SHOULD")
async def test_unknown_references_and_late_messages_are_refused(people):
    async with people as (founder, _):
        first = await founder.send(9)
        await founder.send(9, ["previous", first["id"][:8]])
        unknown = await founder.attempt(9, ["previous", first["id"][:8], unique_text()[:8]])
        expect_recommended(not unknown.accepted, "知らないイベントへの previous を拒否する")
        late = await founder.attempt(9, created_at=now() - SECS_LONG_AGO)
        expect_recommended(not late.accepted, "時刻が何日も前のイベントを拒否する")


@pytest.mark.nip("29", level="MUST")
async def test_parent_must_exist_and_have_no_cycle(people):
    async with people as (founder, _):
        child = Person(founder.client, founder.key, unique_text())
        await child.send(KIND_CREATE_GROUP)
        for group, parent in ((child, unique_text()), (child, child.group)):
            refused = await group.attempt(KIND_EDIT_METADATA, ["name", "x"], ["parent", parent])
            assert not refused.accepted
        await child.send(KIND_EDIT_METADATA, ["name", "x"], ["parent", founder.group])
        listed = await founder.state_when(
            KIND_GROUP_METADATA, lambda state: ["child", child.group] in state["tags"]
        )
        assert ["child", child.group] in listed["tags"]
        keeps_child = ["child", child.group]
        cycle = await founder.attempt(
            KIND_EDIT_METADATA, ["name", "x"], ["parent", child.group], keeps_child
        )
        assert not cycle.accepted
        assert not (await founder.attempt(KIND_EDIT_METADATA, ["name", "x"])).accepted
        await founder.send(KIND_EDIT_METADATA, ["name", "x"], keeps_child)
