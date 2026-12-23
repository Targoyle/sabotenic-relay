import asyncio
import ipaddress
from urllib.parse import urlsplit

UNIX_SOCKET_UNSUPPORTED = (
    "この環境では Unix ドメインソケットに接続できない"
    "（asyncio.open_unix_connection が未実装。Windows など）"
)


DEFAULT_PORTS = {"ws": 80, "wss": 443}


def unix_sockets_supported() -> bool:
    return hasattr(asyncio, "open_unix_connection")


def is_loopback_url(url: str) -> bool:
    host = (urlsplit(url).hostname or "").lower()
    if host == "localhost" or host.endswith(".localhost"):
        return True
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


def normalize_relay_url(url: str) -> str | None:
    try:
        parts = urlsplit(url)
        port = parts.port
    except ValueError:
        return None
    if parts.scheme not in DEFAULT_PORTS or not parts.hostname:
        return None
    host = f"[{parts.hostname}]" if ":" in parts.hostname else parts.hostname
    query = f"?{parts.query}" if parts.query else ""
    port = DEFAULT_PORTS[parts.scheme] if port is None else port
    return f"{parts.scheme}://{host}:{port}{parts.path.rstrip('/')}{query}"
