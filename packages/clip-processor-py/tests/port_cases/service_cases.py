"""Records what the Python service does with player names and with the renditions of a live
stream, for the Rust port to compare with.

    python tests/port_cases/service_cases.py            writes align.json and streams.json
    python tests/port_cases/service_cases.py --check    runs Python again and compares

Both files are in packages/vision-rs/data.

Run it where the service's Python packages are installed, as in its image.
"""

import copy
import difflib
import json
import os
import random
import shutil
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

HERE = Path(__file__).resolve().parent
SOURCE = HERE.parents[1] / "src"
DATA = HERE.parents[2] / "vision-rs" / "data"

# Attributes of a rendition, and the values that are tried for each. None leaves it out.
RENDITIONS = {
    "RESOLUTION": [None, "1920x1080", "1280x720", "852x480", "1080x1920"],
    "FRAME-RATE": [None, "30.000", "60.000", "59.940", "29.970", "31"],
    "STABLE-VARIANT-ID": [None, None, "1080p60", "720p60", "720p30", "480p30", "chunked",
                          "audio_only", "Audio_Only", "1080p60-2", "1080p60_alt", "160p"],
    "IVS-GROUPS": [None, None, None, "portrait", "Portrait", "landscape"],
    "BANDWIDTH": ["500", "128000", "3000000", "8000000"],
}

NAMES = [
    "Morning Star", "Star Morning", "QuietFox", "Quiet", "Blue Lantern", "Lantern Blue Co",
    "kappa junior", "Northwind", "North", "1 Paper Crane", "2 Paper", "DarkHarbor",
    "Dark Harbor", "sunflower", "Sunf1ower", "Iron Kettle", "MapleRoad", "MapleRoacl",
    "Северный Ветер", "Ветер Северный", "Медведь", "Medved", "Ночной Дозор", "Снегирь",
    "Ледокол", "Jürgen", "Jurgen", "Ёжик", "ежик", "éclair", "ﬁsh", "Ｗｉｄｅ", "龍の騎士",
    "龍", "ab", "a b", "x", "---", "", "  padded  ", "Team Liquid", "Liquid.Team", "٣ الفارس",
    "नमस्ते", "①②③",
]


def load_python(work):
    package = work / "src"
    shutil.copytree(SOURCE, package, ignore=shutil.ignore_patterns("__pycache__", "logs", "temp"))
    os.chdir(work)
    sys.path[:0] = [str(work), str(package)]
    os.environ.update(RUN_LOCALLY="true", LOG_LEVEL="CRITICAL")
    import logging
    logging.disable(logging.CRITICAL)
    import api_server
    return api_server


def mangle(rng, name):
    """A name as OCR might read it a second time."""
    characters = list(name)
    for _ in range(rng.randint(0, 3)):
        if not characters:
            break
        at = rng.randrange(len(characters))
        change = rng.randrange(4)
        if change == 0:
            del characters[at]
        elif change == 1:
            characters.insert(at, rng.choice("abcde1 .ао"))
        elif change == 2:
            characters[at] = rng.choice("abcde1 .ао")
        else:
            characters[at] = characters[at].swapcase()
    return "".join(characters)


def align(api, result, draft):
    """What `process_clip_request` does with a result and the draft of its match."""
    result = copy.deepcopy(result)
    order = draft.get("draft_player_order")
    if not order:
        return result
    players = result.get("players") or []
    mapping, _ = api._align_players_with_draft(players, order)
    mapping, reordered = api._refine_alignment_with_captains_and_leftovers(
        mapping, players, order, draft_info=draft, strategy_captains=result.get("captains"))
    for di, ci in mapping.items():
        result["players"][ci]["player_id"] = di
        if "heroes" in result and ci < len(result["heroes"]):
            result["heroes"][ci]["player_id"] = di
    result["draft_alignment"] = {"mapping": mapping, "players_reordered": reordered,
                                 "draft_player_order": order}
    return result


