"""Draws made-up Dota screens for the tests of the Rust and Blood ports.

Every function is deterministic and returns a 1920x1080 BGR image, except `portrait`. The
places are those that `dota_hero_detection.py` reads. Slots count 0-4 for Radiant and 5-9
for Dire, from the left.
"""

from pathlib import Path

import cv2
import numpy as np
from PIL import Image, ImageDraw, ImageFont

FONT = str(Path(__file__).resolve().parents[2] / "src" / "radiance-regular.otf")
WIDTH, HEIGHT = 1920, 1080

# RGB, as `expected_colors` has them.
PLAYER_COLORS = [
    (0x17, 0x78, 0xF8), (0x14, 0xFF, 0xB6), (0xBE, 0x02, 0xC9), (0xF6, 0xFE, 0x0C),
    (0xEC, 0x40, 0x00), (0xF1, 0x5A, 0xC0), (0x9D, 0xC6, 0x09), (0x26, 0xF0, 0xFC),
    (0x04, 0xA1, 0x00), (0xA6, 0x62, 0x08),
]


def portrait(seed, width=256, height=144):
    """A made-up hero portrait: a gradient with shapes that depend only on the seed."""
    rng = np.random.RandomState(seed)
    top, bottom = rng.randint(20, 236, size=(2, 3))
    mix = np.linspace(0.0, 1.0, height)[:, None, None]
    image = (top * (1.0 - mix) + bottom * mix).astype(np.uint8).repeat(width, axis=1)

    def point():
        return (int(rng.randint(width // 8, width * 7 // 8)), int(rng.randint(0, height)))

    for _ in range(7):
        color = [int(c) for c in rng.randint(0, 256, size=3)]
        kind = rng.randint(3)
        if kind == 0:
            axes = (int(rng.randint(8, width // 5)), int(rng.randint(8, height // 3)))
            cv2.ellipse(image, point(), axes, int(rng.randint(180)), 0, 360, color, -1,
                        cv2.LINE_AA)
        elif kind == 1:
            cv2.fillPoly(image, [np.array([point(), point(), point()], np.int32)], color,
                         cv2.LINE_AA)
        else:
            cv2.line(image, point(), point(), color, int(rng.randint(3, 14)), cv2.LINE_AA)
    return image


def _gradient(width, height, top, bottom):
    mix = np.linspace(0.0, 1.0, height)[:, None, None]
    colors = np.array(top) * (1.0 - mix) + np.array(bottom) * mix
    return colors.astype(np.uint8).repeat(width, axis=1)


def _text(image, xy, text, size, rgb):
    """Draws text as Pillow does, which is also how the rank reader expects it."""
    canvas = Image.fromarray(image[:, :, ::-1])
    ImageDraw.Draw(canvas).text(xy, text, font=ImageFont.truetype(FONT, size), fill=rgb)
    image[:, :] = np.array(canvas)[:, :, ::-1]


def _plate(image, x, y, width, height, top, bottom):
    image[y:y + height, x:x + width] = _gradient(width, height, top, bottom)


def _rank_badge(image, x, rank):
    """`rank` is the whole label, such as "Rank 30" or "Ранг: 3 761"."""
    _plate(image, x - 6, 51, 76, 16, (52, 38, 72), (44, 32, 60))
    _text(image, (x, 52), rank, 13, (0x9B, 0x7B, 0x77))


def _name_plate(image, x, y, width, name, size=17):
    _plate(image, x, y, width, 26, (34, 30, 28), (24, 22, 20))
    font = ImageFont.truetype(FONT, size)
    left = x + max(2, int((width - font.getlength(name)) // 2))
    _text(image, (left, y + 3), name, size, (232, 232, 232))


def slot_left(slot):
    """The left edge of a slot of the strategy panel."""
    return 960 - 134 - (5 - slot) * 123 if slot < 5 else 960 + 148 + (slot - 5) * 123


def strategy_name_left(slot):
    return slot_left(slot) + (14 if slot < 5 else -14)


def strategy_frame(heroes, names=(), ranks=(), color_bars=True, covered=(), blank=(), seed=1):
    """The strategy panel.

    `heroes` has ten portraits or `None`. `names` and `ranks` have up to ten entries, each may
    be `None`. A slot in `covered` gets an overlay over its portrait, and one in `blank` stays
    black.
    """
    image = _gradient(WIDTH, HEIGHT, (58, 44, 36), (22, 18, 16))
    for slot, hero in enumerate(heroes):
        x = slot_left(slot)
        if color_bars:
            image[0:6, x:x + 108] = PLAYER_COLORS[slot][::-1]
        if slot in blank:
            image[6:72, x - 12:x + 120] = 0
            continue
        if hero is None:
            continue
        # The portrait fills the skewed slot: the bottom edge sits 10 pixels to the side.
        left = x if slot < 5 else x - 10
        shift = 10 if slot < 5 else -10
        layer = np.zeros_like(image[6:72, left:left + 118])
        layer[:] = cv2.resize(hero, (118, 66), interpolation=cv2.INTER_AREA)
        mask = np.zeros(layer.shape[:2], np.uint8)
        start = x - left
        quad = [[start, 0], [start + 108, 0], [start + 108 + shift, 66], [start + shift, 66]]
        cv2.fillPoly(mask, [np.array(quad, np.int32)], 255)
        region = image[6:72, left:left + 118]
        region[mask > 0] = layer[mask > 0]
        if slot in covered:
            # A checkerboard matches no portrait well.
            rows, columns = np.mgrid[0:66, 0:100]
            squares = ((rows // 7 + columns // 7) % 2 * 255).astype(np.uint8)
            image[6:72, x + 4:x + 104] = squares[:, :, None]
    for slot, rank in enumerate(ranks):
        if rank:
            _rank_badge(image, slot_left(slot) + (28 if slot < 5 else 18), rank)
    for slot, name in enumerate(names):
        if name:
            _name_plate(image, strategy_name_left(slot), 77, 108, name)
    return image


def all_pick_frame(names, ranks=(), seed=2):
    """The All Pick screen before the heroes are picked: names and ranks in the top bar."""
    image = _gradient(WIDTH, HEIGHT, (48, 40, 34), (20, 16, 14))
    for slot in range(10):
        x = 196 + slot * 125 if slot < 5 else 1090 + (slot - 5) * 125
        _plate(image, x, 6, 120, 66, (70, 62, 56), (40, 36, 32))
        if slot < len(ranks) and ranks[slot]:
            _rank_badge(image, x + 28, ranks[slot])
        if slot < len(names) and names[slot]:
            _name_plate(image, x, 82, 124, names[slot])
    # The hero grid, which the card band of a Team Draft crosses.
    for row in range(4):
        for column in range(14):
            small = portrait(seed * 1000 + row * 14 + column, 72, 90)
            y, x = 300 + row * 100, 420 + column * 78
            image[y:y + 90, x:x + 72] = small
    return image


def draft_frame(card_names, captains=(None, None), seed=3):
    """A Team Draft: eight name cards in the middle and the captains in the top bar."""
    image = _gradient(WIDTH, HEIGHT, (40, 36, 44), (18, 16, 22))
    for index, name in enumerate(card_names):
        x = 125 + index * 210
        image[330:470, x + 30:x + 170] = portrait(seed * 100 + index, 140, 140)
        if name:
            _plate(image, x, 480, 200, 35, (38, 32, 30), (28, 24, 22))
            font = ImageFont.truetype(FONT, 22)
            left = x + max(2, int((200 - font.getlength(name)) // 2))
            _text(image, (left, 486), name, 22, (236, 236, 236))
    for slot, name in zip((0, 5), captains):
        if name:
            _name_plate(image, strategy_name_left(slot), 77, 108, name)
    return image


def scenery(seed):
    """A frame that is not a Dota screen."""
    rng = np.random.RandomState(seed)
    image = _gradient(WIDTH, HEIGHT, rng.randint(60, 200, size=3), rng.randint(20, 160, size=3))
    for _ in range(60):
        color = [int(c) for c in rng.randint(0, 256, size=3)]
        center = (int(rng.randint(WIDTH)), int(rng.randint(HEIGHT)))
        axes = (int(rng.randint(20, 260)), int(rng.randint(20, 160)))
        cv2.ellipse(image, center, axes, int(rng.randint(180)), 0, 360, color, -1, cv2.LINE_AA)
    return image


def in_game_frame(heroes, blank=(), seed=4):
    """A live match: ten small icons beside the clock."""
    image = scenery(seed)
    _plate(image, 420, 0, 1080, 44, (34, 30, 28), (20, 18, 16))
    for slot, hero in enumerate(heroes):
        x = 960 - 102 - (5 - slot) * 62 if slot < 5 else 960 + 102 + (slot - 5) * 62
        image[0:5, x:x + 60] = PLAYER_COLORS[slot][::-1]
        if hero is None or slot in blank:
            continue
        skew = 5 if slot < 5 else -5
        icon = cv2.resize(hero, (60, 35), interpolation=cv2.INTER_AREA)
        source = np.float32([[0, 0], [60, 0], [60, 35], [0, 35]])
        target = np.float32([[x, 5], [x + 60, 5], [x + 60 + skew, 40], [x + skew, 40]])
        matrix = cv2.getPerspectiveTransform(source, target)
        layer = cv2.warpPerspective(icon, matrix, (WIDTH, 45), flags=cv2.INTER_LINEAR,
                                    borderMode=cv2.BORDER_REPLICATE)
        mask = np.zeros((45, WIDTH), np.uint8)
        cv2.fillPoly(mask, [target.astype(np.int32)], 255)
        region = image[0:45]
        region[mask > 0] = layer[mask > 0]
    _text(image, (936, 10), "14:32", 18, (228, 228, 228))
    return image


def message_frame(message, background=(72, 72, 72)):
    """A screen with a message on a bright panel, like the ones between adverts."""
    image = np.zeros((HEIGHT, WIDTH, 3), np.uint8)
    image[:] = background
    image[360:720, 260:1660] = (238, 238, 238)
    _text(image, (420, 470), message, 96, (16, 16, 16))
    return image


def flat_frame(bgr):
    image = np.zeros((HEIGHT, WIDTH, 3), np.uint8)
    image[:] = bgr
    return image
