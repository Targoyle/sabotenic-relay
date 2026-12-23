import json
import os
import shutil
import subprocess
from pathlib import Path
from typing import Any

import pytest

PAGE = Path(__file__).resolve().parents[2] / "crates/relay/assets/search.html"
FIRST_LINE_THAT_NEEDS_A_BROWSER = "\nconst byId ="
NODE = shutil.which("node")
NODE_TIMEOUT_SECONDS = 30

pytestmark = pytest.mark.skipif(NODE is None, reason="node が無い")

RUNNER = """
const { name, calls } = JSON.parse(require("node:fs").readFileSync(0, "utf8"));
const target = eval(name);
const results = calls.map((values) => target(...values));
process.stdout.write(JSON.stringify(results, (_, value) => (value === undefined ? null : value)));
"""

ALICE_HEX = "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d"
ALICE = "npub180cvv07tjdrrgpa0j7j7tmnyl2yr6yr7l8j4s3evf6u64th6gkwsyjh6w6"
ALICE_WITH_RELAYS = (
    "nprofile1qqsrhuxx8l9ex335q7he0f09aej04zpazpl0ne2cgukyawd24mayt8g"
    "pp4mhxue69uhhytnc9e3k7mgpz4mhxue69uhkg6nzv9ejuumpv34kytnrdaksjlyr9p"
)
BOB_HEX = "7e7e9c42a91bfef19fa929e5fda1b72e0ebc1a4c1141673e2794234d86addf4e"
BOB = "npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg"
SECRET_KEY = "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5"
EVENT_WITH_RELAYS = (
    "nevent1qqstna2yrezu5wghjvswqqculvvwxsrcvu7uc0f78gan4xqhvz49d9spr3mhxue69uhkummnw3ez6un9d3"
    "shjtn4de6x2argwghx6egpr4mhxue69uhkummnw3ez6ur4vgh8wetvd3hhyer9wghxuet5nxnepm"
)
ADDRESS_WITH_RELAY = (
    "naddr1qqyrzwrxvc6ngvfkqyghwumn8ghj7enfv96x5ctx9e3k7mgzyqalp33lewf5vdq847t6te0wvnags0gs0mu7"
    "2kz8938tn24wlfze6qcyqqq823cph95ag"
)
EVENT_HEX = "ca0ede987ca88ed1fea7778d634a147266f30f7ca488021474729970bf75758a"
DAY = 86400


def pure_script() -> str:
    page = PAGE.read_text(encoding="utf-8")
    script = page.split("<script>\n", 1)[1].split("</script>", 1)[0]
    pure, separator, _ = script.partition(FIRST_LINE_THAT_NEEDS_A_BROWSER)
    assert separator, "ブラウザーを必要とする部分の先頭が見つからない"
    return pure


def call_each(name: str, *calls: tuple[Any, ...]) -> list[Any]:
    script = pure_script().removeprefix('"use strict";\n')
    finished = subprocess.run(
        [NODE, "-e", script + RUNNER],
        input=json.dumps({"name": name, "calls": calls}),
        capture_output=True,
        text=True,
        encoding="utf-8",
        env=os.environ | {"TZ": "Asia/Tokyo"},
        timeout=NODE_TIMEOUT_SECONDS,
        check=False,
    )
    assert finished.returncode == 0, finished.stderr[-2000:]
    return json.loads(finished.stdout)


def call(name: str, *values: Any) -> Any:
    return call_each(name, values)[0]


def split_content(text: str, *hashtags: str, is_cut: bool = False) -> list[Any]:
    tags = [["t", hashtag] for hashtag in hashtags]
    split = "(text, tags, isCut) => splitContent(text, hashtagsOf({ tags }), isCut)"
    return call(split, text, tags, is_cut)


def event(**changes: Any) -> dict[str, Any]:
    fields = {
        "id": EVENT_HEX,
        "pubkey": ALICE_HEX,
        "created_at": 1_700_000_000,
        "kind": 1,
        "tags": [],
        "content": "本文",
        "sig": "0" * 128,
    }
    return fields | changes


