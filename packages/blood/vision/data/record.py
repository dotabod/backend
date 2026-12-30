"""Writes cases.json: what the Python service does, for the Blood tests to repeat.

    cd packages/clip-processor-py
    RUN_LOCALLY=true python ../blood/vision/data/record.py > ../blood/vision/data/cases.json
"""

import difflib
import json
import logging
import os
import random
import sys
from urllib.parse import urlparse

from streamlink.plugins.twitch import Twitch
from werkzeug.exceptions import RequestedRangeNotSatisfiable
from werkzeug.test import EnvironBuilder
from werkzeug.wrappers import Request, Response

logging.disable(logging.CRITICAL)
sys.path.insert(0, os.getcwd())

from src import api_server, clip_utils, dota_heroes, postgresql_client  # noqa: E402

PARTS = [
    "Team", "Liquid", "OG", "Secret", "Miracle", "miracle-", "Topson", "ana", "N0tail", "33",
    "7ckngMad", "Puppey", "Арт", "Жора", "Ёлка", "щука", "Юля", "яша", "ΟΔΟΣ", "Σ", "İ",
    "Ｆｕｌｌ", "ﬁsh", "½", "²", "Ⅻ", "é", "e\u0301", "Å", "ß", "ǅ", "漢字", "한글", "ｶﾞ",
    "١٢", "_", "-", ".", "`", "[", "]", "!", "?", "x", "xx", "😀", "\u3000", "\u00a0",
]


def name(rng):
    words = []
    for _ in range(rng.choice([0, 1, 1, 1, 2, 2, 3])):
        words.append("".join(rng.choice(PARTS) for _ in range(rng.choice([1, 1, 2, 3]))))
    return rng.choice([" ", " ", "  ", "\t"]).join(words)


def mangle(rng, text):
    """A misread of a name, as OCR makes them."""
    chars = list(text)
    for _ in range(rng.choice([0, 0, 1, 2, 3])):
        if not chars:
            break
        at = rng.randrange(len(chars))
        kind = rng.choice(["drop", "double", "swap", "replace"])
        if kind == "drop":
            del chars[at]
        elif kind == "double":
            chars.insert(at, chars[at])
        elif kind == "swap" and at + 1 < len(chars):
            chars[at], chars[at + 1] = chars[at + 1], chars[at]
        else:
            chars[at] = rng.choice("abcdeo0lI1 ")
    text = "".join(chars)
    words = text.split(" ")
    if rng.random() < 0.2:
        rng.shuffle(words)
    return " ".join(words)


def alignment(rng):
    players = [name(rng) for _ in range(10)]
    draft = [mangle(rng, player) if rng.random() < 0.85 else name(rng) for player in players]
    rng.shuffle(draft)
    draft = draft[: rng.choice([10, 10, 10, 9, 5])]
    captains = [rng.choice([None, rng.choice(players)]) for _ in range(2)]
    rows = [{"player_name": player} for player in players]
    caps = {"Radiant": captains[0], "Dire": captains[1]}
    mapping, _ = api_server._align_players_with_draft(rows, draft)
    mapping, _ = api_server._refine_alignment_with_captains_and_leftovers(
        mapping, rows, draft, {"captains": caps}
    )
    return {
        "players": players,
        "draft": draft,
        "captains": [captain or "" for captain in captains],
        "mapping": [mapping.get(at) for at in range(len(draft))],
    }


def ratio_case(rng, a, b):
    return {"a": a, "b": b, "ratio": difflib.SequenceMatcher(None, a, b).ratio()}


def clip_id_case(url):
    try:
        return {"url": url, "id": clip_utils.extract_clip_id(url), "api": api_server.extract_clip_id(url)}
    except ValueError:
        return {"url": url, "id": None, "api": api_server.extract_clip_id(url)}


