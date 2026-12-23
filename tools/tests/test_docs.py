import re
import tomllib
from collections.abc import Iterator
from pathlib import Path, PurePosixPath

import pytest

ROOT = Path(__file__).resolve().parents[2]
REWRITTEN_BY_HAND = {"HANDOFF.md"}
REMOVED_KEYS = {"search.enabled"}
QUOTED = r"「(?:[^「」]|「[^「」]*」)+」"
SECTION_REFERENCE = re.compile(
    rf"(?<!クレートの )`(?P<file>[\w./-]+\.md)`(?:\]\([^)]*\))?\s*の\s*(?P<of_file>{QUOTED}(?:(?:と|、){QUOTED})*)"
    rf"|(?P<of_this>{QUOTED}(?:(?:と|、){QUOTED})*)(?:の節|節)"
)
CONFIG_KEY = re.compile(r"`([a-z_]+)\.([a-z0-9_]+)(?: = [^`]*)?`")
DEFAULT = re.compile(
    r"`(?:(?P<section>[a-z_]+)\.)?(?P<key>[a-z0-9_]+)`(?:（|、)既定(?:値)?は?\s*"
    r"(?P<value>[\d,]+|true|false|有効|無効)"
)
WORDS = {"有効": True, "無効": False, "true": True, "false": False}


def _read(name: str) -> str:
    return (ROOT / name).read_text(encoding="utf-8")


DOCUMENTS = [
    path.relative_to(ROOT).as_posix()
    for pattern in ("*.md", "docs/*.md", "crates/*/README.md")
    for path in sorted(ROOT.glob(pattern))
    if ".local." not in path.name and path.name not in REWRITTEN_BY_HAND
]
SETTINGS = tomllib.loads(_read("config/relay.example.toml"))


def _headings(name: str) -> list[str]:
    text = re.sub(r"^```.*?^```", "", _read(name), flags=re.DOTALL | re.MULTILINE)
    return re.findall(r"^#+ (.+)$", text, flags=re.MULTILINE)


def _target(document: str, name: str) -> str:
    beside = str(PurePosixPath(document).parent / name)
    return name if (ROOT / name).is_file() else beside


def _references(document: str) -> Iterator[tuple[str, str]]:
    for match in SECTION_REFERENCE.finditer(_read(document)):
        target = _target(document, match["file"]) if match["file"] else document
        for quoted in re.findall(QUOTED, match["of_file"] or match["of_this"]):
            yield target, quoted[1:-1]


@pytest.mark.parametrize("document", [*DOCUMENTS, "config/relay.example.toml"])
def test_referenced_sections_exist(document: str):
    missing = [
        (target, section)
        for target, section in _references(document)
        if not any(section in heading for heading in _headings(target))
    ]
    assert missing == []


@pytest.mark.parametrize("document", DOCUMENTS)
def test_mentioned_settings_exist(document: str):
    unknown = [
        f"{section}.{key}"
        for section, key in CONFIG_KEY.findall(_read(document))
        if section in SETTINGS
        and key not in SETTINGS[section]
        and f"{section}.{key}" not in REMOVED_KEYS
        and not (ROOT / "crates/relay/src" / f"{section}.{key}").exists()
    ]
    assert unknown == []


def _defaults(document: str) -> Iterator[tuple[str, object, list[object]]]:
    for match in DEFAULT.finditer(_read(document)):
        written = match["value"]
        value = WORDS[written] if written in WORDS else int(written.replace(",", ""))
        actual = [
            settings[match["key"]]
            for section, settings in SETTINGS.items()
            if match["key"] in settings and match["section"] in (None, section)
        ]
        if actual:
            yield match["key"], value, actual


@pytest.mark.parametrize("document", DOCUMENTS)
def test_mentioned_defaults_match_the_example(document: str):
    wrong = [
        (key, written, actual)
        for key, written, actual in _defaults(document)
        if written not in actual
    ]
    assert wrong == []


def test_references_and_defaults_are_found():
    assert sum(len(list(_references(document))) for document in DOCUMENTS) > 100
    assert sum(len(list(_defaults(document))) for document in DOCUMENTS) > 5