def test_nip19_examples_are_decoded_to_the_values_in_the_text():
    for code, pubkey in [
        (ALICE, ALICE_HEX),
        (ALICE_WITH_RELAYS, ALICE_HEX),
        (BOB, BOB_HEX),
        (ALICE.upper(), ALICE_HEX),
    ]:
        assert call("decodeReference", code)["pubkey"] == pubkey, code
    assert call_each("encodeKey", (ALICE_HEX,), (BOB_HEX,)) == [ALICE, BOB]


def test_references_are_shown_without_relay_hints():
    assert call("decodeReference", ALICE_WITH_RELAYS) == {"code": ALICE, "pubkey": ALICE_HEX}
    address = call("decodeReference", ADDRESS_WITH_RELAY)
    assert address["target"] == {"kinds": [30023], "authors": [ALICE_HEX], "#d": ["18ff5416"]}
    assert len(address["code"]) < len(ADDRESS_WITH_RELAY)
    assert call("decodeReference", address["code"]) == address
    note = call("decodeReference", EVENT_WITH_RELAYS)
    assert note["code"].startswith("note1")
    assert call("decodeReference", note["code"]) == note


def test_any_single_character_error_in_a_code_is_detected():
    broken = [
        (ALICE[:at] + ("q" if ALICE[at] != "q" else "p") + ALICE[at + 1 :],)
        for at in range(len("npub1"), len(ALICE))
    ]
    assert call_each("decodeReference", *broken) == [None] * len(broken)


def test_unusable_codes_are_refused():
    encoded = call_each(
        "encodeBech32",
        ("npub", [0] * 31),
        ("npub", [0] * 33),
        ("nprofile", []),
        ("nprofile", [0]),
        ("nprofile", [0, 32, *[1] * 31]),
        ("nevent", [1, 1, 65]),
        ("naddr", [0, 1, 97, 2, 32, *[1] * 32]),
        ("naddr", [0, 1, 255, 2, 32, *[1] * 32, 3, 4, 0, 0, 0, 1]),
        ("naddr", [0, 1, 97, 2, 31, *[1] * 31, 3, 4, 0, 0, 0, 1]),
        ("naddr", [0, 1, 97, 2, 32, *[1] * 32, 3, 4, 0, 1, 0, 0]),
        ("nrelay", [0, 32, *[1] * 32]),
    )
    others = [SECRET_KEY, "", "1", "npub1", "npub1qqqqqq", ALICE[:-1], ALICE[:-1] + "W", "あ1" * 40]
    cases = [(code,) for code in [*encoded, *others]]
    assert call_each("decodeReference", *cases) == [None] * len(cases)


def test_a_code_with_nonzero_padding_is_refused():
    decode_words = """(words) => {
      const sum = bech32Checksum("npub", [...words, 0, 0, 0, 0, 0, 0]) ^ 1;
      const check = [25, 20, 15, 10, 5, 0].map((shift) => (sum >>> shift) & 31);
      return decodeBech32("npub1" + [...words, ...check].map((word) => BECH32_CHARS[word]).join(""));
    }"""
    zeros = [0] * 52
    padded, dirty, too_long = call_each(
        decode_words, (zeros,), ([*zeros[:-1], 1],), ([*zeros, 0, 0],)
    )
    assert padded == {"prefix": "npub", "bytes": [0] * 32}
    assert (dirty, too_long) == (None, None)


def test_unknown_records_in_a_code_are_ignored():
    code = call("encodeBech32", "nprofile", [9, 2, 1, 1, 0, 32, *[1] * 32, 200, 0])
    assert call("decodeReference", code)["pubkey"] == "01" * 32


def test_an_event_code_carries_the_relay_the_author_and_the_kind():
    fields = {"id": EVENT_HEX, "pubkey": ALICE_HEX, "kind": 30023}
    code = call("encodeEvent", fields, "wss://relay.example/")
    assert call("decodeBech32", code) == {
        "prefix": "nevent",
        "bytes": [
            *[0, 32, *bytes.fromhex(EVENT_HEX)],
            *[1, 20, *b"wss://relay.example/"],
            *[2, 32, *bytes.fromhex(ALICE_HEX)],
            *[3, 4, 0, 0, 0x75, 0x47],
        ],
    }
    without_relay = call("encodeEvent", fields, "wss://" + "a" * 250)
    assert len(call("decodeBech32", without_relay)["bytes"]) == 34 + 34 + 6


