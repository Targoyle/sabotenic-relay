import subprocess
import sys

import pytest

from ..nostr.net import is_loopback_url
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
