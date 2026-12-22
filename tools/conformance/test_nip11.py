import json

import pytest

from ..nostr.event import HEX64
from ..nostr.nip11 import MIME, fetch_relay_info, request_relay_info
from .helpers import assert_connection_usable, open_relay

CORS_HEADERS = (
    "Access-Control-Allow-Origin",
    "Access-Control-Allow-Headers",
    "Access-Control-Allow-Methods",
)


@pytest.mark.nip("11", level="SHOULD")
def test_information_document(relay_url):
    response = request_relay_info(relay_url)
    assert response.status == 200
    assert isinstance(json.loads(response.body), dict)


@pytest.mark.nip("11", level="MUST")
def test_cors_headers_are_present(relay_url):
    headers = request_relay_info(relay_url).headers
    assert [name for name in CORS_HEADERS if name not in headers] == []


@pytest.mark.nip("11")
@pytest.mark.unspecified
def test_cors_allows_any_origin(relay_url):
    assert request_relay_info(relay_url).headers["Access-Control-Allow-Origin"] == "*"


@pytest.mark.nip("11")
@pytest.mark.unspecified
def test_content_type(relay_url):
    assert request_relay_info(relay_url).headers.get_content_type() == MIME


@pytest.mark.nip("11", level="DEFINITION")
def test_field_types(relay_url):
    info = fetch_relay_info(relay_url)
    strings = ("name", "description", "banner", "icon", "contact", "software", "version")
    for name in strings + ("terms_of_service",):
        assert isinstance(info.get(name, ""), str), name
    for name in ("pubkey", "self"):
        if name in info:
            assert HEX64.fullmatch(info[name]), name
    if "software" in info:
        assert "://" in info["software"]
    nips = info.get("supported_nips", [])
    assert isinstance(nips, list) and all(type(n) is int for n in nips)
    for name, value in info.get("limitation", {}).items():
        assert isinstance(value, (int, bool)), name


@pytest.mark.nip("11")
@pytest.mark.unspecified
def test_supported_nips(relay_url):
    assert set(fetch_relay_info(relay_url)["supported_nips"]) >= {1, 9, 11, 40, 45}


@pytest.mark.nip("11", level="DEFINITION")
async def test_same_uri_serves_websocket(relay_url):
    assert request_relay_info(relay_url).status == 200
    async with await open_relay(relay_url) as client:
        await assert_connection_usable(client)