@pytest.mark.parametrize(
    ("text", "shown", "expected"),
    [
        ("", "", {}),
        ("  猫　 写真 ", "猫 写真", {"search": "猫 写真"}),
        ("#Nostr", "#Nostr", {"#t": ["Nostr", "nostr"]}),
        ("＃写真 #猫", "#写真 #猫", {"#t": ["写真"]}),
        ("# ##a", "# ##a", {"search": "# ##a"}),
        (ALICE, ALICE, {"authors": [ALICE_HEX]}),
        (f"nostr:{ALICE_WITH_RELAYS}", ALICE, {"authors": [ALICE_HEX]}),
        (f"@{ALICE} {BOB} {ALICE}", f"{ALICE} {BOB} {ALICE}", {"authors": [ALICE_HEX, BOB_HEX]}),
        (f"{BOB_HEX.upper()} 猫", f"{BOB_HEX} 猫", {"authors": [BOB_HEX], "search": "猫"}),
        ("language:ja include:spam 猫", "language:ja include:spam 猫", None),
        ("npub1 note1abc nsec1 とは", "npub1 note1abc nsec1 とは", None),
        ("https://example.com/#a", "https://example.com/#a", None),
        ("a\u202eb\u0000c", "abc", {"search": "abc"}),
    ],
)
def test_input_is_turned_into_a_filter(text: str, shown: str, expected: dict[str, Any] | None):
    query = call("parseQuery", text)
    assert (query["problem"], query["target"], query["text"]) == ("", None, shown)
    conditions = {"search": shown} if expected is None else expected
    assert call("listFilter", query) == {"kinds": [1]} | conditions


def test_dates_cover_whole_days_in_the_time_zone_of_the_reader():
    first_of_december_in_tokyo = 1_796_050_800
    query = call("parseQuery", "Since:2026/12/1 猫 until:2026-12-01")
    assert query["text"] == "since:2026-12-01 猫 until:2026-12-01"
    assert call("listFilter", query) == {
        "kinds": [1],
        "search": "猫",
        "since": first_of_december_in_tokyo,
        "until": first_of_december_in_tokyo + DAY - 1,
    }
    assert call("readDate", "1970-01-01")["since"] == 0


def test_date_fields_replace_only_their_own_condition():
    assert call_each(
        "replaceDate",
        ("", "since", "2026-12-01"),
        ("猫 since:x UNTIL:2026-1-1", "until", "2026-12-31"),
        ("since:2026-12-01 猫", "since", ""),
    ) == ["since:2026-12-01", "猫 since:x until:2026-12-31", "猫"]


def test_an_event_code_is_a_query_for_that_event():
    note = call("encodeNote", EVENT_HEX)
    for text in [note, f"nostr:{note}", f" {note.upper()} "]:
        query = call("parseQuery", text)
        assert (query["text"], query["target"]) == (note, {"ids": [EVENT_HEX]}), text
        assert not query["mayBeKey"]
    query = call("parseQuery", ADDRESS_WITH_RELAY)
    assert query["target"]["#d"] == ["18ff5416"]


def test_a_lone_hex_value_is_looked_up_as_an_event_that_may_be_a_key():
    query = call("parseQuery", EVENT_HEX.upper())
    assert (query["target"], query["mayBeKey"]) == ({"ids": [EVENT_HEX]}, True)
    assert query["authors"] == [EVENT_HEX]