def record(api):
    rng = random.Random(7)
    ratios = []
    pairs = [(a, b) for a in NAMES for b in NAMES[::7]]
    pairs += [(name, mangle(rng, name)) for name in NAMES for _ in range(4)]
    # Long texts, where difflib starts to ignore common characters.
    pairs += [("ab" * 150, "ab" * 120 + "c" * 30), ("abcdefgh" * 30, "hgfedcba" * 30),
              ("x" * 250 + "needle", "needle" + "y" * 250)]
    for a, b in pairs:
        ratios.append([a, b, difflib.SequenceMatcher(None, a, b).ratio()])

    alignments = []
    for _ in range(220):
        chosen = rng.sample(NAMES, 10)
        players = []
        for index, name in enumerate(chosen):
            player = {"position": index % 5 + 1, "hero_id": index + 1}
            roll = rng.random()
            if roll < 0.85:
                player["player_name"] = name if roll < 0.5 else mangle(rng, name)
            players.append(player)
        order = [mangle(rng, name) if rng.random() < 0.4 else name for name in chosen]
        rng.shuffle(order)
        order = [None if rng.random() < 0.08 else name for name in order]
        result = {"players": players}
        if rng.random() < 0.8:
            result["heroes"] = [{"hero_id": i + 1} for i in range(rng.choice([10, 10, 6]))]
        draft = {"draft_player_order": order, "is_draft": True}
        captains = {"Radiant": rng.choice(chosen), "Dire": rng.choice([None, rng.choice(chosen)])}
        where = rng.randrange(4)
        if where == 0:
            draft["captains"] = captains
        elif where == 1:
            result["captains"] = captains
        elif where == 2:
            draft["captains"] = {}
            result["captains"] = captains
        alignments.append([result, draft, align(api, result, draft)])
    alignments.append([{"players": []}, {"draft_player_order": []}, {"players": []}])
    return {"ratios": ratios, "alignments": alignments}


def record_streams():
    """The rendition that `get_stream_url` picks from made-up master playlists."""
    import streamlink
    from streamlink.plugins.twitch import TwitchHLSStream

    served = {"/media.m3u8": "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\n0.ts\n"}

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            name = self.path if self.path == "/master.m3u8" else "/media.m3u8"
            body = served[name].encode()
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    session = streamlink.Streamlink()
    _, plugin_class, url = session.resolve_url("https://www.twitch.tv/someone")
    master = f"http://127.0.0.1:{server.server_port}/master.m3u8"

    rng = random.Random(11)
    cases = []
    for _ in range(400):
        lines = ["#EXTM3U"]
        for index in range(rng.randint(1, 6)):
            chosen = {key: rng.choice(values) for key, values in RENDITIONS.items()}
            attributes = [f'{key}="{value}"' if key in ("STABLE-VARIANT-ID", "IVS-GROUPS")
                          else f"{key}={value}" for key, value in chosen.items() if value]
            lines += ["#EXT-X-STREAM-INF:" + ",".join(attributes), f"{index}.m3u8"]
        served["/master.m3u8"] = playlist = "\n".join(lines) + "\n"
        plugin = plugin_class(session, url)
        plugin._get_streams = lambda: TwitchHLSStream.parse_variant_playlist(
            session, master, check_streams=True)
        streams = plugin.streams()
        stream = streams.get("1080p60") or streams.get("best")
        cases.append([playlist, stream.url.rsplit("/", 1)[1] if stream else None])
    server.shutdown()
    return cases


def write(name, cases, check):
    text = json.dumps(cases, ensure_ascii=False, separators=(",", ":")) + "\n"
    target = DATA / name
    if not check:
        target.write_text(text, encoding="utf-8", newline="\n")
        print(f"wrote {name}")
    elif target.read_text(encoding="utf-8") != text:
        raise SystemExit(f"{name} differs from what Python does now")
    else:
        print(f"{name} matches")


def main():
    check = "--check" in sys.argv[1:]
    with tempfile.TemporaryDirectory() as work:
        api = load_python(Path(work))
        # Through JSON once, as it would be stored: the keys of the mapping become strings.
        cases = json.loads(json.dumps(record(api), ensure_ascii=False))
        write("align.json", cases, check)
        write("streams.json", record_streams(), check)


if __name__ == "__main__":
    main()
