import json
import tomllib
from collections.abc import Iterable
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[2]
EXAMPLE = ROOT / "config" / "relay.example.toml"
SERVICE_URL = "ws://relay.example/"
CLIENT_ADDRESS_HEADER = "x-forwarded-for"
KIB = 1024
MIB = 1024 * KIB

READ_BUFFER_BYTES = 64 * KIB
TAG_ELEMENT_BYTES = 64
SHORTEST_TAG_ELEMENT_JSON = len('"",')
MOST_TAG_ELEMENTS = 16_000
WORKER_MARGIN_BYTES = 4 * MIB
SOURCE_USAGE_BYTES = 24 * MIB
SYNC_RECORD_BYTES = 37
QUERY_THREAD_BYTES = 700 * KIB
ACCESS_LOG_BYTES = 32 * MIB
EMPTY_INDEX_BYTES_PER_WORKER = 4 * KIB

Tables = dict[str, dict[str, Any]]


def example_tables() -> Tables:
    return tomllib.loads(EXAMPLE.read_text(encoding="utf-8"))


def with_changes(tables: Tables, changes: Tables) -> Tables:
    unknown = [
        f"{table}.{key}"
        for table, values in changes.items()
        for key in values
        if key not in tables.get(table, {})
    ]
    if unknown:
        raise ValueError(f"this relay does not have these settings: {', '.join(unknown)}")
    return {name: {**values, **changes.get(name, {})} for name, values in tables.items()}


def parse_changes(texts: Iterable[str]) -> Tables:
    changes: Tables = {}
    for text in texts:
        for table, values in tomllib.loads(text).items():
            if not isinstance(values, dict):
                raise TypeError(f"write the table name too, like search.{text}")
            changes.setdefault(table, {}).update(values)
    return changes


def to_toml(tables: Tables) -> str:
    lines = []
    for name, values in tables.items():
        lines.append(f"[{name}]")
        nested = {key: value for key, value in values.items() if isinstance(value, dict)}
        lines += [
            f"{key} = {json.dumps(value)}" for key, value in values.items() if key not in nested
        ]
        for key, table in nested.items():
            lines.append(f"[{name}.{key}]")
            lines += [f"{inner} = {json.dumps(value)}" for inner, value in table.items()]
    return "\n".join(lines) + "\n"


def with_every_nip(tables: Tables, folder: Path, admin_pubkey: str) -> Tables:
    return with_changes(
        tables,
        {
            "nips": dict.fromkeys(tables["nips"], True),
            "limits": {"min_pow_difficulty": 1},
            "server": {
                "listen": "127.0.0.1:0",
                "public_url": SERVICE_URL,
                "workers": 3,
                "client_ip_header": CLIENT_ADDRESS_HEADER,
                "trusted_proxies": ["127.0.0.1"],
                "secret_key_file": (folder / "relay.key").as_posix(),
            },
            "storage": {"path": (folder / "db").as_posix()},
            "management": {
                "admins": [admin_pubkey],
                "state_file": (folder / "management.json").as_posix(),
            },
            "metrics": {"listen": "127.0.0.1:0", "log_interval_secs": 10},
        },
    )


def mixed_load_tables(tables: Tables, folder: Path, admin_pubkey: str) -> Tables:
    return with_changes(
        with_every_nip(tables, folder, admin_pubkey),
        {
            "storage": {"expiration_sweep_secs": 2, "write_queue_bytes": 2 * MIB},
            "limits": {
                "max_connections": 128,
                "max_message_bytes": 64 * KIB,
                "max_subscription_memory_mib": 8,
                "send_buffer_bytes": 512 * KIB,
                "send_buffer_grace_secs": 2,
                "max_send_memory_mib": 4,
                "handshake_timeout_secs": 3,
                "message_timeout_secs": 5,
                "ping_interval_secs": 5,
                "idle_timeout_secs": 15,
                "event_rate_per_sec": 200,
                "event_burst": 400,
                "req_rate_per_sec": 50,
                "req_burst": 200,
                "write_cost_per_sec_per_ip": 5_000,
                "write_cost_burst_per_ip": 50_000,
            },
            "search": {"memory_mib": 2},
            "sync": {
                "max_records": 20_000,
                "max_memory_mib": 4,
                "max_memory_per_ip_mib": 2,
                "idle_timeout_secs": 5,
            },
            "access_log": {
                "enabled": True,
                "queries": True,
                "dir": (folder / "access-log").as_posix(),
            },
        },
    )


def crash_tables(tables: Tables, folder: Path, admin_pubkey: str) -> Tables:
    return with_changes(
        with_every_nip(tables, folder, admin_pubkey),
        {
            "storage": {"expiration_sweep_secs": 1, "write_budget": 64},
            "limits": {
                "max_connections_per_ip": 0,
                "event_rate_per_sec": 0,
                "event_burst": 0,
                "req_rate_per_sec": 0,
                "req_burst": 0,
                "write_cost_per_sec_per_ip": 0,
                "write_cost_burst_per_ip": 0,
                "max_stored_mib_per_day_per_ip": 0,
            },
            "search": {"memory_mib": 1},
        },
    )


def memory_limit(tables: Tables) -> int:
    limits, storage, sync = tables["limits"], tables["storage"], tables["sync"]
    message = limits["max_message_bytes"]
    tag_elements = min(message // SHORTEST_TAG_ELEMENT_JSON, MOST_TAG_ELEMENTS)
    waiting_event = message * 2 + tag_elements * TAG_ELEMENT_BYTES
    total = limits["max_connections"] * (message + READ_BUFFER_BYTES + waiting_event)
    total += limits["max_send_memory_mib"] * MIB
    total += limits["max_subscription_memory_mib"] * MIB * 3
    total += tables["server"]["workers"] * WORKER_MARGIN_BYTES
    total += storage["write_queue_bytes"] + SOURCE_USAGE_BYTES
    total += storage["query_threads"] * QUERY_THREAD_BYTES
    if tables["nips"]["nip77"]:
        total += sync["max_memory_mib"] * MIB
        total += storage["query_threads"] * sync["max_records"] * SYNC_RECORD_BYTES
    if tables["nips"]["nip50"]:
        total += tables["search"]["memory_mib"] * MIB * 4
    if tables["access_log"]["enabled"]:
        total += ACCESS_LOG_BYTES
    return total


def memory_left_when_idle(tables: Tables) -> int:
    return tables["server"]["workers"] * EMPTY_INDEX_BYTES_PER_WORKER
