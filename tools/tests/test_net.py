import subprocess
import sys

import pytest

from ..nostr.net import is_loopback_url, normalize_relay_url
from ..refrelay.spawn import ROOT


@pytest.mark.parametrize(
    ("url", "expected"),
    [
        ("ws://127.0.0.1:7000", True),
        ("ws://127.8.8.8", True),
        ("ws://[::1]:7000/", True),
        ("ws://localhost", True),
        ("ws://relay.localhost:1", True),
        ("wss://example.invalid", False),
        ("ws://192.0.2.1:7000", False),
        ("ws://127.0.0.1.example.invalid", False),
        ("ws://localhost.example.invalid", False),
        ("ws://127.0.0.1@example.invalid", False),
    ],
)
def test_is_loopback_url(url, expected):
    assert is_loopback_url(url) is expected


@pytest.mark.parametrize(
    ("url", "expected"),
    [
        ("wss://relay.example", "wss://relay.example:443"),
        ("WSS://Relay.Example:443/", "wss://relay.example:443"),
        ("ws://relay.example/nostr/", "ws://relay.example:80/nostr"),
        ("ws://[2001:db8::1]:7000", "ws://[2001:db8::1]:7000"),
        ("wss://relay.example/?a=1", "wss://relay.example:443?a=1"),
        ("https://relay.example", None),
        ("wss://", None),
        ("wss://relay.example:port", None),
        ("ws://[broken", None),
        ("ALL_RELAYS", None),
        ("", None),
    ],
)
def test_normalize_relay_url(url, expected):
    assert normalize_relay_url(url) == expected


def test_conformance_refuses_remote_relay():
    result = subprocess.run(
        [
            sys.executable,
            "-m",
            "pytest",
            "-p",
            "no:cacheprovider",
            "tools/conformance/test_nip45.py",
            "--relay-url",
            "ws://relay.example.invalid",
        ],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
    )
    assert result.returncode == 4, result.stdout + result.stderr