@pytest.mark.parametrize(
    ("text", "problem"),
    [
        (SECRET_KEY, "秘密鍵"),
        (f"猫 nostr:{SECRET_KEY.upper()}", "秘密鍵"),
        ("ncryptsec1" + "q" * 100, "秘密鍵"),
        (SECRET_KEY[:20] + "\u200e" + SECRET_KEY[20:], "秘密鍵"),
        (ALICE[:-1] + "q", "読み取れません"),
        ("since:2026-02-30", "読み取れません"),
        ("since:2026-13-01", "読み取れません"),
        ("since:1969-12-31", "読み取れません"),
        ("until:", "読み取れません"),
        ("since:2026-01-01 since:2026-01-02", "読み取れません"),
        ("since:2026-12-02 until:2026-12-01", "開始日"),
        (f"猫 {EVENT_WITH_RELAYS}", "組み合わせ"),
        (f"{EVENT_WITH_RELAYS} 猫", "組み合わせ"),
        ("猫" * 501, "500 文字以内"),
    ],
)
def test_unusable_input_is_explained_and_not_kept(text: str, problem: str):
    query = call("parseQuery", text)
    assert problem in query["problem"]
    assert (query["text"], query["label"], query["target"]) == ("", "", None)
    assert query["authors"] == query["words"] == query["tags"] == []


def test_content_is_split_into_text_and_verified_links():
    note = call("encodeNote", EVENT_HEX)
    text = f"a nostr:{ALICE_WITH_RELAYS}さん、@{BOB} と {note} #猫 ＃Cat #犬"
    parts = split_content(text)
    links = [part for part in parts if isinstance(part, dict)]
    assert [link["code"] for link in links] == [ALICE, BOB, note]
    assert [link.get("pubkey") for link in links] == [ALICE_HEX, BOB_HEX, None]
    assert [part for part in parts if isinstance(part, str)] == [
        "a ",
        "さん、",
        " と ",
        " #猫 ＃Cat #犬",
    ]


def test_only_hashtags_in_the_tags_of_the_event_become_links():
    parts = split_content("#猫 ＃Cat #犬", "猫", "cat")
    assert [part if isinstance(part, str) else part["code"] for part in parts] == [
        "#猫",
        " ",
        "#Cat",
        " #犬",
    ]


@pytest.mark.parametrize(
    ("text", "addresses"),
    [
        ("(https://ok.example/a_(b)).", ["https://ok.example/a_(b)"]),
        ("HTTP://ok.example/、次", ["http://ok.example/"]),
        ("https://user@ok.example/ https://:pw@ok.example/ https://", []),
        ("javascript:alert(1) data:text/html,x file:///a ftp://a.example/", []),
        (f"https://ok.example/{ALICE}", [f"https://ok.example/{ALICE}"]),
        ("https://ok.example/" + "a" * 3000, []),
        (f"nostr:{SECRET_KEY} nostr:{ALICE[:-1]}q", []),
    ],
)
def test_only_web_addresses_and_valid_codes_become_links(text: str, addresses: list[str]):
    parts = split_content(text)
    links = [part for part in parts if isinstance(part, dict)]
    assert [link["address"] for link in links] == addresses
    shown = "".join(part if isinstance(part, str) else part["label"] for part in parts)
    assert shown == text


def test_a_link_cut_by_folding_is_not_a_link():
    for text in ["a https://ok.example/abc", f"a {ALICE}"]:
        assert split_content(text, is_cut=True) == [text]
        assert len(split_content(text)) == 2


def test_the_number_of_links_in_one_post_is_limited():
    text = "https://ok.example/ " * 1000
    parts = split_content(text)
    assert sum(isinstance(part, dict) for part in parts) == 200
    assert isinstance(parts[-1], str)


def test_long_content_is_folded_without_splitting_a_character():
    assert call_each("foldedLength", ("短い",), ("a" * 601,), ("a\n" * 30,)) == [2, 600, 23]
    assert call("(count) => foldedLength('a' + '😀'.repeat(count))", 400) == 599


def test_malformed_events_are_dropped():
    broken = [
        {"id": "x"},
        {"id": [EVENT_HEX]},
        {"pubkey": None},
        {"created_at": -1},
        {"created_at": 1.5},
        {"created_at": 253_402_300_800},
        {"created_at": 10**30},
        {"kind": "1"},
        {"kind": 65536},
        {"kind": -1},
        {"tags": None},
        {"tags": {}},
        {"tags": [None]},
        {"tags": [["e", 1]]},
        {"content": 5},
        {"content": "a" * 131_073},
    ]
    values = [None, "x", 1, [], {}, *(event(**change) for change in broken)]
    assert call_each("readEvent", *((value,) for value in values)) == [None] * len(values)
    read = call("readEvent", event(tags=[[], ["e"]], created_at=253_402_300_799))
    assert (read["createdAt"], read["tags"]) == (253_402_300_799, [[], ["e"]])


