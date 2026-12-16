"""Exercise real Tesseract on a synthetic strategy panel, including child CPU time."""

import json
import os
from pathlib import Path
import resource
import time

import cv2
import numpy as np

import dota_hero_detection as detection


def cpu():
    children = resource.getrusage(resource.RUSAGE_CHILDREN)
    return time.process_time() + children.ru_utime + children.ru_stime


def read_panel():
    if hasattr(detection, "_player_names"):
        names = detection._player_names(panel, 960, slots, False)
        return [names.get(slot) for slot in slots]
    return [detection.extract_player_name(panel, 960, *slot) for slot in slots]


slots = [(side, pos) for side in ("Radiant", "Dire") for pos in range(5)]
panel = np.zeros((detection.HERO_TOTAL_HEIGHT, 1920, 3), dtype=np.uint8)
for i, slot in enumerate(slots):
    x, y, width, height = detection.get_player_name_area_coordinates(panel, 960, *slot)
    cv2.putText(panel, f"Player{i}", (x + 5, y + height - 6), cv2.FONT_HERSHEY_SIMPLEX,
                0.65, (255, 255, 255), 1, cv2.LINE_AA)
expected = read_panel()
assert all(expected), "Synthetic OCR fixture was not readable"
start = cpu()
for _ in range(3):
    assert read_panel() == expected
elapsed = cpu() - start
rss = int(Path("/proc/self/statm").read_text().split()[1])
print(json.dumps({"cpu": elapsed * 1e6 / 3, "rss": rss * os.sysconf("SC_PAGE_SIZE"),
                  "output": expected}))
