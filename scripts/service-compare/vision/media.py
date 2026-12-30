"""Encodes made-up Dota screens into clips and writes made-up hero portraits.

Runs while the image `dotabod-compare/vision-media` is built. The screens are those that the
tests of the ports draw. Nothing here comes from Valve or Twitch. `python media.py <folder>`
"""

import json
import subprocess
import sys
from pathlib import Path

import cv2
import numpy as np

# The frames that the tests of the ports draw, from the Python image.
sys.path.insert(0, '/app/tests/port_cases')
import frames

HERO_COUNT = 127

NAMES = (
    'Morning Star', 'QuietFox', 'Blue Lantern', 'kappa junior', 'Northwind',
    'Paper Crane', 'DarkHarbor', 'sunflower', 'Iron Kettle', 'MapleRoad',
)
CYRILLIC_NAMES = (
    'Северный Ветер', 'QuietFox', 'Медведь', 'kappa junior', 'Ночной Дозор',
    'Paper Crane', 'Снегирь', 'sunflower', 'Ледокол', 'MapleRoad',
)
RANKS = (12, 345, 1204, 7, 98, 4876, 23, 610, 3761, 150)
HEROES = (3, 11, 19, 27, 35, 44, 52, 61, 70, 88)


def hero_list():
    """Ids, tags and names of the heroes, with the portraits that exist for some of them."""
    first = ('Ash', 'Bram', 'Cinder', 'Dusk', 'Ember', 'Frost', 'Gale', 'Hollow', 'Iron',
             'Jade', 'Kestrel', 'Lumen', 'Moss')
    last = ('warden', 'stalker', 'caller', 'breaker', 'singer', 'walker', 'binder', 'reaver',
            'weaver', 'keeper')
    heroes = []
    for index in range(HERO_COUNT):
        hero_id = index + 1
        name = f'{first[index % len(first)]} {last[index // len(first)]}'
        listed = []
        if hero_id % 7 == 3:
            listed.append('alt1')
        # Listed by the metadata, but the file does not exist.
        if hero_id == 5:
            listed.append('alt2')
        files = [variant for variant in listed if hero_id != 5]
        # A file the metadata does not mention, which only probing finds.
        if hero_id in (11, 40):
            files.append('persona1')
        heroes.append({
            'id': hero_id,
            'tag': name.lower().replace(' ', '_'),
            'name': name,
            'alticons': listed,
            'files': files,
        })
    return heroes


def portrait(hero_id, variant=0):
    return frames.portrait(hero_id * 10 + variant)


def rank_text(rank, language):
    if rank is None:
        return None
    digits = f'{rank // 1000} {rank % 1000:03}' if rank >= 1000 else str(rank)
    return f'Ранг: {digits}' if language == 'ru' else f'Rank {digits}'


def strategy(heroes=HEROES, names=NAMES, ranks=RANKS, language='en', **options):
    pictures = [None if hero is None else portrait(hero) for hero in heroes]
    return frames.strategy_frame(pictures, names, [rank_text(r, language) for r in ranks],
                                 **options)


def occlude(image, slots):
    """Covers the faces, so that these slots match the wrong hero or match it badly."""
    result = image.copy()
    for slot in slots:
        left = frames.slot_left(slot) + 40
        result[6:46, left:left + 32] = 0
    return result


def all_pick(names=NAMES, ranks=RANKS):
    return frames.all_pick_frame(names, [rank_text(r, 'en') for r in ranks])


def team_draft(names=NAMES):
    cards = [name for index, name in enumerate(names) if index not in (0, 5)]
    return frames.draft_frame(cards, (names[0], names[5]))


def in_game(heroes=HEROES):
    return frames.in_game_frame([portrait(hero) for hero in heroes])


def encode(folder, name, parts, *, rate=10, motion=False, fast_start=True, size=None):
    """Encodes one clip from `(frame, seconds)` parts. Motion makes it as heavy as a game."""
    inputs, labels = [], []
    for index, (frame, seconds) in enumerate(parts):
        picture = folder / f'{name}-{index}.png'
        cv2.imwrite(str(picture), frame)
        inputs += ['-loop', '1', '-framerate', str(rate), '-t', str(seconds), '-i', str(picture)]
        labels.append(f'[{index}:v]')
    graph = f'{"".join(labels)}concat=n={len(parts)}:v=1[joined]'
    last = '[joined]'
    if motion:
        length = sum(seconds for _, seconds in parts)
        inputs += ['-f', 'lavfi', '-t', str(length), '-i', f'testsrc2=size=1920x430:rate={rate}']
        graph += f';[{len(parts)}:v]noise=alls=18:allf=t[noisy];{last}[noisy]overlay=0:650[moved]'
        last = '[moved]'
    if size is not None:
        graph += f';{last}scale={size}:flags=bicubic[scaled]'
        last = '[scaled]'
    bitrate = ['-b:v', '8M', '-maxrate', '8M', '-bufsize', '16M'] if motion else ['-crf', '18']
    command = ['ffmpeg', '-loglevel', 'error', '-y', *inputs, '-filter_complex', graph,
               '-map', last, '-c:v', 'libx264', '-preset', 'veryfast', '-threads', '4',
               '-pix_fmt', 'yuv420p', '-g', str(rate * 2), *bitrate]
    if fast_start:
        command += ['-movflags', '+faststart']
    subprocess.run([*command, str(folder / f'{name}.{"ts" if name.startswith("live") else "mp4"}')],
                   check=True)
    for index in range(len(parts)):
        (folder / f'{name}-{index}.png').unlink()


