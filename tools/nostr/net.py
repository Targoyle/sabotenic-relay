import asyncio
import ipaddress
from urllib.parse import urlsplit

UNIX_SOCKET_UNSUPPORTED = (
    "この環境では Unix ドメインソケットに接続できない"
    "（asyncio.open_unix_connection が未実装。Windows など）"
)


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
