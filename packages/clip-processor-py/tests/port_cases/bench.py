"""Times the Python recognition with as many portraits as the live service has.

    python tests/port_cases/bench.py <folder>

It fills the folder with made-up portraits and screens, which the Rust example `bench` reads
too:  cargo run --release --example bench -- <folder>

Run both with one CPU, as the service has.
"""

import json
import os
import resource
import sys
import tempfile
import time
from pathlib import Path

import record

HEROES = 130
ROUNDS = 10


def write(folder, frames, cv2):
    assets = folder / "assets" / "dota_heroes"
    assets.mkdir(parents=True, exist_ok=True)
    listed, portraits = [], []
    for hero_id in range(1, HEROES + 1):
        entry = {"id": hero_id, "name": f"made_up_{hero_id}",
                 "localized_name": f"Made Up {hero_id}", "variants": []}
        # A third of the heroes have an alternate portrait.
        for variant in ["base", "alt1"] if hero_id % 3 == 0 else ["base"]:
            image = frames.portrait(100 + hero_id + (1000 if variant != "base" else 0))
            portraits.append(image)
            path = assets / f"{hero_id}_{variant}.png"
            assert cv2.imwrite(str(path), image)
            entry["variants"].append(
                {"variant": variant, "image_path": f"assets/dota_heroes/{path.name}"})
        listed.append(entry)
    (assets / "hero_data.json").write_text(json.dumps(listed), encoding="utf-8")

    ten = portraits[::17][:10]
    names = ["Zorvak", "Mellowtide", "quartz owl", "Brisket", "Vellum", "Captain Oat",
             "Dr. Fennel", "Ruzzle", "Skylark", "Тихий омут"]
    ranks = ["Rank 30", "Rank 4 812", None, "Rank 111", "Rank 7", "Rank 2 499", None,
             "Rank 988", "Ранг: 3 761", "Rank 61"]
    screens = {"strategy": frames.strategy_frame(ten, names, ranks),
               "in_game": frames.in_game_frame(ten),
               "all_pick": frames.all_pick_frame(names, ranks),
               "draft": frames.draft_frame(names[:8], (names[8], names[9]))}
    for name, image in screens.items():
        assert cv2.imwrite(str(folder / f"{name}.png"), image)


def cpu_seconds():
    """CPU time of this process and of the Tesseract processes that it started."""
    total = 0.0
    for who in (resource.RUSAGE_SELF, resource.RUSAGE_CHILDREN):
        usage = resource.getrusage(who)
        total += usage.ru_utime + usage.ru_stime
    return total


def measure(name, function, rounds=ROUNDS):
    function()
    walls, before = [], cpu_seconds()
    for _ in range(rounds):
        start = time.perf_counter()
        function()
        walls.append(time.perf_counter() - start)
    cpu = (cpu_seconds() - before) / rounds
    walls.sort()
    print(f"{name:24} median {walls[rounds // 2] * 1000:8.1f} ms   cpu {cpu * 1000:8.1f} ms")


def memory(label):
    status = Path("/proc/self/status").read_text()
    values = {line.split(":")[0]: line.split()[1] for line in status.splitlines()
              if line.startswith(("VmRSS", "VmHWM"))}
    print(f"memory {label}: {int(values['VmRSS']) // 1024} MB now, "
          f"{int(values['VmHWM']) // 1024} MB at most")


def main():
    folder = Path(sys.argv[1]).resolve()
    folder.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as directory:
        detector, streams, frames = record.load_python(Path(directory))
        import cv2

        write(folder, frames, cv2)
        os.chdir(folder)
        memory("after start")
        start = cpu_seconds()
        heroes_data = detector.load_heroes_data()
        detector.load_in_game_templates()
        print(f"loading portraits: cpu {(cpu_seconds() - start) * 1000:.0f} ms, "
              f"{sum(len(h['variants']) for h in heroes_data)} of them")

        images = {name: cv2.imread(f"{name}.png")
                  for name in ("strategy", "in_game", "all_pick", "draft")}
        # A score that no slot can beat, so that only the matching is done.
        unbeatable = {(team, position): 2.0 for team in ("Radiant", "Dire")
                      for position in range(5)}

        def draft(frame):
            detector._DRAFT_NAMES_CACHE.clear()
            assert detector.isFrameDraft(frame)
            return detector.processDraft(frame)

        for ipp in (True, False):
            cv2.ipp.setUseIPP(ipp)
            print(f"-- OpenCV {'with' if ipp else 'without'} IPP")
            measure("colour bars", lambda: detector.detect_hero_color_bars(
                "strategy.png", detector.expected_colors))
            measure("matching, strategy", lambda: detector.process_frame_for_heroes(
                "strategy.png", improve_over=unbeatable))
            measure("strategy panel", lambda: detector.process_frame_for_heroes("strategy.png"))
            measure("matching, in game", lambda: detector.process_frame_for_in_game_heroes(
                None, frame=images["in_game"]))
            measure("draft", lambda: draft(images["draft"]))

            def pick_screen():
                detector._DRAFT_NAMES_CACHE.clear()
                assert detector._read_pick_screen_roster("all_pick.png")

            measure("all pick screen", pick_screen)
            measure("preparing check",
                    lambda: streams.is_preparing_screen(images["in_game"]))
        memory("after reading")
        os.chdir(record.HERE)


if __name__ == "__main__":
    main()
