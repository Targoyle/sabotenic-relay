import os
from collections.abc import Iterator

import pytest

from ..nostr.event import Key
from ..nostr.net import is_loopback_url
from ..refrelay.spawn import spawn_refrelay


@pytest.fixture(scope="session")
def relay_url(request: pytest.FixtureRequest) -> Iterator[str]:
    url = request.config.getoption("--relay-url") or os.environ.get("RELAY_URL")
    if not url:
        with spawn_refrelay() as spawned:
            yield spawned
        return
    if not is_loopback_url(url) and not request.config.getoption("--allow-remote"):
        pytest.exit(
            "相手がループバックではない。書き込んでよいリレーなら --allow-remote を付ける。",
            returncode=4,
        )
    yield url


@pytest.fixture
def key() -> Key:
    return Key.random()


@pytest.fixture
def other_key() -> Key:
    return Key.random()
