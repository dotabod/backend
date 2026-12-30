"""Records what the Python recognition does with made-up screens, for the ports to compare with.

    python tests/port_cases/record.py            writes packages/vision-rs/data
    python tests/port_cases/record.py --check    runs Python again and compares

Run it where the service's Python packages and Tesseract are installed, as in its image.
All images are PNG files of 8-bit pixels. Paths in the JSON files are relative to the folder.
"""

import json
import os
import re
import shutil
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
SOURCE = HERE.parents[1] / "src"
DATA = HERE.parents[2] / "vision-rs" / "data"

# What this script writes. Other recorders keep their cases in the same folder.
OWN = ("ops", "glyphs", "text", "portraits", "screens")
SCORE_TOLERANCE = 0.0005
CONFIDENCE_TOLERANCE = 0.1


def load_python(work):
    """Imports the service from a copy, because it writes files beside itself and in `cwd`."""
    package = work / "src"
    shutil.copytree(SOURCE, package, ignore=shutil.ignore_patterns("__pycache__", "logs", "temp"))
    os.chdir(work)
    sys.path[:0] = [str(package), str(HERE)]
    os.environ["LOG_LEVEL"] = "CRITICAL"
    # What `process_media` sets for every request.
    for name in ("ADD_BORDER", "APPLY_BLUR", "EXTRACT_RANK_BANNERS", "OCR_RANKS",
                 "EXTRACT_PLAYERS"):
        os.environ[name] = "1"

    import logging
    logging.disable(logging.CRITICAL)
    import dota_hero_detection
    import frames
    import stream_utils
    return dota_hero_detection, stream_utils, frames


