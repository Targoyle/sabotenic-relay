from typing import Any

from .event import Key, make_event

KIND_PUT_USER = 9000
KIND_REMOVE_USER = 9001
KIND_EDIT_METADATA = 9002
KIND_DELETE_EVENT = 9005
KIND_CREATE_GROUP = 9007
KIND_DELETE_GROUP = 9008
KIND_CREATE_INVITE = 9009
KIND_JOIN_REQUEST = 9021
KIND_LEAVE_REQUEST = 9022
KIND_GROUP_METADATA = 39000
KIND_GROUP_ADMINS = 39001
KIND_GROUP_MEMBERS = 39002


def make_group_event(
    key: Key,
    group: str,
    kind: int,
    *tags: list[str],
    content: str = "",
    created_at: int | None = None,
) -> dict[str, Any]:
    return make_event(
        key, kind=kind, content=content, tags=[["h", group], *tags], created_at=created_at
    )


def users_in(state: dict[str, Any]) -> dict[str, list[str]]:
    return {tag[1]: tag[2:] for tag in state["tags"] if len(tag) >= 2 and tag[0] == "p"}


def tag_names(state: dict[str, Any]) -> set[str]:
    return {tag[0] for tag in state["tags"] if tag}