def slot(rng, at, partial):
    hero = {"team": "Radiant" if at < 5 else "Dire", "position": at % 5}
    for key, values in [
        ("player_name", [None, "", "Unknown", "Miracle", "x"]),
        ("rank", [None, 0, 1, 500]),
        ("hero_id", [None, 0, 14, 74]),
        ("hero_name", [None, "", "npc_dota_hero_pudge"]),
        ("hero_localized_name", [None, "Pudge"]),
        ("match_score", [0, 0.0, 0.41, 0.93]),
        ("player_id", [None, 3]),
        ("low_confidence", [True, False]),
        ("pick_screen", [True, False]),
    ]:
        if rng.random() > partial:
            hero[key] = rng.choice(values)
    return hero


def merge_case(rng):
    results = []
    for _ in range(rng.choice([1, 2, 2, 3])):
        heroes = [slot(rng, at, 0.3) for at in rng.sample(range(10), rng.choice([0, 3, 10]))]
        results.append({"heroes": heroes} if rng.random() < 0.9 else {})
    merged = postgresql_client.PostgresClient._merge_hero_slots(results)
    return {
        "results": results,
        "heroes": merged,
        "players": postgresql_client.PostgresClient._players_from_heroes(merged),
    }


def error_case(result, only_draft):
    return {
        "result": result,
        "only_draft": only_draft,
        "error": api_server.queue_result_error(result, only_draft),
    }


def query_case(text):
    environ = EnvironBuilder().get_environ()
    environ["QUERY_STRING"] = text
    return {"query": text, "url": Request(environ).args.get("url")}


def integer_case(text):
    try:
        return {"text": text, "integer": str(int(text))}
    except ValueError:
        return {"text": text, "integer": None}


def url_case(url):
    parts = urlparse(url)
    return {"url": url, "scheme": parts.scheme, "netloc": parts.netloc, "path": parts.path}


def condition_case(headers):
    """What Flask answers for a file of ten bytes, last changed at 1000000000.5."""
    response = Response(b"0123456789")
    response.set_etag("tag")
    response.headers["Last-Modified"] = "Sun, 09 Sep 2001 01:46:40 GMT"
    environ = EnvironBuilder(headers=headers).get_environ()
    try:
        response.make_conditional(environ, accept_ranges=True, complete_length=10)
    except RequestedRangeNotSatisfiable:
        return {"headers": headers, "status": 416, "range": None}
    return {"headers": headers, "status": response.status_code, "range": response.headers.get("Content-Range")}


def conditions():
    same, before, after = (f"Sun, 09 Sep 2001 01:46:{second} GMT" for second in (40, 39, 41))
    ranges = [
        "bytes=2-4", "bytes=0-", "bytes=9-9", "bytes=5-99", "bytes=-3", "bytes=-10", "bytes=-11", "bytes=-0",
        "bytes=10-", "bytes=20-30", "bytes=4-2", "bytes=1-2,4-5", "bytes=", "bytes", "items=0-1", " BYTES = 1 - 2 ",
        "bytes=a-b", "bytes=1", "bytes=1-2-3", "bytes=+1-2",
    ]
    cases = [{}] + [{"Range": value} for value in ranges]
    for value in [same, before, after, "yesterday", ""]:
        cases.append({"If-Modified-Since": value})
    for value in ['"tag"', 'W/"tag"', '"other"', '"other", "tag"', "tag", "*", ""]:
        cases.append({"If-None-Match": value})
        cases.append({"If-Match": value})
        cases.append({"Range": "bytes=2-4", "If-Range": value})
    for value in [same, before, after]:
        cases.append({"Range": "bytes=2-4", "If-Range": value})
    cases += [
        {"If-None-Match": '"other"', "If-Modified-Since": same},
        {"Range": "bytes=2-4", "If-None-Match": '"tag"'},
        {"Range": "bytes=2-4", "If-Range": same, "If-None-Match": '"other"'},
    ]
    return [condition_case(headers) for headers in cases]