class Recorder:
    def __init__(self, out, detector, streams, frames):
        import cv2
        import numpy as np

        self.cv2, self.np = cv2, np
        self.out, self.d, self.streams, self.f = out, detector, streams, frames

    def png(self, name, image):
        path = self.out / name
        path.parent.mkdir(parents=True, exist_ok=True)
        assert self.cv2.imwrite(str(path), image, [self.cv2.IMWRITE_PNG_COMPRESSION, 9])
        return name

    def json(self, name, value):
        text = json.dumps(value, ensure_ascii=False, separators=(",", ":"),
                          default=lambda item: item.item())
        (self.out / name).write_text(text + "\n", encoding="utf-8")

    # Image operations.

    def noise(self, seed, width, height, channels=3):
        """Smooth shapes with noise on top, so that every weight of a filter matters."""
        rng = self.np.random.RandomState(seed)
        base = self.cv2.resize(self.f.portrait(seed), (width, height))
        if channels == 1:
            base = self.cv2.cvtColor(base, self.cv2.COLOR_BGR2GRAY)
        jitter = rng.randint(-40, 41, size=base.shape)
        return self.np.clip(base.astype(int) + jitter, 0, 255).astype(self.np.uint8)

    def ops(self):
        cv2, np = self.cv2, self.np
        cases = []

        def case(op, source, result, **arguments):
            index = len(cases)
            cases.append({"op": op, **arguments,
                          "input": self.png(f"ops/{index:02d}_in.png", source),
                          "output": self.png(f"ops/{index:02d}_out.png", result)})

        for seed, size, to, channels in [
            (1, (50, 40), (128, 72), 3), (2, (109, 87), (128, 72), 3),
            (3, (256, 144), (128, 72), 3), (4, (60, 35), (128, 72), 3),
            (5, (37, 23), (91, 17), 3), (6, (200, 120), (73, 41), 3),
        ]:
            source = self.noise(seed, *size, channels)
            case("resize_linear", source, cv2.resize(source, to))
        for seed, size in [(7, (37, 13)), (8, (124, 26)), (9, (61, 22))]:
            source = self.noise(seed, *size)
            case("resize_cubic", source,
                 cv2.resize(source, None, fx=4, fy=4, interpolation=cv2.INTER_CUBIC), factor=4)
        for seed, size, to in [(10, (64, 36), (96, 54)), (11, (100, 60), (150, 90)),
                               (12, (96, 54), (64, 36)), (13, (85, 48), (128, 72))]:
            source = self.noise(seed, *size)
            case("resize_lanczos4", source,
                 cv2.resize(source, to, interpolation=cv2.INTER_LANCZOS4))
        for seed, size in [(14, (128, 72)), (15, (7, 3))]:
            source = self.noise(seed, *size)
            case("gaussian5", source, cv2.GaussianBlur(source, (5, 5), 0))

        source = self.noise(16, 124, 26)
        gray = cv2.cvtColor(source, cv2.COLOR_BGR2GRAY)
        case("gray", source, gray)
        ramp = np.arange(256, dtype=np.uint8).reshape(16, 16)
        case("adjust_levels", ramp, self.d.adjust_levels(ramp, 80, 220, 3.0))
        case("threshold", ramp, cv2.threshold(ramp, 150, 255, cv2.THRESH_BINARY)[1])
        case("threshold_inverted", ramp,
             cv2.threshold(ramp, 150, 255, cv2.THRESH_BINARY_INV)[1])
        case("invert", ramp, cv2.bitwise_not(ramp))
        case("brighten", ramp, cv2.convertScaleAbs(ramp, alpha=1.5, beta=0))

        # Every combination of 18 levels of each channel.
        levels = np.array(list(range(0, 256, 15)), np.uint8)
        grid = np.stack(np.meshgrid(levels, levels, levels, indexing="ij"), -1)
        grid = grid.reshape(len(levels) * len(levels), len(levels), 3)
        case("hsv", grid, cv2.cvtColor(grid, cv2.COLOR_BGR2HSV))
        for source in (grid, self.noise(17, 96, 54)):
            lab = cv2.cvtColor(source, cv2.COLOR_BGR2LAB)
            case("lab_round_trip", source, cv2.cvtColor(lab, cv2.COLOR_LAB2BGR))

        for seed, x, skew in [(18, 12, 5), (19, 70, -5), (20, 3, 5), (21, 131, -5)]:
            source = self.noise(seed, 200, 40)
            quad = [[x, 5], [x + 60, 5], [x + 60 + skew, 40], [x + skew, 40]]
            corners = [[0, 0], [60, 0], [60, 35], [0, 35]]
            matrix = cv2.getPerspectiveTransform(np.float32(quad), np.float32(corners))
            result = cv2.warpPerspective(source, matrix, (60, 35), flags=cv2.INTER_LINEAR,
                                         borderMode=cv2.BORDER_CONSTANT, borderValue=0)
            case("warp_perspective", source, result, quad=quad, corners=corners,
                 matrix=matrix.ravel().tolist())

        floats = []
        for seed, size in [(22, (60, 30)), (23, (9, 5))]:
            source = self.noise(seed, *size, 1)
            blurred = cv2.GaussianBlur(source.astype(np.float32), (0, 0), 4.0)
            floats.append({"input": self.png(f"ops/float{seed}.png", source), "sigma": 4.0,
                           "output": [round(float(v), 5) for v in blurred.ravel()]})

        self.json("ops.json", {"images": cases, "gaussian_float": floats,
                               "match": self.matches()})

    def matches(self):
        """`cv2.matchTemplate` as the detector uses it: a 128x72 picture in a bordered one."""
        cv2, np = self.cv2, self.np
        pictures = [self.noise(30, 128, 72), self.noise(31, 128, 72),
                    cv2.resize(self.f.portrait(32), (128, 72))]
        shifted = np.roll(pictures[0], (7, -11), axis=(0, 1))
        dim = (pictures[2] // 3).astype(np.uint8)
        black = np.zeros((72, 128, 3), np.uint8)
        flat = np.full((72, 128, 3), (40, 90, 200), np.uint8)
        pictures += [shifted, dim, black, flat]
        names = [self.png(f"ops/match{i}.png", picture) for i, picture in enumerate(pictures)]
        cases = []
        for slot, icon in enumerate(pictures):
            for index, portrait in enumerate(pictures):
                bordered = cv2.copyMakeBorder(portrait, 20, 20, 20, 20, cv2.BORDER_CONSTANT,
                                              value=[0, 0, 0])
                scores = {}
                for method, flag in (("correlation", cv2.TM_CCORR_NORMED),
                                     ("coefficient", cv2.TM_CCOEFF_NORMED)):
                    result = cv2.matchTemplate(bordered, icon, flag)
                    scores[method] = cv2.minMaxLoc(result)[1]
                cases.append({"icon": names[slot], "portrait": names[index], **scores})
        return cases

    # The rank font.

    def glyphs(self):
        from glyph_matcher import GlyphMatcher

        np = self.np
        matcher = GlyphMatcher(self.d._RADIANCE_FONT, self.d._RANK_FONT_SIZE)
        templates = []
        for text in [*self.d._RANK_LABELS, *"0123456789"]:
            patch, dx, dy = matcher.template(text)
            pixels = np.rint(patch * 255).astype(np.uint8)
            templates.append({
                "text": text, "dx": dx, "dy": dy,
                "patch": self.png(f"glyphs/{len(templates):02d}.png", pixels),
                "advance": matcher.advance(text if len(text) == 1 else text + " "),
            })

        labels = ["Rank 1", "Rank 7", "Rank 11", "Rank 30", "Rank 61", "Rank 74", "Rank 111",
                  "Rank 170", "Rank 500", "Rank 988", "Rank 999", "Rank 1 000", "Rank 1 113",
                  "Rank 2 499", "Rank 2 726", "Rank 3 761", "Rank 4 812", "Rank 5 000",
                  "Rank 5000", "Rank 2499", "Rank 5 001", "Rank: 45", "Ранг 812",
                  "Ранг: 3 761", "Ранг: 2", "Ранг 2 726", "Rank", "12", "Level 25", ""]
        reads = []
        for index, label in enumerate(labels):
            image = self.f._gradient(150, 56, (64, 46, 88), (30, 22, 40))
            # Vary where the text starts, so that rounding the pen is covered.
            x, y = 30 + index % 5, 18 + index % 3
            if label:
                self.f._text(image, (x, y), label, 13, (0x9B, 0x7B, 0x77))
            if index % 4 == 3:
                image = self.noise_over(image, index, 6)
            box = [x - 2 + index % 3, y - 1, x + 46, y + 17]
            reads.append({"image": self.png(f"glyphs/read{index:02d}.png", image), "box": box,
                          "label": label, "rank": self.d._read_rank_font_exact(image, *box)})
        self.json("glyphs.json", {"templates": templates, "space": matcher.advance(" "),
                                  "reads": reads})

    def noise_over(self, image, seed, amount):
        rng = self.np.random.RandomState(seed)
        noise = rng.randint(-amount, amount + 1, size=image.shape)
        return self.np.clip(image.astype(int) + noise, 0, 255).astype(self.np.uint8)

    # Text that comes out of Tesseract.

    def text(self):
        d = self.d
        top_bar = []
        for text in ["Rank 30", "Rank30", "rank 3 761", "Ранг 2 726", "ранг: 812", "ан 45",
                     "РАНГ 12", "Rang 100", "an 5", "ann 17", "aan 23", "k 45", "45", "Rank",
                     "Rank 5000", "Rank 5001", "Rank 0", "Rank 007", "Rank 12345", "Rank 3 7611",
                     "Rank 1 2 3", "xx Rank 9 yy 10", "рaнk 7", "Rank\n42", "Rank  8",
                     "Ran 8", "Pahr 6", "", "   "]:
            for confidence in (0.0, 9.9, 10.0, 87.5):
                top_bar.append({"text": text, "confidence": confidence,
                                "rank": d._parse_top_bar_rank(text, confidence)})

        banner = self.f.scenery(1)[:15, :73]
        original = d.pytesseract.image_to_string
        ranks = []
        for first, second in [
            ("Rank 30\n\f", None), ("Rank 2 499", None), ("Ранг 3 761", None), ("", "Rank 12"),
            ("\n\f", "  "), ("xyz", "Rank 9"), ("2 499", None), ("12 34 567", None),
            ("Rank 12345", None), ("12345", None), ("Rank", None), ("Rank 0", None),
            ("Rank 000123", None), ("Ran:k. 7,5", None), ("1 2", None), ("a1 b2 c3", None),
            ("Rank 7 Rank 8", None), ("9999", None), ("АНГ 5 001", None), ("5001", None),
            ("Rank\n42", None), ("Rank\t4 2", None), ("kn 4 5 x 6 7", None),
        ]:
            replies = [first, second if second is not None else first]
            d.pytesseract.image_to_string = lambda *_, _replies=replies, **__: _replies.pop(0)
            try:
                rank, shown = d.extract_rank_text(banner)
            finally:
                d.pytesseract.image_to_string = original
            ranks.append({"first": first, "second": second, "rank": rank, "text": shown})

        names = []
        for name in ["Zorvak", "  quartz owl  ", "nine_lives", "Dr. Fennel", "mid-or-feed",
                     "★ Vellum ★", "|Brisket|", "Зорвак", "Дозорный", "José", "Jose\u0301",
                     "½ ² ٣ Ⅻ", "！？—–", "a\u00a0b", "a\tb\nc", "x", "..", "-_-", "()[]{}",
                     "漢字 かな", "👑king👑", "l'amour", "", "Il1|", "ooo", "aa", "ab", "Ab",
                     "12", "1a", "éé", "ẞß", "İi"]:
            cleaned = re.sub(r"[^\w\s\-.]", "", name).strip()
            names.append({"text": name, "cleaned": cleaned,
                          "plausible": d._is_plausible_name(name),
                          "noise": d._looks_like_ocr_noise(name)})

        boxes = []
        for width, height in [(1920, 1080), (1280, 720), (2560, 1440), (1600, 900),
                              (1366, 768)]:
            boxes.append({"width": width, "height": height,
                          "cards": d._compute_draft_name_boxes(width, height),
                          "top_bar_names": d._compute_top_bar_name_boxes(width, height),
                          "top_bar_ranks": d._compute_top_bar_rank_boxes(width, height)})

        self.json("text.json", {"top_bar_ranks": top_bar, "banner_ranks": ranks,
                                "names": names, "boxes": boxes})

    # Whole screens.

    def heroes(self):
        """Writes made-up portraits where the detector loads them from."""
        cv2, f = self.cv2, self.f
        folder = Path("assets") / "dota_heroes"
        folder.mkdir(parents=True, exist_ok=True)
        listed, cases = [], []
        self.portraits = {}
        for hero_id in range(1, 15):
            variants = ["base", "alt1"] if hero_id in (3, 5) else ["base"]
            entry = {"id": hero_id, "name": f"made_up_{hero_id}",
                     "localized_name": f"Made Up {hero_id}", "variants": []}
            files = []
            for variant in variants:
                image = f.portrait(100 + hero_id)
                if variant != "base":
                    cv2.circle(image, (110, 40), 22, (30, 200, 240), -1)
                self.portraits[(hero_id, variant)] = image
                path = folder / f"{hero_id}_{variant}.png"
                assert cv2.imwrite(str(path), image)
                entry["variants"].append({"variant": variant, "image_path": str(path)})
                name = self.png(f"portraits/{hero_id}_{variant}.png", image)
                files.append({"variant": variant, "file": name})
            listed.append(entry)
            cases.append({**{k: entry[k] for k in ("id", "name", "localized_name")},
                          "variants": files})
        (folder / "hero_data.json").write_text(json.dumps(listed), encoding="utf-8")
        return cases

    def screens(self):
        """The made-up screens by name, with how the service gets them to 1920x1080."""
        cv2, f = self.cv2, self.f
        p = lambda hero_id, variant="base": self.portraits[(hero_id, variant)]
        ten = [p(i) for i in range(1, 11)]
        latin = ["Zorvak", "Mellowtide", "quartz owl", "Brisket", "nine_lives", "Vellum",
                 "Captain Oat", "Dr. Fennel", "Ruzzle", "Skylark"]
        cyrillic = ["Зорвак", "Тихий омут", "quartz owl", "Борщ", "Дозорный", "Пергамент",
                    "Капитан", "Dr. Fennel", "Ёжик", "Жаворонок"]
        english = ["Rank 30", "Rank 4 812", None, "Rank 111", "Rank 7", "Rank 2 499", None,
                   "Rank 988", "Rank 5000", "Rank 61"]
        russian = ["Ранг 812", "Ранг: 3 761", "Ранг 5", None, "Ранг: 2 726", "Ранг 1 000",
                   "Ранг: 45", None, "Ранг 999", "Ранг: 4 001"]
        mixed = [p(11), p(3), p(3, "alt1"), p(12), p(5), p(13), p(14), p(5), p(1), p(2)]
        strategy = f.strategy_frame(ten, latin, english)

        screens = {
            "strategy": strategy,
            "strategy_russian": f.strategy_frame(
                [p(i) for i in range(5, 15)], cyrillic, russian, seed=7),
            "strategy_covered": f.strategy_frame(
                mixed, latin, english, covered=(1, 6), blank=(9,), seed=8),
            "strategy_clear": f.strategy_frame(mixed, latin, english, seed=9),
            "strategy_duplicate": f.strategy_frame(
                [p(1), p(1), p(2), p(2), p(3), p(3), None, None, p(4), p(4)], seed=10),
            "strategy_no_bars": f.strategy_frame(ten, latin, color_bars=False),
            "strategy_720p": cv2.resize(strategy, (1280, 720), interpolation=cv2.INTER_AREA),
            "all_pick": f.all_pick_frame(latin, english),
            "all_pick_russian": f.all_pick_frame(cyrillic, russian, seed=12),
            "all_pick_half": f.all_pick_frame(latin[:5], english[:5], seed=13),
            "draft": f.draft_frame(latin[:8], ("Ruzzle", "Skylark")),
            "draft_cyrillic": f.draft_frame(
                cyrillic[:6] + [None, "Ёжик"], ("Жаворонок", None), seed=14),
            "in_game": f.in_game_frame(ten),
            "in_game_partial": f.in_game_frame(mixed, blank=(0, 4, 8), seed=15),
            "scenery": f.scenery(21),
            "preparing": f.message_frame("Preparing your stream"),
            "starting_soon": f.message_frame("Starting soon", (40, 90, 40)),
            "welcome": f.message_frame("Welcome back", (40, 90, 40)),
            "dark": f.flat_frame((12, 10, 9)),
            "purple": self.purple(),
            "small": strategy[:100, :1400],
        }
        return screens

    def purple(self):
        """Varied enough to pass the dark and uniform checks, and a quarter purple."""
        image = self.f.scenery(22)
        image[:300] = (200, 40, 120)
        return image

    def full_size(self, name, image):
        if name.endswith("_720p"):
            return self.cv2.resize(image, (1920, 1080), interpolation=self.cv2.INTER_LANCZOS4)
        return image

    def recognition(self, image, path):
        """Every function of recognition on one screen."""
        d = self.d
        score, colors = d.detect_hero_color_bars(path, d.expected_colors)
        heroes = d.process_frame_for_heroes(path)
        d._DRAFT_NAMES_CACHE.clear()
        is_draft = d.isFrameDraft(image)
        names, layout = d._read_draft_names(image)
        return {
            "color_bars": {"match_score": score, "colors": colors or None},
            "heroes": heroes,
            "players": d.build_players_from_heroes(heroes),
            "valid_hud": d.is_valid_hud(heroes),
            "captains": d.extract_team_captains_from_frame(path),
            "draft_names": {"names": names, "layout": layout},
            "draft": d.processDraft(image) if is_draft else None,
            "pick_screen": d._read_pick_screen_roster(path),
            "in_game": d.process_frame_for_in_game_heroes(path),
            "preparing": self.streams.is_preparing_screen(image),
        }

    def whole(self):
        heroes = self.heroes()
        screens, paths = [], {}
        for name, image in self.screens().items():
            file = self.png(f"screens/{name}.png", image)
            full = self.full_size(name, image)
            paths[name] = str(self.out / file)
            if full is not image:
                paths[name] = str(Path(f"{name}.png").resolve())
                assert self.cv2.imwrite(paths[name], full)
            screens.append({"name": name, "image": file, "resize": full is not image,
                            **self.recognition(full, paths[name])})

        debug = [{"screen": name, "heroes": self.d.process_frame_for_heroes(paths[name],
                                                                           debug=True)}
                 for name in ("strategy", "strategy_covered", "strategy_russian")]

        best = []
        for names in (["scenery", "strategy_no_bars", "strategy", "scenery"],
                      ["strategy_russian", "strategy", "dark"], ["scenery", "dark"], [], ["small"]):
            found, info = self.d.process_frames_for_heroes([paths[n] for n in names])
            best.append({"screens": names, "frame_index": info["frame_index"],
                         "match_score": info["match_score"],
                         "colors": info["detected_colors"] or None, "heroes": len(found)})

        rescans = []
        for first, extra in (("strategy_covered", ["strategy_clear"]),
                             ("strategy_covered", ["scenery", "strategy_covered"]),
                             ("strategy_covered", ["scenery", "strategy_clear", "strategy"]),
                             ("strategy", ["strategy_clear"])):
            for debug_flag in (False, True):
                before = self.d.process_frame_for_heroes(paths[first], debug=debug_flag)
                after = self.d.redetect_low_confidence_slots(
                    before, [paths[n] for n in extra], debug=debug_flag)
                rescans.append({"screen": first, "extra": extra, "debug": debug_flag,
                                "heroes": after})

        self.json("screens.json", {"heroes": heroes, "screens": screens, "debug": debug,
                                   "best_frame": best, "rescan": rescans})


def record(out, python):
    out.mkdir(parents=True, exist_ok=True)
    recorder = Recorder(out, *python)
    recorder.ops()
    recorder.glyphs()
    recorder.text()
    recorder.whole()


def own_files(root):
    paths = [p for part in OWN for p in (root / part, root / f"{part}.json")]
    paths += [p for part in OWN for p in (root / part).rglob("*")]
    return {p.relative_to(root).as_posix() for p in paths if p.is_file()}


def differences(old, new, where="", key=""):
    if isinstance(old, dict) and isinstance(new, dict) and old.keys() == new.keys():
        for name in old:
            yield from differences(old[name], new[name], f"{where}.{name}", name)
    elif isinstance(old, list) and isinstance(new, list) and len(old) == len(new):
        for index, (a, b) in enumerate(zip(old, new)):
            yield from differences(a, b, f"{where}[{index}]", key)
    elif isinstance(old, float) and isinstance(new, float):
        tolerance = CONFIDENCE_TOLERANCE if "confidence" in key else SCORE_TOLERANCE
        if abs(old - new) > tolerance:
            yield f"{where}: {old} != {new}"
    elif old != new or type(old) is not type(new):
        yield f"{where}: {str(old)[:80]} != {str(new)[:80]}"


def check(fresh):
    import cv2
    import numpy as np

    problems = []
    names, new_names = own_files(DATA), own_files(fresh)
    problems += [f"only committed: {n}" for n in sorted(names - new_names)]
    problems += [f"only recorded now: {n}" for n in sorted(new_names - names)]
    for name in sorted(names & new_names):
        if name.endswith(".json"):
            old, new = (json.loads((root / name).read_text(encoding="utf-8"))
                        for root in (DATA, fresh))
            problems += [f"{name}{d}" for d in differences(old, new)]
        else:
            old, new = (cv2.imread(str(root / name), cv2.IMREAD_UNCHANGED)
                        for root in (DATA, fresh))
            if old.shape != new.shape or not np.array_equal(old, new):
                problems.append(f"{name}: different pixels")
    return problems


def main():
    checking = sys.argv[1:] == ["--check"]
    # Production is ARM, where OpenCV has no IPP. On x86, IPP reads some badges differently.
    os.environ["OPENCV_IPP"] = "disabled"
    with tempfile.TemporaryDirectory(prefix="port-cases-") as directory:
        work = Path(directory)
        python = load_python(work)
        if checking:
            record(work / "data", python)
            problems = check(work / "data")
            print("\n".join(problems[:40]) or "Python still gives the recorded results.")
            os.chdir(HERE)
            sys.exit(1 if problems else 0)
        for name in own_files(DATA):
            (DATA / name).unlink()
        record(DATA, python)
        size = sum(p.stat().st_size for p in DATA.rglob("*") if p.is_file())
        print(f"{DATA}: {size / 1e6:.2f} MB")
        os.chdir(HERE)


if __name__ == "__main__":
    main()