def test_the_parent_is_the_reply_then_the_root_then_the_last_unmarked_reference():
    first, second, third = ("1" * 64, "2" * 64, "3" * 64)
    cases = [
        ([["e", first, "", "root"], ["e", second, "", "reply", ALICE_HEX]], second, ALICE_HEX),
        ([["e", first, "", "root"], ["e", third, "", "mention"]], first, ""),
        ([["e", first], ["e", second], ["e", third]], third, ""),
        ([["e", first], ["e", third, "", "mention"]], first, ""),
        ([["e", first, "", "root", "x"], ["e", "x", "", "reply"]], first, ""),
    ]
    for tags, parent, pubkey in cases:
        assert call("parentOf", event(tags=tags)) == {"id": parent, "pubkey": pubkey}
    for tags in [[], [["e"]], [["q", first]], [["e", first, "", "mention"]]]:
        assert call("parentOf", event(tags=tags)) is None
    assert call("parentOf", event(kind=6, tags=[["e", first, "wss://relay.example"]]))
    assert call("parentOf", event(kind=7, tags=[["e", first]])) is None


def test_content_warning_is_read_with_and_without_a_reason():
    assert call_each(
        "warningOf",
        (event(),),
        (event(tags=[["content-warning"]]),),
        (event(tags=[["content-warning", " ネタ\u202eバレ\n "]]),),
        (event(tags=[["content-warning", "a" * 1000]]),),
    ) == [None, "", "ネタバレ", "a" * 300]


def test_only_a_clear_completeness_hint_is_used():
    hints = [["finish"], ["more"], ["auth", "finish", "later"]]
    assert call_each("completenessIn", *((hint,) for hint in hints)) == ["finish", "more", "finish"]
    unclear = [None, [], ["auth"], ["FINISH"], ["finish", "more"], [["finish"]], "finish"]
    objects = [{"finish": True}, {"0": "finish", "length": 1}, True, 1]
    answers = call_each("completenessIn", *((hint,) for hint in [*unclear, *objects]))
    assert answers == ["unknown"] * len(answers)


def test_only_a_restricted_address_leaves_the_rest_of_the_relay_readable():
    refused = "auth-required: this relay only serves authenticated users"
    address = {"kinds": [30078], "authors": [ALICE_HEX], "#d": ["app"]}
    assert call_each(
        "refusesAllReading",
        ({"kinds": [1]}, refused),
        ({"kinds": [0], "authors": [ALICE_HEX]}, refused),
        ({"ids": [EVENT_HEX]}, refused),
        (address, refused),
        ({"kinds": [1]}, "error: auth-required: try later"),
        ({"kinds": [1]}, "rate-limited: too many requests"),
    ) == [True, True, True, False, False, False]


def test_all_wanted_hashtags_are_required():
    tagged = event(tags=[["t", "Cat"], ["t", "猫"]])
    assert call_each(
        "hasAllTags",
        (tagged, []),
        (tagged, ["cat"]),
        (tagged, ["CAT", "猫"]),
        (tagged, ["猫", "犬"]),
    ) == [True, True, True, False]


def test_names_are_one_line_without_direction_controls():
    assert call_each(
        "cleanText",
        ("a\u202e\n b\u0000", 50),
        ("\u200b\u2060", 50),
        ("😀" * 10, 3),
        (["a"], 50),
        (None, 50),
    ) == ["a b", "", "😀" * 3, "", ""]


def test_the_explanation_of_an_empty_result_matches_the_conditions():
    empty, words, tags = (call("parseQuery", text) for text in ["", "猫", "#猫 since:2026-12-01"])
    explained = call_each("describeEmpty", (empty,), (words,), (tags,))
    assert explained[0] == "まだ投稿はありません。"
    assert "ひらがなとカタカナは区別" in explained[1] and "期間" not in explained[1]
    assert "# を外して" in explained[2] and "期間" in explained[2]