rng = random.Random(1)
names = [name(rng) for _ in range(300)] + PARTS + ["ΣΑΣ ΣΣ", "ὈΔΥΣΣΕΎΣ", "A\u0345Σ"]
pairs = [(a, mangle(rng, a)) for a in names[:150]] + [
    ("", ""),
    ("a", ""),
    ("", "a"),
    ("abcd", "bcde"),
    ("ab" * 120, "ba" * 110 + "c"),
    ("miracle", "m" * 199 + "iracle" + "z" * 10),
]
urls = [
    "https://clips.twitch.tv/WonderfulWasabi-I2pCrWZFkn_EFiZi",
    "https://clips.twitch.tv/Slug",
    "https://clips.twitch.tv/Slug-",
    "https://clips.twitch.tv/-Slug",
    "https://clips.twitch.tv/a-b-c?x=1",
    "https://clips.twitch.tv/Slug/more",
    "https://clips.twitch.tv/Slug word",
    "https://clips.twitch.tv/clips.twitch.tv/Again",
    "https://clips.twitch.tv//clips.twitch.tv/Again",
    "https://www.twitch.tv/someone/clip/Slug-abc",
    "https://www.twitch.tv/x?clip=Slug-9",
    "https://example.com/a/b/c.mp4?q=1#f",
    "https://example.com",
    "https://example.com/",
    "clips.twitch.tv/",
    "not a url",
    "",
]
results = [
    None,
    {},
    {"error": "Boom"},
    {"error": ""},
    {"players": []},
    {"players": [{"player_name": "a"}], "heroes": []},
    {"is_draft": True, "draft_player_order": ["a"]},
    {"is_draft": True, "draft_player_order": []},
    {"is_draft": False},
    {"heroes": [{"hero_id": 1}]},
    {"heroes": [{}], "players": [{}], "detection_source": "in_game"},
]

json.dump(
    {
        "names": [
            {"name": one, "normal": api_server._normalize_name(one), "words": sorted(set(api_server._normalize_tokens(one)))}
            for one in names
        ],
        "ratios": [ratio_case(rng, a, b) for a, b in pairs],
        "alignments": [alignment(rng) for _ in range(400)],
        "clip_ids": [clip_id_case(url) for url in urls],
        "queries": [query_case(text) for text in [
            "url=a", "x=1&url=b&url=c", "url", "url=", "", "&&url=a+b", "url=a%20b%2", "url=%FF",
            "url=%D0%AF", "ur%6C=1", "url=a;b=c", "url=a=b", "url=%zz",
        ]],
        "flags": [
            {"value": value, "off": api_server.parse_bool_param(value), "on": api_server.parse_bool_param(value, True)}
            for value in [None, "", "1", " TRUE ", "Yes", "y", "on", "0", "False", "no", "N", "off", "2", "\u00a0on"]
        ],
        "integers": [integer_case(text) for text in [
            "12", " 12\n", "+3", "-0", "-007", "1_000", "_1", "1_", "1__0", "١٢", "９", "²", "12a",
            "", "-", "+-1", "0x1", "1.5", "99999999999999999999999",
        ]],
        "urls": [url_case(url) for url in urls + [
            "HTTPS://User@Host:1/A;p?q#f", " https://a/b", "ht\ttp://a/\nb", "//host/path;x",
            "1http://a", "mailto:x@y", "rtmp://h/a;b", "http://[::1]/x",
        ]],
        "weights": [{"name": name, "weight": Twitch.stream_weight(name)[0]} for name in [
            "1080p60", "720p", "720p30", "480p", "160p_alt", "720p60_alt2", "audio_only", "chunked",
            "source", "2500k", "1080p60_portrait", "720p+", "best", "", "720p60_alt", "720p_portrait_alt",
        ]],
        "conditions": conditions(),
        "merges": [merge_case(rng) for _ in range(40)],
        "errors": [error_case(result, only_draft) for result in results for only_draft in (False, True)],
        "titles": [{"tag": tag, "title": tag.replace("_", " ").title()} for tag in [
            "antimage", "queen_of_pain", "keeper_of_the_light", "ABC_def", "x__y", "a1b_c",
            "_lead", "trail_",
        ]],
        "tags": [{"name": text, "tag": dota_heroes.hero_tag_from_internal_name(text)} for text in [
            "npc_dota_hero_axe", "axe", "", "a_npc_dota_hero_b_npc_dota_hero_c",
        ]],
    },
    sys.stdout,
    ensure_ascii=False,
    separators=(",", ":"),
)
print()
