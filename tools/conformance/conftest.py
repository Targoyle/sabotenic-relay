import os
from collections.abc import Iterator

import pytest

from ..nostr.event import Key
from ..nostr.net import is_loopback_url
from ..nostr.nip59 import KIND_GIFT_WRAP
from ..refrelay.spawn import spawn_refrelay

GUARD_GIFT_WRAPS = (
    f"--auth-read-kinds={KIND_GIFT_WRAP}",
    f"--auth-write-kinds={KIND_GIFT_WRAP}",
)


@pytest.fixture(scope="session")
def relay_url(request: pytest.FixtureRequest) -> Iterator[str]:
    url = request.config.getoption("--relay-url") or os.environ.get("RELAY_URL")
    if not url:
        with spawn_refrelay(*GUARD_GIFT_WRAPS) as spawned:
            yield spawned
        return
    if not is_loopback_url(url) and not request.config.getoption("--allow-remote"):
        pytest.exit(
            "接続先がループバックではありません。"
            "書き込みを許可するリレーであれば --allow-remote を指定してください。",
            returncode=4,
        )
    yield url


@pytest.fixture(scope="session")
def service_url(request: pytest.FixtureRequest, relay_url: str) -> str:
    configured = request.config.getoption("--service-url") or os.environ.get("RELAY_SERVICE_URL")
    return configured or relay_url


@pytest.fixture
def key() -> Key:
    return Key.random()


@pytest.fixture
def other_key() -> Key:
    return Key.random()