def replay_clips(folder):
    """Short clips, one for each thing the scenarios look at."""
    panel = strategy()
    encode(folder, 'strategy', [(panel, 8)])
    encode(folder, 'strategy720', [(panel, 8)], size='1280:720')
    encode(folder, 'late', [(all_pick(), 4), (panel, 4)])
    # The last frame is chosen first, so the rescan of the earlier ones must find these two.
    encode(folder, 'covered', [(panel, 4), (occlude(panel, (1, 7)), 4)])
    encode(folder, 'russian', [(strategy(names=CYRILLIC_NAMES, language='ru'), 8)])
    encode(folder, 'duplicate', [(strategy((3, 11, 3, 27, 35, 44, 52, 61, 70, 3)), 8)])
    blank = strategy((3, 11, None, 27, 35, 44, 52, 61, None, 88),
                     (*NAMES[:2], None, *NAMES[3:8], None, NAMES[9]),
                     (12, None, None, 7, 98, None, 23, 610, None, 150), blank=(8,))
    encode(folder, 'blank', [(blank, 8)])
    # Fewer readable portraits than a live game has.
    encode(folder, 'weak', [(occlude(panel, (1, 3, 7)), 8)])
    live_bar = in_game()
    live_bar[5:40, 734:854] = 0
    encode(folder, 'ingame_covered', [(live_bar, 8)])
    encode(folder, 'draft', [(team_draft(), 8)])
    encode(folder, 'draft_ru', [(team_draft(CYRILLIC_NAMES), 8)])
    encode(folder, 'allpick', [(all_pick(), 8)])
    encode(folder, 'ingame', [(in_game(), 8)])
    encode(folder, 'ingame720', [(in_game(), 8)], size='1280:720')
    encode(folder, 'other', [(frames.scenery(5), 8)])
    # Python takes even a black screen for a draft, and only rejects a busy one like this.
    encode(folder, 'dark', [(frames.flat_frame((12, 12, 12)), 8)])
    encode(folder, 'nameless', [(frames.scenery(7), 8)])
    # The index is at the end, so the first 512 KB cannot be opened.
    encode(folder, 'index_last', [(panel, 6)], rate=30, motion=True, fast_start=False)
    # A dark or even screen counts as an advert, so the lower part shows something.
    live = panel.copy()
    live[650:] = frames.scenery(7)[650:]
    encode(folder, 'live', [(live, 20)])
    encode(folder, 'live_dark', [(frames.flat_frame((12, 12, 12)), 20)])
    encode(folder, 'live_waiting', [(frames.message_frame('preparing your stream'), 20)])


def bench_clips(folder):
    """Clips like Twitch serves them: 1080p at 60 frames and 8 Mbit a second.

    Only the strategy clip is downloaded whole, so only it has the full minute.
    """
    encode(folder, 'bench_strategy', [(strategy(), 60)], rate=60, motion=True)
    encode(folder, 'bench_ingame', [(in_game(), 2)], rate=60, motion=True)
    # Python remembers the names of the last frames it read, so the drafts must differ.
    for index in range(10):
        names = NAMES[index:] + NAMES[:index]
        encode(folder, f'bench_draft{index}', [(team_draft(names), 2)], rate=60, motion=True)


def main(folder):
    folder.mkdir(parents=True, exist_ok=True)
    heroes = hero_list()
    portraits = folder / 'portraits'
    portraits.mkdir(exist_ok=True)
    for hero in heroes:
        cv2.imwrite(str(portraits / f'{hero["tag"]}.png'), portrait(hero['id']))
        for index, variant in enumerate(hero['files']):
            name = f'{hero["tag"]}_{variant}.png'
            cv2.imwrite(str(portraits / name), portrait(hero['id'], index + 1))
    (folder / 'heroes.json').write_text(json.dumps(heroes), encoding='utf-8')
    replay_clips(folder)
    bench_clips(folder)


if __name__ == '__main__':
    main(Path(sys.argv[1]))
