import pytest

from ..nostr.event import make_event, to_json
from ..nostr.nip11 import fetch_relay_info
from .helpers import (
    assert_reason_prefix,
    ids,
    ids_still_returned,
    open_relay,
    publish_accepted,
)

PROTECTED = ["-"]


@pytest.mark.nip("70", level="MUST")
@pytest.mark.parametrize("kind", [1, 0, 30023])
@pytest.mark.parametrize("tags", [[PROTECTED], [["t", "cactus"], PROTECTED]])
async def test_protected_event_is_rejected(relay_url, key, kind, tags):
    event = make_event(key, kind=kind, tags=tags)
    async with await open_relay(relay_url) as client:
        ok = await client.publish(event)
        assert not ok.accepted
        assert_reason_prefix(ok)
        assert await ids_still_returned(client, event) == set()


@pytest.mark.nip("70", level="MUST")
@pytest.mark.parametrize("kind", [1, 20001])
async def test_protected_event_is_not_delivered(relay_url, key, kind):
    protected = make_event(key, kind=kind, tags=[PROTECTED])
    unprotected = make_event(key, kind=kind)
    async with await open_relay(relay_url) as client:
        assert await client.req("live", {"authors": [key.pubkey]}) == []
        assert not (await client.publish(protected)).accepted
        await publish_accepted(client, unprotected)
        assert await client.next_event("live") == unprotected
        await client.expect_no_event("live")


@pytest.mark.nip("18", "70", level="SHOULD")
@pytest.mark.parametrize("kind", [6, 16])
async def test_repost_embedding_protected_event_is_rejected(relay_url, key, other_key, kind):
    protected = make_event(key, tags=[PROTECTED])
    tags = [["e", protected["id"], relay_url], ["p", key.pubkey]]
    embedding = make_event(other_key, kind=kind, tags=tags, content=to_json(protected))
    async with await open_relay(relay_url) as client:
        ok = await client.publish(embedding)
        assert not ok.accepted
        assert_reason_prefix(ok)
        assert await ids_still_returned(client, embedding) == set()


@pytest.mark.nip("18", "70", level="DEFINITION")
@pytest.mark.parametrize("kind", [6, 16])
async def test_repost_without_protected_event_is_accepted(relay_url, key, other_key, kind):
    contents = ["", to_json(make_event(key, tags=[["t", "-"]]))]
    reposts = [make_event(other_key, kind=kind, content=content) for content in contents]
    async with await open_relay(relay_url) as client:
        for repost in reposts:
            await publish_accepted(client, repost)
        assert await ids_still_returned(client, *reposts) == set(ids(reposts))


@pytest.mark.nip("70", level="DEFINITION")
@pytest.mark.parametrize("tag", [["t", "-"], ["--"]])
async def test_other_tags_do_not_protect(relay_url, key, tag):
    event = make_event(key, tags=[tag])
    async with await open_relay(relay_url) as client:
        await publish_accepted(client, event)
        assert await ids_still_returned(client, event) == {event["id"]}


@pytest.mark.nip("42", "70")
@pytest.mark.unspecified
async def test_protected_event_reason_tells_whether_auth_helps(relay_url, key):
    supports_auth = 42 in fetch_relay_info(relay_url)["supported_nips"]
    prefixes = ("blocked", "auth-required") if supports_auth else ("blocked",)
    async with await open_relay(relay_url) as client:
        ok = await client.publish(make_event(key, tags=[PROTECTED]))
        assert_reason_prefix(ok, *prefixes)


@pytest.mark.nip("70")
@pytest.mark.unspecified
async def test_tag_with_more_elements_also_protects(relay_url, key):
    async with await open_relay(relay_url) as client:
        assert not (await client.publish(make_event(key, tags=[["-", "extra"]]))).accepted


@pytest.mark.nip("11", "70")
@pytest.mark.unspecified
def test_support_is_announced(relay_url):
    assert 70 in fetch_relay_info(relay_url)["supported_nips"]
