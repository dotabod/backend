#!/usr/bin/env python3
"""
Dota 2 Hero Detection

This module processes frames from a Twitch clip to identify Dota 2 heroes
in the top bar of the game interface using template matching.

Hero portrait layout in Dota 2:
- Total selection height: 131px
- Actual hero portrait height: 73px
- Top color indicator height: 6px
- True hero portrait area: 67px (after removing color bar)
- Bottom area (58px): Contains player name and selected role
- Hero width: 115px
- Gap between heroes: 7px
- Clock width: 276px

The dimensions are derived from HubSpot's frontend code to ensure accurate detection.

Template Matching Optimizations:
- Border Addition: Adding a black border around reference templates creates a
  "sliding window" effect, allowing the algorithm to find better alignment between
  the source image and template even when they are nominally the same size. This can
  improve match scores by finding the optimal position within the bordered area.
  Enabled with --add-border flag.

- Gaussian Blur: Applying a slight blur to both source and template images reduces
  noise and can improve matching for images with compression artifacts or streaming
  quality issues. The blur smooths out small differences that might otherwise reduce
  match scores. Enabled with --apply-blur flag.
"""

import math
import tempfile
import os
import sys
import json
import logging
import argparse
from pathlib import Path
import cv2
import numpy as np
from tqdm import tqdm
import requests
import uuid
import time
import re
from concurrent.futures import ThreadPoolExecutor
import traceback

# Import pytesseract for OCR
try:
    import pytesseract
    TESSERACT_AVAILABLE = True
except ImportError:
    TESSERACT_AVAILABLE = False
    print("Warning: pytesseract not installed, OCR for rank detection will be disabled")
    print("Install with: pip install pytesseract")
    print("You also need to install Tesseract OCR: https://github.com/tesseract-ocr/tesseract")

# Import our modules if available
try:
    from clip_utils import get_clip_details, download_clip, download_single_frame, extract_frames
    from stream_utils import capture_multiple_frames
except ImportError as e:
    # For standalone usage
    try:
        from .clip_utils import get_clip_details, download_clip, download_single_frame, extract_frames
        from .stream_utils import capture_multiple_frames
    except ImportError as rel_e:
        print(f"Warning: clip_utils module not found, standalone mode only. Error: {e}, Relative import error: {rel_e}")
        import sys
        print(f"System path: {sys.path}")
        print(f"PYTHONPATH: {os.environ.get('PYTHONPATH', 'Not set')}")

# Configure logging
logging.basicConfig(level=getattr(logging, os.environ.get("LOG_LEVEL", "INFO").upper(), logging.INFO), format='%(asctime)s - %(levelname)s - %(message)s')
logger = logging.getLogger(__name__)

# Define expected colors for each hero position
expected_colors = {
    "Radiant": {
        0: "#1778F8",  # Radiant position 1
        1: "#14FFB6",  # Radiant position 2
        2: "#BE02C9",  # Radiant position 3
        3: "#F6FE0C",  # Radiant position 4
        4: "#EC4000"   # Radiant position 5
    },
    "Dire": {
        0: "#F15AC0",  # Dire position 1
        1: "#9DC609",  # Dire position 2
        2: "#26F0FC",  # Dire position 3
        3: "#04A100",  # Dire position 4
        4: "#A66208"   # Dire position 5
    }
}

# Create performance timer class for measuring execution time
class PerformanceTimer:
    def __init__(self):
        self.timings = {}

    def start(self, label):
        # The worker lives across clips. Keep only the aggregates and the
        # current measurement rather than every timestamp since startup.
        if label not in self.timings:
            self.timings[label] = {'count': 0, 'total': 0.0}
        data = self.timings[label]
        data['stopped'] = False
        data['start'] = time.time()

    def stop(self, label):
        data = self.timings.get(label)
        if data is None:
            return 0
        if data['stopped']:
            return data['last']

        duration = time.time() - data['start']
        data['count'] += 1
        data['total'] += duration
        data['last'] = duration
        data['max'] = max(data.get('max', duration), duration)
        data['min'] = min(data.get('min', duration), duration)
        data['stopped'] = True
        return duration

    def get_summary(self):
        return {
            label: {
                'count': data['count'],
                'total': data['total'],
                'avg': data['total'] / data['count'],
                'max': data['max'],
                'min': data['min'],
            }
            for label, data in self.timings.items() if data['count']
        }

# Create global timer
performance_timer = PerformanceTimer()

# Constants and directories
TEMP_DIR = Path("temp")
TEMP_DIR.mkdir(exist_ok=True)
DEBUG_DIR = Path("temp/debug")
DEBUG_DIR.mkdir(exist_ok=True, parents=True)
FRAMES_DIR = TEMP_DIR / "frames"
FRAMES_DIR.mkdir(exist_ok=True)
ASSETS_DIR = Path("assets")
ASSETS_DIR.mkdir(exist_ok=True)
HEROES_DIR = ASSETS_DIR / "dota_heroes"
HEROES_DIR.mkdir(exist_ok=True)

def clear_debug_directory():
    """Clear the debug directory of all files."""
    if DEBUG_DIR.exists():
        logger.info(f"Clearing debug directory: {DEBUG_DIR}")
        # Remove all files but keep the directory
        for file_path in DEBUG_DIR.glob("*"):
            if file_path.is_file():
                try:
                    file_path.unlink()
                except Exception as e:
                    logger.warning(f"Failed to delete {file_path}: {e}")
    else:
        logger.info(f"Creating debug directory: {DEBUG_DIR}")
        DEBUG_DIR.mkdir(exist_ok=True, parents=True)

# Exact dimensions for hero portraits in the top bar
# Updated values based on frontend code
HERO_WIDTH = 108  # pixels (was 122)
HERO_HEIGHT = 72  # pixels (was 72)
HERO_TOTAL_HEIGHT = 118  # Total height including player name and role
HERO_TOP_PADDING = 6  # pixels to crop from top (color indicator bar)
HERO_ACTUAL_HEIGHT = HERO_HEIGHT - HERO_TOP_PADDING  # 67px - actual visible hero portrait
# Bottom part (131 - 73 = 58px) contains player name and selected role

# Gap between heroes (from frontend code)
HERO_GAP = 15  # pixels

# Skew angle for the gaps between heroes
SKEW_ANGLE_DEGREES = 9  # degrees

# Clock dimensions (from frontend code)
CLOCK_WIDTH = 295  # pixels (was 265)
CLOCK_HEIGHT = 131  # pixels
# Asymmetric clock offsets from center
CLOCK_LEFT_EXTEND = 134  # pixels
CLOCK_RIGHT_EXTEND = 148  # pixels
# Total clock width based on asymmetric extensions
CLOCK_TOTAL_WIDTH = CLOCK_LEFT_EXTEND + CLOCK_RIGHT_EXTEND

# In-game (GAME_IN_PROGRESS) top-bar geometry. Unlike the picking/strategy screen
# above, the live HUD hero bar is smaller and tighter. Values are the 1920x1080
# reference pixels from the tooltips overlay (tooltips/src/components/TopHud.tsx:
# hero 60x40, margin 0 1px -> 62px pitch, clock 205px -> +/-102.5 from center,
# skew +/-9deg, top:0). Clips are fetched at 1080p so the same fixed-px,
# center-anchored approach as the picking extractor applies.
IN_GAME_HERO_WIDTH = 60
IN_GAME_HERO_GAP = 2  # 62px pitch (60 + 1px margin each side)
# Clock is 205px wide and centered on screen center, so each side's hero block
# starts 205/2 = 102.5px from center. radiant slot left-x = cx - 102.5 - (5-i)*62;
# dire slot left-x = cx + 102.5 + i*62.
IN_GAME_CLOCK_LEFT_EXTEND = 102
IN_GAME_CLOCK_RIGHT_EXTEND = 102
# The top few px of each in-game slot are a solid team-colour / HP strip that hurts
# template matching, so trim them before de-skewing.
IN_GAME_TOP_PADDING = 5
IN_GAME_ACTUAL_HEIGHT = 40
# In-game icons are matched with TM_CCOEFF_NORMED (mean-subtracted, far more
# discriminative on these small icons than the picking path's TM_CCORR_NORMED).
# CCOEFF scores run lower than CCORR, so the confidence gate is lower too.
IN_GAME_CONFIDENCE_THRESHOLD = float(os.environ.get("IN_GAME_CONFIDENCE_THRESHOLD", 0.30))
IN_GAME_BORDER_SIZE = 20

# Confidence-aware detection tunables
# Per-slot template match_score below this is treated as low-confidence (likely an
# occluded portrait or a misclassification) and flagged after re-scan.
HERO_CONFIDENCE_THRESHOLD = float(os.environ.get("HERO_CONFIDENCE_THRESHOLD", 0.75))
# A frame must yield at least this many strong (>= threshold) slots to count as a live
# Dota HUD; otherwise it's rejected as not-a-match (e.g. streamer alt-tabbed).
MIN_VALID_SLOTS = int(os.environ.get("MIN_VALID_SLOTS", 8))
# The pick-screen fallback (colour gate failed, but the All Pick top bar is readable)
# emits a names+ranks roster only when at least this many of the 10 slots resolve.
MIN_PICK_SCREEN_SLOTS = int(os.environ.get("MIN_PICK_SCREEN_SLOTS", 8))
# Number of extra frames to pull from a clip when re-scanning low-confidence slots.
RESCAN_FRAME_COUNT = int(os.environ.get("RESCAN_FRAME_COUNT", 3))
# Frames sampled across a clip before choosing which one to analyse. Clips are now 60s
# (Twitch's max) while the roster panel is only up for ~30s, so reading frame 0 alone
# makes the result depend on capture timing being right.
SAMPLE_FRAME_COUNT = int(os.environ.get("SAMPLE_FRAME_COUNT", 8))

# Mapping of known heroes
HEROES_FILE = HEROES_DIR / "hero_data.json"
# Cache file for precomputed templates
TEMPLATES_CACHE_FILE = HEROES_DIR / "templates_cache.npz"

# Global variable to store loaded heroes data for singleton pattern
_LOADED_HEROES_DATA = None

def save_debug_image(image, name_prefix, additional_info=""):
    """Save an image for debugging purposes."""
    if os.environ.get("DEBUG_IMAGES", "").lower() in ("1", "true", "yes"):
        # Generate a unique filename
        filename = f"{name_prefix}.jpg"
        filepath = DEBUG_DIR / filename

        # Add text annotation with additional info if provided
        if additional_info:
            # Make a copy to avoid modifying original
            image_copy = image.copy()
            cv2.putText(image_copy, additional_info, (10, 30),
                        cv2.FONT_HERSHEY_SIMPLEX, 1, (0, 0, 255), 2)
            image = image_copy

        # Save the image - use IMWRITE_JPEG_QUALITY to avoid PNG profile warnings
        cv2.imwrite(str(filepath), image, [cv2.IMWRITE_JPEG_QUALITY, 95])
        logger.debug(f"Saved debug image: {filepath}")
        return str(filepath)
    return None

def load_image(image_path):
    """
    Load an image while handling any color profile issues.

    Args:
        image_path: Path to the image file

    Returns:
        The loaded image or None if loading failed
    """
    try:
        # Read the image with IMREAD_IGNORE_ORIENTATION | IMREAD_COLOR
        # This helps avoid issues with color profiles
        image = cv2.imread(str(image_path), cv2.IMREAD_IGNORE_ORIENTATION | cv2.IMREAD_COLOR)

        if image is None:
            logger.warning(f"Could not load image: {image_path}")
            return None

        # Apply color profile correction if enabled via environment variable
        if os.environ.get("COLOR_CORRECTION", "").lower() in ("1", "true", "yes"):
            # Convert to LAB color space and back to ensure consistent colors
            # This helps normalize images with different color profiles
            logger.debug(f"Applying color profile correction to {image_path}")
            lab = cv2.cvtColor(image, cv2.COLOR_BGR2LAB)
            image = cv2.cvtColor(lab, cv2.COLOR_LAB2BGR)

        return image
    except Exception as e:
        logger.error(f"Error loading image {image_path}: {e}")
        return None

def load_heroes_data():
    """
    Load hero data from heroes.json file and precompute templates.

    Uses a singleton pattern to ensure data is only loaded once per process.
    """
    global _LOADED_HEROES_DATA

    # If data is already loaded, return it (singleton pattern)
    if _LOADED_HEROES_DATA is not None:
        logger.debug("Using already loaded heroes data from memory")
        return _LOADED_HEROES_DATA

    if not HEROES_FILE.exists():
        logger.error(f"Heroes data file not found: {HEROES_FILE}")
        logger.info("Attempting to download hero data before loading templates")
        try:
            from dota_heroes import get_hero_data
        except ImportError:
            from .dota_heroes import get_hero_data

        if not get_hero_data(refresh=True):
            logger.info("Please run dota_heroes.py to download hero data first")
            return None

    try:
        with open(HEROES_FILE, 'r') as f:
            heroes_data = json.load(f)

        templates_dict = {}
        templates_changed = False

        # Check if cache file exists
        if TEMPLATES_CACHE_FILE.exists():
            logger.info(f"Loading precomputed templates from cache: {TEMPLATES_CACHE_FILE}")
            performance_timer.start('load_cached_templates')

            # Load the cached templates
            cached_data = np.load(str(TEMPLATES_CACHE_FILE), allow_pickle=True)
            templates_dict = cached_data['templates'].item()

            # Apply cached templates to hero data
            templates_loaded = 0
            for hero in heroes_data:
                for variant in hero.get('variants', []):
                    template_path = variant.get('image_path')
                    cache_key = str(template_path)

                    if cache_key in templates_dict:
                        variant['cached_template'] = templates_dict[cache_key]
                        templates_loaded += 1
                    else:
                        template_file = Path(template_path)
                        if template_file.exists():
                            template = load_image(template_file)
                            if template is not None:
                                template_cropped = crop_hero_portrait(template, debug=False)
                                cached_template = cv2.resize(template_cropped, (128, 72))
                                variant['cached_template'] = cached_template
                                templates_dict[cache_key] = cached_template
                                templates_loaded += 1
                                templates_changed = True
                            else:
                                variant['cached_template'] = None
                        else:
                            variant['cached_template'] = None

            logger.debug(f"Loaded {templates_loaded} cached templates from disk")
            if templates_changed:
                logger.info("Saving updated template cache with newly discovered hero templates")
                np.savez(str(TEMPLATES_CACHE_FILE), templates=templates_dict)
            performance_timer.stop('load_cached_templates')

            # Store in the singleton
            _LOADED_HEROES_DATA = heroes_data
            return heroes_data

        # If no cache exists, precompute and save to cache
        logger.info(f"Precomputing templates for {len(heroes_data)} heroes...")
        performance_timer.start('load_heroes_data')
        templates_loaded = 0
        templates_dict = {}

        for hero in heroes_data:
            for variant in hero.get('variants', []):
                template_path = Path(variant.get('image_path'))
                if template_path.exists():
                    template = load_image(template_path)
                    if template is not None:
                        # Apply crop and resize once
                        template_cropped = crop_hero_portrait(template, debug=False)
                        cached_template = cv2.resize(template_cropped, (128, 72))
                        variant['cached_template'] = cached_template

                        # Save to templates dict for caching
                        templates_dict[str(template_path)] = cached_template
                        templates_loaded += 1
                    else:
                        variant['cached_template'] = None
                else:
                    variant['cached_template'] = None

        # Save templates to cache file
        logger.info(f"Saving {templates_loaded} precomputed templates to cache file")
        np.savez(str(TEMPLATES_CACHE_FILE), templates=templates_dict)

        logger.debug(f"Loaded and cached {templates_loaded} templates from {len(heroes_data)} heroes")
        performance_timer.stop('load_heroes_data')

        # Store in the singleton
        _LOADED_HEROES_DATA = heroes_data
        return heroes_data
    except Exception as e:
        logger.error(f"Error loading heroes data: {e}")
        traceback.print_exc()
        return None

def extract_hero_bar(frame, debug=False):
    """
    Extract the hero bar from the top of the screen.

    This function crops out the section containing hero portraits in the top bar,
    using the exact measurements provided.

    Args:
        frame: The full frame image
        debug: Whether to save debug images

    Returns:
        tuple: (success, cropped_image, center_x)
    """
    try:
        # Get frame dimensions
        height, width = frame.shape[:2]
        logger.debug(f"Frame dimensions: {width}x{height}")

        # Find the center of the frame
        center_x = width // 2
        logger.debug(f"Center point: {center_x}")

        # The top bar usually starts at the top of the screen
        top_offset = 0

        # Height of the hero bar
        bar_height = HERO_TOTAL_HEIGHT

        # Check if frame is large enough
        if width < 5*(HERO_WIDTH+HERO_GAP) + CLOCK_TOTAL_WIDTH + 5*(HERO_WIDTH+HERO_GAP) or height < bar_height:
            logger.warning(f"Frame too small: {width}x{height}, need at least {5*(HERO_WIDTH+HERO_GAP) + CLOCK_TOTAL_WIDTH + 5*(HERO_WIDTH+HERO_GAP)}x{bar_height}")
            return False, None, center_x

        # Extract full top bar for visualization
        if debug:
            top_bar = frame[top_offset:top_offset+bar_height, 0:width]
            save_debug_image(top_bar, "top_bar_full")

            # Draw lines to visualize hero positions
            visualization = top_bar.copy()
            # Draw center line
            cv2.line(visualization, (center_x, 0), (center_x, bar_height), (0, 255, 255), 2)

            # Calculate skew offset based on height
            skew_offset = int(np.tan(np.radians(SKEW_ANGLE_DEGREES)) * HERO_ACTUAL_HEIGHT)

            # Draw radiant hero boundaries with skewed gaps
            for i in range(5):
                x = center_x - CLOCK_LEFT_EXTEND - (5-i) * (HERO_WIDTH + HERO_GAP)

                # Draw skewed rectangle for Radiant (positive skew)
                points = np.array([
                    [x, HERO_TOP_PADDING],  # Top-left
                    [x + HERO_WIDTH, HERO_TOP_PADDING],  # Top-right
                    [x + HERO_WIDTH + skew_offset, HERO_TOP_PADDING + HERO_ACTUAL_HEIGHT],  # Bottom-right
                    [x + skew_offset, HERO_TOP_PADDING + HERO_ACTUAL_HEIGHT]   # Bottom-left
                ], dtype=np.int32)
                cv2.polylines(visualization, [points], True, (0, 255, 0), 2)
                cv2.putText(visualization, f"R{i+1}", (x + 5, 25),
                            cv2.FONT_HERSHEY_SIMPLEX, 0.8, (0, 255, 0), 2)

            # Draw dire hero boundaries with skewed gaps
            for i in range(5):
                x = center_x + CLOCK_RIGHT_EXTEND + i * (HERO_WIDTH + HERO_GAP)

                # Draw skewed rectangle for Dire (negative skew)
                points = np.array([
                    [x, HERO_TOP_PADDING],  # Top-left
                    [x + HERO_WIDTH, HERO_TOP_PADDING],  # Top-right
                    [x + HERO_WIDTH - skew_offset, HERO_TOP_PADDING + HERO_ACTUAL_HEIGHT],  # Bottom-right
                    [x - skew_offset, HERO_TOP_PADDING + HERO_ACTUAL_HEIGHT]   # Bottom-left
                ], dtype=np.int32)
                cv2.polylines(visualization, [points], True, (0, 0, 255), 2)
                cv2.putText(visualization, f"D{i+1}", (x + 5, 25),
                            cv2.FONT_HERSHEY_SIMPLEX, 0.8, (0, 0, 255), 2)

            # Draw clock boundaries with asymmetric extents
            cv2.rectangle(visualization,
                         (center_x - CLOCK_LEFT_EXTEND, 0),
                         (center_x + CLOCK_RIGHT_EXTEND, bar_height),
                         (255, 255, 0), 2)

            # Add text to indicate the skew angle
            x_radiant = center_x - CLOCK_LEFT_EXTEND - 3 * (HERO_WIDTH + HERO_GAP)
            cv2.putText(visualization, f"Skew: +{SKEW_ANGLE_DEGREES}°", (x_radiant, bar_height - 30),
                        cv2.FONT_HERSHEY_SIMPLEX, 0.6, (255, 255, 255), 1)
            x_dire = center_x + CLOCK_RIGHT_EXTEND + 2 * (HERO_WIDTH + HERO_GAP)
            cv2.putText(visualization, f"Skew: -{SKEW_ANGLE_DEGREES}°", (x_dire, bar_height - 30),
                        cv2.FONT_HERSHEY_SIMPLEX, 0.6, (255, 255, 255), 1)

            # Add text to show dimensions
            cv2.putText(visualization, f"Hero: {HERO_WIDTH}x{HERO_HEIGHT}px", (10, bar_height - 10),
                        cv2.FONT_HERSHEY_SIMPLEX, 0.6, (255, 255, 255), 1)
            cv2.putText(visualization, f"Clock: {CLOCK_TOTAL_WIDTH}px ({CLOCK_LEFT_EXTEND}L/{CLOCK_RIGHT_EXTEND}R)", (center_x - 100, bar_height - 10),
                        cv2.FONT_HERSHEY_SIMPLEX, 0.6, (255, 255, 255), 1)

            save_debug_image(visualization, "top_bar_annotated_skewed")

        # Success
        return True, frame[top_offset:top_offset+bar_height, 0:width], center_x
    except Exception as e:
        logger.error(f"Error extracting hero bar: {e}")
        return False, None, 0

def extract_hero_icons(top_bar, center_x, debug=False):
    """
    Extract individual hero icons from the top bar.

    The extraction process:
    1. Identifies the position of each hero slot in the top bar
    2. For each slot, crops out just the hero portrait area:
       - Skips the first 6px (color indicator bar at top)
       - Takes only the next 67px of height (actual hero portrait)
       - Does not include the bottom 58px (player name and role)
    3. Accounts for the 9-degree skew in the gaps between heroes:
       - Radiant: positive 9-degree skew (left-to-right)
       - Dire: negative 9-degree skew (right-to-left)

    Args:
        top_bar: Cropped top bar image
        center_x: X-coordinate of the center of the frame
        debug: Whether to save debug images

    Returns:
        list: List of (team, position, icon_image) tuples
    """
    try:
        hero_icons = []
        height, width = top_bar.shape[:2]

        # Calculate skew offset based on height
        # tan(9°) ≈ 0.158 * height = pixel offset at bottom
        skew_offset = int(np.tan(np.radians(SKEW_ANGLE_DEGREES)) * HERO_ACTUAL_HEIGHT)
        logger.debug(f"Skew offset at bottom: {skew_offset} pixels for {SKEW_ANGLE_DEGREES} degrees")

        # Extract Radiant heroes (left side, 5 heroes) with positive skew
        for i in range(5):
            # Calculate position based on center and hero width with asymmetric clock
            x_start = center_x - CLOCK_LEFT_EXTEND - (5-i) * (HERO_WIDTH + HERO_GAP)

            # Create a mask for the skewed rectangle
            mask = np.zeros((height, width), dtype=np.uint8)

            # Points for a skewed quadrilateral (positive skew for Radiant)
            # Top-left, top-right, bottom-right, bottom-left
            points = np.array([
                [x_start, HERO_TOP_PADDING],  # Top-left (0° at top)
                [x_start + HERO_WIDTH, HERO_TOP_PADDING],  # Top-right (0° at top)
                [x_start + HERO_WIDTH + skew_offset, HERO_TOP_PADDING + HERO_ACTUAL_HEIGHT],  # Bottom-right (9° at bottom)
                [x_start + skew_offset, HERO_TOP_PADDING + HERO_ACTUAL_HEIGHT]   # Bottom-left (9° at bottom)
            ], dtype=np.int32)

            # Fill the polygon
            cv2.fillPoly(mask, [points], 255)

            # Create a temporary full-height image to apply the mask
            temp_image = top_bar.copy()
            masked_hero = cv2.bitwise_and(temp_image, temp_image, mask=mask)

            # Find the bounding box of the skewed rectangle
            x_min, y_min = x_start, HERO_TOP_PADDING
            x_max, y_max = x_start + HERO_WIDTH + skew_offset, HERO_TOP_PADDING + HERO_ACTUAL_HEIGHT

            # Crop to the bounding box
            cropped_hero = masked_hero[y_min:y_max, x_min:x_max]

            # Check if we have a valid crop
            if cropped_hero.size == 0:
                logger.warning(f"Invalid crop for Radiant hero {i+1}")
                continue

            # Create a clean rectangular hero icon by warping the skewed image
            # Define source points (skewed quadrilateral) and destination points (rectangle)
            src_points = np.array([
                [0, 0],  # Top-left
                [HERO_WIDTH, 0],  # Top-right
                [HERO_WIDTH + skew_offset, HERO_ACTUAL_HEIGHT],  # Bottom-right
                [skew_offset, HERO_ACTUAL_HEIGHT]  # Bottom-left
            ], dtype=np.float32)

            dst_points = np.array([
                [0, 0],  # Top-left
                [HERO_WIDTH, 0],  # Top-right
                [HERO_WIDTH, HERO_ACTUAL_HEIGHT],  # Bottom-right
                [0, HERO_ACTUAL_HEIGHT]  # Bottom-left
            ], dtype=np.float32)

            # Calculate perspective transform
            M = cv2.getPerspectiveTransform(src_points, dst_points)

            # Save for debugging
            if debug:
                # Save the mask, masked crop, and final hero icon
                save_debug_image(cropped_hero, f"radiant_hero_{i+1}_skewed")

                # Draw the skewed quadrilateral on the original image for visualization
                vis_image = top_bar.copy()
                cv2.polylines(vis_image, [points], True, (0, 255, 0), 2)
                save_debug_image(vis_image, f"radiant_hero_{i+1}_outline")

            # Add to list: (team, position, icon)
            hero_icons.append(("Radiant", i, cropped_hero))

        # Extract Dire heroes (right side, 5 heroes) with negative skew
        for i in range(5):
            # Calculate position based on center and hero width with asymmetric clock
            x_start = center_x + CLOCK_RIGHT_EXTEND + i * (HERO_WIDTH + HERO_GAP)

            # Create a mask for the skewed rectangle
            mask = np.zeros((height, width), dtype=np.uint8)

            # Points for a skewed quadrilateral (negative skew for Dire)
            # Top-left, top-right, bottom-right, bottom-left
            points = np.array([
                [x_start, HERO_TOP_PADDING],  # Top-left (0° at top)
                [x_start + HERO_WIDTH, HERO_TOP_PADDING],  # Top-right (0° at top)
                [x_start + HERO_WIDTH - skew_offset, HERO_TOP_PADDING + HERO_ACTUAL_HEIGHT],  # Bottom-right (-9° at bottom)
                [x_start - skew_offset, HERO_TOP_PADDING + HERO_ACTUAL_HEIGHT]   # Bottom-left (-9° at bottom)
            ], dtype=np.int32)

            # Fill the polygon
            cv2.fillPoly(mask, [points], 255)

            # Create a temporary full-height image to apply the mask
            temp_image = top_bar.copy()
            masked_hero = cv2.bitwise_and(temp_image, temp_image, mask=mask)

            # Find the bounding box of the skewed rectangle
            x_min, y_min = x_start - skew_offset, HERO_TOP_PADDING
            x_max, y_max = x_start + HERO_WIDTH, HERO_TOP_PADDING + HERO_ACTUAL_HEIGHT

            # Crop to the bounding box
            cropped_hero = masked_hero[y_min:y_max, x_min:x_max]

            # Check if we have a valid crop
            if cropped_hero.size == 0:
                logger.warning(f"Invalid crop for Dire hero {i+1}")
                continue

            # Create a clean rectangular hero icon by warping the skewed image
            # Define source points (skewed quadrilateral) and destination points (rectangle)
            src_points = np.array([
                [skew_offset, 0],  # Top-left
                [skew_offset + HERO_WIDTH, 0],  # Top-right
                [HERO_WIDTH, HERO_ACTUAL_HEIGHT],  # Bottom-right
                [0, HERO_ACTUAL_HEIGHT]  # Bottom-left
            ], dtype=np.float32)

            dst_points = np.array([
                [0, 0],  # Top-left
                [HERO_WIDTH, 0],  # Top-right
                [HERO_WIDTH, HERO_ACTUAL_HEIGHT],  # Bottom-right
                [0, HERO_ACTUAL_HEIGHT]  # Bottom-left
            ], dtype=np.float32)

            # Calculate perspective transform
            M = cv2.getPerspectiveTransform(src_points, dst_points)

            # Save for debugging
            if debug:
                # Save the mask, masked crop, and final hero icon
                save_debug_image(cropped_hero, f"dire_hero_{i+1}_skewed")

                # Draw the skewed quadrilateral on the original image for visualization
                vis_image = top_bar.copy()
                cv2.polylines(vis_image, [points], True, (0, 0, 255), 2)
                save_debug_image(vis_image, f"dire_hero_{i+1}_outline")

            # Add to list: (team, position, icon)
            hero_icons.append(("Dire", i, cropped_hero))

        logger.debug(f"Extracted {len(hero_icons)} hero icons with skewed boundaries")
        return hero_icons
    except Exception as e:
        logger.error(f"Error extracting hero icons: {e}")
        return []

def extract_in_game_hero_icons(frame, debug=False):
    """
    Extract the 10 hero icons from the live in-game (GAME_IN_PROGRESS) top HUD bar.

    The in-game icons are smaller/tighter than the picking bar and sheared ~9deg
    (tooltips/src/components/TopHud.tsx: hero 60x40, 62px pitch, clock +/-102.5).
    Each slot is de-skewed with a perspective warp into an upright rectangle so it
    aligns with the unskewed hero templates, and the top colour/HP strip is trimmed.
    Returns (team, position, icon_image) tuples, left-to-right within each team.
    """
    try:
        height, width = frame.shape[:2]
        center_x = width // 2

        hw = IN_GAME_HERO_WIDTH
        pitch = IN_GAME_HERO_WIDTH + IN_GAME_HERO_GAP
        top_pad = IN_GAME_TOP_PADDING
        ah = IN_GAME_ACTUAL_HEIGHT - top_pad
        skew = int(np.tan(np.radians(SKEW_ANGLE_DEGREES)) * ah)
        dst = np.float32([[0, 0], [hw, 0], [hw, ah], [0, ah]])

        if width < 2 * (5 * pitch) + IN_GAME_CLOCK_LEFT_EXTEND + IN_GAME_CLOCK_RIGHT_EXTEND or height < IN_GAME_ACTUAL_HEIGHT:
            logger.warning(f"Frame too small for in-game hero bar: {width}x{height}")
            return []

        hero_icons = []

        # Radiant (left, positive skew)
        for i in range(5):
            x = center_x - IN_GAME_CLOCK_LEFT_EXTEND - (5 - i) * pitch
            src = np.float32([[x, top_pad], [x + hw, top_pad],
                              [x + hw + skew, top_pad + ah], [x + skew, top_pad + ah]])
            icon = cv2.warpPerspective(frame, cv2.getPerspectiveTransform(src, dst), (hw, ah))
            if debug:
                save_debug_image(icon, f"ingame_radiant_hero_{i + 1}")
            hero_icons.append(("Radiant", i, icon))

        # Dire (right, negative skew)
        for i in range(5):
            x = center_x + IN_GAME_CLOCK_RIGHT_EXTEND + i * pitch
            src = np.float32([[x, top_pad], [x + hw, top_pad],
                              [x + hw - skew, top_pad + ah], [x - skew, top_pad + ah]])
            icon = cv2.warpPerspective(frame, cv2.getPerspectiveTransform(src, dst), (hw, ah))
            if debug:
                save_debug_image(icon, f"ingame_dire_hero_{i + 1}")
            hero_icons.append(("Dire", i, icon))

        logger.debug(f"Extracted {len(hero_icons)} de-skewed in-game hero icons")
        return hero_icons
    except Exception as e:
        logger.error(f"Error extracting in-game hero icons: {e}")
        return []

def crop_hero_portrait(hero_icon, debug=False):
    """
    Crop a specific section of the hero portrait for more accurate comparison.

    The cropping is done according to specific dimensions scaled to the input image:
    - For standard hero icons (108x66), crop is:
      - Starting point: 26px from the left, 0px from the top
      - Width: 46px
      - Height: 40px
    - For other sizes, the coordinates are scaled proportionally

    This crops out a distinctive part of the hero face for better identification.

    Args:
        hero_icon: The hero icon image to crop
        debug: Whether to save debug images

    Returns:
        The cropped portrait section
    """
    try:
        # Get dimensions of the input image
        height, width = hero_icon.shape[:2]

        # Reference dimensions for the hero icon from the top bar
        reference_width = HERO_WIDTH  # 108px
        reference_height = HERO_ACTUAL_HEIGHT  # 66px (72px - 6px top padding)

        # Define crop coordinates for the reference size
        ref_x_start = 26
        ref_y_start = 0
        ref_crop_width = 46
        ref_crop_height = 40

        # Scale the crop coordinates based on the actual image dimensions
        scale_x = width / reference_width
        scale_y = height / reference_height

        x_start = int(ref_x_start * scale_x)
        y_start = int(ref_y_start * scale_y)
        crop_width = int(ref_crop_width * scale_x)
        crop_height = int(ref_crop_height * scale_y)

        # Make sure the crop is within bounds
        if x_start + crop_width > width or y_start + crop_height > height:
            logger.warning("Crop dimensions exceed hero icon size, adjusting crop")
            crop_width = min(crop_width, width - x_start)
            crop_height = min(crop_height, height - y_start)

        if crop_width <= 0 or crop_height <= 0:
            logger.error("Invalid crop dimensions")
            return hero_icon  # Return the original if we can't crop

        # Perform the crop
        cropped_portrait = hero_icon[y_start:y_start+crop_height, x_start:x_start+crop_width]

        # Save debug image if needed
        if debug:
            # Create a visualization of the crop area
            vis_image = hero_icon.copy()
            cv2.rectangle(vis_image, (x_start, y_start),
                         (x_start + crop_width, y_start + crop_height),
                         (0, 255, 0), 2)
            save_debug_image(vis_image, "hero_crop_area",
                           f"Scaled crop: {x_start},{y_start} {crop_width}x{crop_height} (scale: {scale_x:.2f}x{scale_y:.2f})")
            save_debug_image(cropped_portrait, "hero_cropped_portrait")

        return cropped_portrait
    except Exception as e:
        logger.error(f"Error cropping hero portrait: {e}")
        return hero_icon  # Return the original if there's an error

def crop_rank_banner(top_bar, center_x, team, position, debug=False):
    """
    Extract the rank banner for a specific hero position from the top bar.

    The rank banner:
    - Contains rank information like "Rank 17"
    - Has a dark purple background color #482634 that fades to transparent at edges
    - Has text in brownish color #9B7B77
    - Is located in the bottom area of the hero portrait section
    - Has varying length but is contained within the hero portrait width

    Args:
        top_bar: The top bar image containing all heroes
        center_x: X-coordinate of the center of the frame
        team: "Radiant" or "Dire"
        position: Position index (0-4)
        debug: Whether to save debug images

    Returns:
        The cropped rank banner section
    """
    try:
        # Get dimensions of the input image
        height, width = top_bar.shape[:2]

        # Calculate the position of the hero
        if team == "Radiant":
            # Radiant heroes are on the left side
            x_start = center_x - CLOCK_LEFT_EXTEND - (5-position) * (HERO_WIDTH + HERO_GAP)
        else:  # Dire
            # Dire heroes are on the right side
            x_start = center_x + CLOCK_RIGHT_EXTEND + position * (HERO_WIDTH + HERO_GAP) - 10

        # Define the rank banner location relative to the hero portrait
        # We'll use a larger area first, then refine using color detection
        ref_y_start = 51  # Start a bit higher to ensure we catch the banner
        ref_banner_height = 15  # Taller to ensure we include the entire banner
        ref_banner_width = HERO_WIDTH - 35 # Full hero width to start with
        ref_x_start = x_start + 25  # Start from left edge of hero portrait

        # Make sure we're within bounds
        if ref_x_start < 0:
            logger.warning("Rank banner x position is negative, adjusting")
            ref_x_start = 0

        if ref_x_start + ref_banner_width > width:
            logger.warning("Rank banner extends beyond frame width, adjusting")
            ref_banner_width = width - ref_x_start

        if ref_y_start + ref_banner_height > height:
            logger.warning("Rank banner extends beyond frame height, adjusting")
            ref_banner_height = height - ref_y_start

        # Get initial area that should contain the rank banner
        initial_area = top_bar[ref_y_start:ref_y_start+ref_banner_height,
                              ref_x_start:ref_x_start+ref_banner_width]

        if debug:
            save_debug_image(initial_area, f"{team.lower()}_pos{position+1}_initial_area")

        refined_crop = initial_area

        # Save debug image if needed
        if debug:
            # Create a visualization of the crop area on the full top bar
            vis_image = top_bar.copy()
            cv2.rectangle(vis_image, (ref_x_start, ref_y_start),
                         (ref_x_start + ref_banner_width, ref_y_start + ref_banner_height),
                         (0, 0, 255), 2)  # Red for initial area
            save_debug_image(vis_image, f"{team.lower()}_pos{position+1}_rank_banner_area",
                           f"Initial rank banner area: {ref_x_start},{ref_y_start} {ref_banner_width}x{ref_banner_height}")

        return refined_crop
    except Exception as e:
        logger.error(f"Error cropping rank banner for {team} position {position+1}: {e}")
        return None

def _prepare_match_templates(heroes_data):
    """Prepare the read-only variants shared by all ten slots of one frame."""
    blur = os.environ.get("APPLY_BLUR", "").lower() in ("1", "true", "yes")
    border = 20 if os.environ.get("ADD_BORDER", "").lower() in ("1", "true", "yes") else 0
    templates = []
    for hero in heroes_data:
        for variant in hero.get('variants', []):
            template = variant.get('cached_template')
            if template is None:
                continue
            if blur:
                template = cv2.GaussianBlur(template, (5, 5), 0)
            if border:
                template = cv2.copyMakeBorder(
                    template, border, border, border, border,
                    cv2.BORDER_CONSTANT, value=[0, 0, 0],
                )
            templates.append((template, hero, variant.get('variant'), hero.get('id'),
                              hero.get('name'), hero.get('localized_name'), border))
    return templates


def _match_portraits(icon, templates, executor):
    # Amortize scheduling over several matches. map preserves variant order
    # (including ties) and each candidate still gets its own OpenCV score.
    def score_batch(start):
        return [match_template((icon, *item)) for item in templates[start:start + 8]]

    batches = executor.map(score_batch, range(0, len(templates), 8))
    return [match for batch in batches for match in batch]


def get_top_hero_matches(hero_icon, heroes_data, top_n=5, min_score=0.4, debug=False,
                         *, prepared_templates=None, executor=None):
    """
    Get top N hero matches for a hero icon instead of just the best match.

    Args:
        hero_icon: The hero icon image
        heroes_data: Hero data dictionary
        top_n: Number of top matches to return
        min_score: Minimum match score threshold
        debug: Whether to save debug images

    Returns:
        list: List of top N hero matches with scores above threshold
    """
    # Remove this duplicate timer start since we now time this function from the caller
    # performance_timer.start('get_top_hero_matches')
    try:
        if not heroes_data:
            logger.error("No heroes data available")
            return []

        # Crop the hero portrait to focus on the more distinctive part
        performance_timer.start('crop_hero_portrait')
        cropped_hero = crop_hero_portrait(hero_icon, debug=debug)
        performance_timer.stop('crop_hero_portrait')

        # No need to extract rank banner here - we'll do it separately

        # Resize to a standard size for comparison
        performance_timer.start('resize_hero')
        hero_icon_resized = cv2.resize(cropped_hero, (128, 72))
        performance_timer.stop('resize_hero')

        # Apply slight blur to reduce noise in the source image
        # This is controlled by an environment variable
        if os.environ.get("APPLY_BLUR", "").lower() in ("1", "true", "yes"):
            hero_icon_resized = cv2.GaussianBlur(hero_icon_resized, (5, 5), 0)
            if debug:
                save_debug_image(hero_icon_resized, "hero_icon_blurred")

        # Save for debugging if needed
        if debug:
            save_debug_image(hero_icon_resized, "hero_icon_standardized")

        # Setup for parallel processing
        performance_timer.start('template_matching_total')

        if prepared_templates is None:
            prepared_templates = _prepare_match_templates(heroes_data)
        if executor is None:
            with ThreadPoolExecutor(max_workers=min(os.cpu_count() or 4, 4)) as pool:
                matches = _match_portraits(hero_icon_resized, prepared_templates, pool)
        else:
            matches = _match_portraits(hero_icon_resized, prepared_templates, executor)

        performance_timer.stop('template_matching_total')

        # Filter out any zero scores and scores below threshold
        valid_matches = [m for m in matches if m['match_score'] >= min_score]

        if not valid_matches:
            return []

        # Sort matches by score descending and take top N
        top_matches = sorted(valid_matches, key=lambda x: x['match_score'], reverse=True)[:top_n]

        # Debug: Create a visual comparison of the input hero with the top matches
        if debug or os.environ.get("DEBUG_TEMPLATE_MATCHES", "").lower() in ("1", "true", "yes"):
            # Get input hero and top templates side by side
            match_count = min(5, len(top_matches))  # Show at most 5 matches

            # Create a combined image showing the source hero and top matches
            # Each match gets its own row with 3 images: source, template, diff
            # Each image is 128x72, so each row is 3*128 wide and 72 tall
            # Allow for some padding between images
            pad = 10
            text_height = 30
            row_height = 72 + text_height + pad
            width = 128 * 3 + pad * 4  # 3 images per row with padding
            height = row_height * match_count + pad

            combined = np.ones((height, width, 3), dtype=np.uint8) * 255  # White background

            for i, match in enumerate(top_matches[:match_count]):
                # Calculate position for this row
                y_offset = i * row_height + pad

                # Draw the source hero icon
                x1, y1 = pad, y_offset
                combined[y1:y1+72, x1:x1+128] = hero_icon_resized

                # Get the template from the match
                for hero in heroes_data:
                    if hero.get('id') == match['hero_id']:
                        for variant in hero.get('variants', []):
                            if variant.get('variant') == match['variant']:
                                template = variant.get('cached_template')
                                if template is not None:
                                    # Draw the template
                                    x2, y2 = x1 + 128 + pad, y_offset
                                    combined[y2:y2+72, x2:x2+128] = template

                                    # Create a colored diff image
                                    x3, y3 = x2 + 128 + pad, y_offset
                                    # Create a colorized diff highlighting differences
                                    diff = cv2.absdiff(hero_icon_resized, template)
                                    # Make it more visible by scaling
                                    diff = cv2.multiply(diff, 2)
                                    combined[y3:y3+72, x3:x3+128] = diff

                                    break

                # Add text labels
                font = cv2.FONT_HERSHEY_SIMPLEX
                font_scale = 0.5
                font_thickness = 1
                font_color = (0, 0, 0)  # Black text

                # Label for source
                cv2.putText(combined, "Source", (x1, y1+72+20),
                            font, font_scale, font_color, font_thickness)

                # Label for template
                template_text = f"{match['hero_localized_name']} ({match['variant']})"
                cv2.putText(combined, template_text, (x2, y2+72+20),
                            font, font_scale, font_color, font_thickness)

                # Label for template with match score
                score_text = f"Match score: {match['match_score']:.3f}"
                cv2.putText(combined, score_text, (x2, y2+72+40),
                            font, font_scale, font_color, font_thickness)

                # Label for diff
                cv2.putText(combined, "Difference", (x3, y3+72+20),
                            font, font_scale, font_color, font_thickness)

            # Save the combined image
            # Include team and position in filename if available
            team_pos = ""
            if len(top_matches) > 0 and 'team' in top_matches[0] and 'position' in top_matches[0]:
                team = top_matches[0]['team']
                pos = top_matches[0]['position'] + 1
                team_pos = f"{team}_pos{pos}_"

            # Create unique name including the top match
            top_match = top_matches[0] if top_matches else {'hero_localized_name': 'unknown', 'variant': 'unknown'}
            save_debug_image(combined, f"template_match_{team_pos}{top_match['hero_localized_name']}_{top_match['variant']}".replace(" ", "_"))

        # Log top matches for debugging
        if debug:
            logger.debug(f"Top {len(top_matches)} matches: " +
                       ", ".join([f"{m['hero_localized_name']} ({m['variant']}): {m['match_score']:.3f}"
                                 for m in top_matches]))

        return top_matches
    except Exception as e:
        logger.error(f"Error getting top hero matches: {e}")
        return []
    finally:
        # Remove this since we've removed the corresponding start timer
        # performance_timer.stop('get_top_hero_matches')
        pass

def match_template(args):
    """Worker function for parallel template matching"""
    if len(args) == 8:
        hero_icon, template_with_border, hero, variant_name, hero_id, hero_name, hero_localized_name, border_size = args
        template = template_with_border  # Use the bordered template
    else:
        hero_icon, template, hero, variant_name, hero_id, hero_name, hero_localized_name = args
        border_size = 0

    # Skip if template is None
    if template is None:
        return {'match_score': 0}

    # Perform template matching with the bordered template
    if border_size > 0:
        # When using a bordered template, search for the smaller hero_icon inside the larger template_with_border
        # This allows the algorithm to find the optimal position of the hero within the bordered area
        result = cv2.matchTemplate(template, hero_icon, cv2.TM_CCORR_NORMED)
        _, score, _, _ = cv2.minMaxLoc(result)
    else:
        # Legacy path for backward compatibility - search template in hero_icon
        result = cv2.matchTemplate(hero_icon, template, cv2.TM_CCORR_NORMED)
        _, score, _, _ = cv2.minMaxLoc(result)

    return {
        'hero_id': hero_id,
        'hero_name': hero_name,
        'hero_localized_name': hero_localized_name,
        'variant': variant_name,
        'match_score': score
    }

def resolve_hero_duplicates(hero_candidates, debug=False):
    """
    Resolve duplicate hero matches across all positions.

    This function ensures each hero appears only once by:
    1. Starting with the highest confidence matches
    2. If a duplicate is found, using the next best match for the position with lower confidence
    3. Repeating until all positions have unique heroes or run out of candidates

    Args:
        hero_candidates: List of lists, where each inner list contains match candidates for a position
        debug: Whether to output debug information

    Returns:
        list: List of identified heroes with no duplicates
    """
    # Flatten positions for processing
    positions = []
    for i, candidates in enumerate(hero_candidates):
        if candidates:  # Skip empty positions
            team = candidates[0]['team']
            pos = candidates[0]['position']
            # Store (index, team, position, candidates)
            positions.append((i, team, pos, candidates))

    # Sort positions by the confidence of their best match (descending)
    positions.sort(key=lambda x: x[3][0]['match_score'] if x[3] else 0, reverse=True)

    # Keep track of assigned heroes to avoid duplicates
    assigned_heroes = set()
    resolved_heroes = []

    # Track which positions had to use alternate matches
    alternates_used = []

    # Process positions in order of confidence
    for idx, team, pos, candidates in positions:
        if not candidates:
            continue

        # Try to find a non-duplicate hero for this position
        for candidate_idx, candidate in enumerate(candidates):
            hero_key = f"{candidate['hero_id']}_{candidate['variant']}"

            if hero_key not in assigned_heroes:
                # Found a unique hero, use it
                resolved_heroes.append(candidate)
                assigned_heroes.add(hero_key)

                # Log if we had to use an alternate match
                if candidate_idx > 0:
                    prev_match = candidates[0]
                    logger.info(f"Used alternate match for {team} position {pos+1}: "
                               f"{candidate['hero_localized_name']} ({candidate['variant']}) "
                               f"with score {candidate['match_score']:.3f} instead of "
                               f"{prev_match['hero_localized_name']} ({prev_match['variant']}) "
                               f"with score {prev_match['match_score']:.3f}")

                    alternates_used.append({
                        'team': team,
                        'position': pos,
                        'used': {
                            'hero': candidate['hero_localized_name'],
                            'variant': candidate['variant'],
                            'score': candidate['match_score']
                        },
                        'instead_of': {
                            'hero': prev_match['hero_localized_name'],
                            'variant': prev_match['variant'],
                            'score': prev_match['match_score']
                        }
                    })
                break
        else:
            # If we couldn't find a unique hero, log the issue
            logger.warning(f"Could not find a unique hero for {team} position {pos+1}")

    # Log summary of alternate matches used
    if alternates_used and debug:
        logger.debug(f"Used {len(alternates_used)} alternate matches to resolve duplicates:")
        for alt in alternates_used:
            logger.debug(f"  {alt['team']} pos {alt['position']+1}: "
                       f"{alt['used']['hero']} ({alt['used']['score']:.3f}) "
                       f"instead of {alt['instead_of']['hero']} ({alt['instead_of']['score']:.3f})")

    return resolved_heroes

def extract_player_name(top_bar, center_x, team, position, debug=False):
    """
    Extract the player name from the bottom portion of a hero portrait.

    Args:
        top_bar: The top bar image containing all heroes
        center_x: X-coordinate of the center of the frame
        team: "Radiant" or "Dire"
        position: Position index (0-4)
        debug: Whether to save debug images

    Returns:
        string: The extracted player name or None if not found
    """
    try:
        # Get dimensions of the input image
        height, width = top_bar.shape[:2]

        # Get player name area coordinates
        x_start, player_y_start, player_width, player_height = get_player_name_area_coordinates(
            top_bar, center_x, team, position)

        # Get the player name area
        player_area = top_bar[player_y_start:player_y_start+player_height,
                             x_start:x_start+player_width]

        if debug:
            save_debug_image(player_area, f"{team.lower()}_pos{position+1}_player_area")

        # Try to extract text if Tesseract is available
        player_name = None
        if TESSERACT_AVAILABLE:
            try:
                # Convert to grayscale for better OCR
                gray = cv2.cvtColor(player_area, cv2.COLOR_BGR2GRAY)

                # Apply a less aggressive levels adjustment to preserve 'o' characters
                # Using more conservative values to avoid 'o' looking like 'a'
                levels_adjusted = adjust_levels(gray, 80, 220, 3.0)

                # Apply threshold with a higher value to better separate text
                _, thresh = cv2.threshold(levels_adjusted, 150, 255, cv2.THRESH_BINARY_INV)

                # Apply morphological operations to clean up the text
                kernel = np.ones((1, 1), np.uint8)
                thresh = cv2.morphologyEx(thresh, cv2.MORPH_OPEN, kernel)

                if debug:
                    save_debug_image(levels_adjusted, f"{team.lower()}_pos{position+1}_player_levels")
                    save_debug_image(thresh, f"{team.lower()}_pos{position+1}_player_thresh")
                # Configure tesseract for player names
                # Use --oem 3 for LSTM neural net mode and --psm 7 for single line of text
                # First try with English only
                eng_config = r'--oem 3 --psm 7 -l eng'

                # Get English OCR results with confidence data
                eng_data = pytesseract.image_to_data(thresh, config=eng_config, output_type=pytesseract.Output.DICT)

                # Check if any text was detected in English
                eng_confidences = [conf for conf, text in zip(eng_data['conf'], eng_data['text']) if text.strip()]

                # Calculate average confidence for English if we have results
                eng_avg_confidence = 0
                if eng_confidences:
                    eng_avg_confidence = sum(eng_confidences) / len(eng_confidences)
                    # Join all text parts that have confidence
                    player_name = ' '.join([text for conf, text in
                                          zip(eng_data['conf'], eng_data['text'])
                                          if text.strip() and conf > 0]).strip()

                    logger.debug(f"English OCR confidence: {eng_avg_confidence:.2f}")

                # Only try Russian if English confidence is low (below 60%)
                if not eng_confidences or eng_avg_confidence < 60:
                    logger.debug("Low English confidence, trying Russian")
                    rus_config = r'--oem 3 --psm 7 -l rus'
                    rus_data = pytesseract.image_to_data(thresh, config=rus_config, output_type=pytesseract.Output.DICT)

                    # Check if any text was detected in Russian
                    rus_confidences = [conf for conf, text in zip(rus_data['conf'], rus_data['text']) if text.strip()]

                    if rus_confidences:
                        rus_avg_confidence = sum(rus_confidences) / len(rus_confidences)
                        rus_text = ' '.join([text for conf, text in
                                           zip(rus_data['conf'], rus_data['text'])
                                           if text.strip() and conf > 0]).strip()

                        logger.debug(f"Russian OCR confidence: {rus_avg_confidence:.2f}")

                        # Use Russian result if it has higher confidence
                        if not eng_confidences or rus_avg_confidence > eng_avg_confidence:
                            player_name = rus_text
                            logger.debug("Selected Russian text due to higher confidence")

                # If we still don't have a player name, try with both languages as fallback
                if not player_name:
                    fallback_config = r'--oem 3 --psm 7 -l eng+rus'
                    player_name = pytesseract.image_to_string(thresh, config=fallback_config).strip()
                    logger.debug("Using fallback OCR with both languages")

                # Clean up player name
                if player_name:
                    # Remove special characters and normalize
                    player_name = re.sub(r'[^\w\s\-\.]', '', player_name).strip()

                    # If name is very short or very long, it might be an error
                    if len(player_name) < 2 or len(player_name) > 20:
                        logger.warning(f"Suspicious player name length: '{player_name}' ({len(player_name)} chars)")
                        if len(player_name) < 2:
                            player_name = None
            except Exception as e:
                logger.error(f"Error extracting player name with OCR: {e}")
                player_name = None

        return player_name
    except Exception as e:
        logger.error(f"Error extracting player name for {team} position {position+1}: {e}")
        return None

def get_player_name_area_coordinates(top_bar, center_x, team, position):
    """
    Helper function to calculate the coordinates for player name area.
    This is used by both extract_player_name and annotate_player_name_areas.

    Args:
        top_bar: The top bar image containing all heroes
        center_x: X-coordinate of the center of the frame
        team: "Radiant" or "Dire"
        position: Position index (0-4)

    Returns:
        tuple: (x_start, y_start, width, height) for player name area
    """
    # Get dimensions of the input image
    height, width = top_bar.shape[:2]
    # Calculate the position of the hero
    if team == "Radiant":
        # Radiant heroes are on the left side
        x_start = center_x - CLOCK_LEFT_EXTEND - (5-position) * (HERO_WIDTH + HERO_GAP) + SKEW_ANGLE_DEGREES
        # Account for skew in Radiant side
        skew_offset = int(HERO_ACTUAL_HEIGHT * math.tan(math.radians(SKEW_ANGLE_DEGREES)))
        x_start += skew_offset // 2  # Adjust for skew to center the name under the portrait
    else:  # Dire
        # Dire heroes are on the right side
        x_start = center_x + CLOCK_RIGHT_EXTEND + position * (HERO_WIDTH + HERO_GAP) - SKEW_ANGLE_DEGREES
        # Account for skew in Dire side
        skew_offset = int(HERO_ACTUAL_HEIGHT * math.tan(math.radians(SKEW_ANGLE_DEGREES)))
        x_start -= skew_offset // 2  # Adjust for skew to center the name under the portrait

    # Define the player name location relative to the hero portrait
    # Player name is in the bottom part of the hero portrait section
    player_y_start = HERO_TOP_PADDING + HERO_ACTUAL_HEIGHT + 5  # Start below the hero portrait
    player_height = 26   # Reasonable height for player name
    player_width = HERO_WIDTH  # Slightly narrower than hero width to account for spacing

    # Make sure we're within bounds
    if x_start < 0:
        logger.warning("Player name x position is negative, adjusting")
        x_start = 0

    if x_start + player_width > width:
        logger.warning("Player name extends beyond frame width, adjusting")
        player_width = width - x_start

    if player_y_start + player_height > height:
        logger.warning("Player name extends beyond frame height, adjusting")
        player_height = height - player_y_start

    return x_start, player_y_start, player_width, player_height

def annotate_player_name_areas(top_bar, center_x, debug=False):
    """
    Create an annotated version of the top bar with 1px outlines around each player name area.

    Args:
        top_bar: The top bar image containing all heroes
        center_x: X-coordinate of the center of the frame
        debug: Whether to save debug images

    Returns:
        Annotated image with player name areas outlined
    """
    try:
        # Start with the existing hero bar
        visualization = top_bar.copy()

        # Draw outlines for both teams
        for team in ["Radiant", "Dire"]:
            for position in range(5):
                # Get player name area coordinates
                x_start, player_y_start, player_width, player_height = get_player_name_area_coordinates(
                    top_bar, center_x, team, position)

                # Draw 1px outline around the player name area
                color = (0, 255, 0) if team == "Radiant" else (0, 0, 255)  # Green for Radiant, Red for Dire
                cv2.rectangle(visualization,
                             (x_start, player_y_start),
                             (x_start + player_width, player_y_start + player_height),
                             color, 1)  # 1px outline

                # Add text label
                cv2.putText(visualization, f"{team[0]}{position+1} Player",
                           (x_start, player_y_start - 5),
                           cv2.FONT_HERSHEY_SIMPLEX, 0.4, color, 1)

        # Save the visualization
        if debug:
            save_debug_image(visualization, "top_bar_player_name_areas_outlined", "Player name areas outlined with 1px border")

        return visualization
    except Exception as e:
        logger.error(f"Error creating player name area annotation: {e}")
        return top_bar

def extract_team_captains_from_frame(frame_path, debug=False):
    """Extract team captain names from the best frame's hero top bar.

    Captains are defined as the first (left-most) player for Radiant and
    the first (right-most) player for Dire in the hero top bar.

    Returns a dict like { 'Radiant': name_or_None, 'Dire': name_or_None }.
    """
    try:
        frame = load_image(frame_path)
        if frame is None:
            logger.warning(f"Could not load frame for captain extraction: {frame_path}")
            return {}

        success, top_bar, center_x = extract_hero_bar(frame, debug=debug)
        if not success or top_bar is None:
            logger.warning("Could not extract top bar for captain extraction")
            return {}

        captains = {}
        if TESSERACT_AVAILABLE:
            # Radiant captain at position 0
            captains['Radiant'] = extract_player_name(top_bar, center_x, 'Radiant', 0, debug=debug)
            # Dire captain at position 0
            captains['Dire'] = extract_player_name(top_bar, center_x, 'Dire', 0, debug=debug)
        else:
            logger.debug("Tesseract unavailable; cannot OCR captain names")

        return captains
    except Exception as e:
        logger.error(f"Error extracting team captains: {e}")
        return {}

def process_frame_for_heroes(frame_path, debug=False):
    """
    Process a single frame to identify heroes.

    Args:
        frame_path: Path to the frame image
        debug: Whether to save debug images

    Returns:
        list: List of identified heroes with confidence scores
    """
    performance_timer.start('process_frame')
    try:
        # Load the frame using our custom function to avoid iCCP warnings
        performance_timer.start('load_frame')
        frame = load_image(frame_path)
        performance_timer.stop('load_frame')

        if frame is None:
            logger.error(f"Could not load frame: {frame_path}")
            return []

        # Load heroes data
        performance_timer.start('load_heroes_data')
        heroes_data = load_heroes_data()
        performance_timer.stop('load_heroes_data')

        if not heroes_data:
            logger.error("Could not load heroes data")
            return []

        # Extract the hero bar
        performance_timer.start('extract_hero_bar')
        success, top_bar, center_x = extract_hero_bar(frame, debug=debug)
        performance_timer.stop('extract_hero_bar')

        if not success or top_bar is None:
            logger.warning(f"Could not extract hero bar from frame: {frame_path}")
            return []

        # Create the annotated version with rank areas outlined
        if debug:
            performance_timer.start('annotate_rank_areas')
            annotated_top_bar = annotate_rank_areas(top_bar, center_x, debug=debug)
            performance_timer.stop('annotate_rank_areas')
            save_debug_image(annotated_top_bar, "top_bar_annotated_with_ranks")

            # Create annotated version with player name areas outlined
            performance_timer.start('annotate_player_name_areas')
            annotated_player_names = annotate_player_name_areas(top_bar, center_x, debug=debug)
            performance_timer.stop('annotate_player_name_areas')
            save_debug_image(annotated_player_names, "top_bar_annotated_with_player_names")

        # Extract hero icons
        performance_timer.start('extract_hero_icons')
        hero_icons = extract_hero_icons(top_bar, center_x, debug=debug)
        performance_timer.stop('extract_hero_icons')

        if not hero_icons:
            logger.warning(f"No hero icons extracted from frame: {frame_path}")
            return []

        # Identify each hero with top matches
        performance_timer.start('identify_all_heroes')

        # Store all candidates for each position
        hero_candidates = []

        # Store rank banners and text for each position when in debug mode
        rank_data = {}

        # Read every rank badge off the full frame by matching Radiance glyphs, ahead of
        # the Tesseract fallback below. Tesseract is at its worst on the four-digit
        # standings this path sees most: on a verified Russian frame it read
        # "Ранг: 3 761" as 3762, while glyph matching got all ten right. Slot order here
        # is _compute_top_bar_rank_boxes order — Radiant 0-4 then Dire 0-4.
        font_ranks = [None] * 10
        if os.environ.get("EXTRACT_RANK_BANNERS", "").lower() in ("1", "true", "yes"):
            performance_timer.start('rank_font_exact')
            fh, fw = frame.shape[:2]
            for idx, box in enumerate(_compute_top_bar_rank_boxes(fw, fh)):
                font_ranks[idx] = _read_rank_font_exact(frame, *box)
            performance_timer.stop('rank_font_exact')

        templates = _prepare_match_templates(heroes_data)
        with ThreadPoolExecutor(max_workers=min(os.cpu_count() or 4, 4)) as pool:
            for team, position, hero_icon in hero_icons:
                # Only extract rank banner once during debugging, not twice
                if debug and os.environ.get("EXTRACT_RANK_BANNERS", "").lower() in ("1", "true", "yes"):
                    performance_timer.start('crop_rank_banner')
                    rank_banner = crop_rank_banner(top_bar, center_x, team, position, debug=debug)
                    performance_timer.stop('crop_rank_banner')

                    if rank_banner is not None:
                        logger.debug(f"Rank banner extracted for {team} position {position+1}, size: {rank_banner.shape[:2]}")

                        # Store the data for later use to avoid duplicate calls
                        position_key = f"{team}_{position}"
                        rank_data[position_key] = {
                            'banner': rank_banner,
                            'shape': rank_banner.shape[:2],
                            'rank_number': None,
                            'rank_text': None
                        }

                        # Prefer the glyph-matched read; fall back to OCR per slot.
                        slot = position if team == "Radiant" else 5 + position
                        rank_number = font_ranks[slot]
                        rank_text = f"Rank {rank_number}" if rank_number is not None else None
                        if rank_number is None and TESSERACT_AVAILABLE:
                            performance_timer.start('extract_rank_text')
                            rank_number, rank_text = extract_rank_text(rank_banner, debug=debug)
                            performance_timer.stop('extract_rank_text')

                        if rank_number:
                            logger.debug(f"Rank detected for {team} position {position+1}: {rank_number}")
                            rank_data[position_key]['rank_number'] = rank_number
                            rank_data[position_key]['rank_text'] = rank_text

                # Get top matches for this hero position, not just the best match
                performance_timer.start('get_top_hero_matches')
                hero_matches = get_top_hero_matches(
                    hero_icon, heroes_data, debug=debug, prepared_templates=templates, executor=pool,
                )
                performance_timer.stop('get_top_hero_matches')

                if hero_matches:
                    # Add team and position information to all candidates
                    for match in hero_matches:
                        match['team'] = team
                        match['position'] = position

                    # Store candidate matches for this position
                    hero_candidates.append(hero_matches)
                    logger.debug(f"Found {len(hero_matches)} potential matches for {team} hero at position {position+1}")
                    logger.debug(f"Top match: {hero_matches[0]['hero_localized_name']} ({hero_matches[0]['variant']}) "
                               f"(confidence: {hero_matches[0]['match_score']:.3f})")
                else:
                    logger.debug(f"Could not identify {team} hero at position {position+1}")
                    # Add empty list as placeholder
                    hero_candidates.append([])

        # Release the bordered images before running OCR.
        del templates

        # Resolve duplicates to ensure each hero appears only once
        identified_heroes = resolve_hero_duplicates(hero_candidates, debug=debug)

        # Extract and store player names and rank banners for the final identified heroes
        if TESSERACT_AVAILABLE:
            for hero in identified_heroes:
                team = hero['team']
                position = hero['position']
                slot = position if team == "Radiant" else 5 + position

                # Extract player name for this hero position
                performance_timer.start('extract_player_name')
                player_name = extract_player_name(top_bar, center_x, team, position, debug=debug)
                performance_timer.stop('extract_player_name')

                if player_name:
                    # Store the player name
                    hero['player_name'] = player_name
                    logger.debug(f"Player name detected for {team} position {position+1}: {player_name}")

                # Check if we already have rank data for this position (from debug mode)
                position_key = f"{team}_{position}"
                if debug and os.environ.get("EXTRACT_RANK_BANNERS", "").lower() in ("1", "true", "yes") and position_key in rank_data:
                    # Use the stored rank data
                    hero['rank_banner_shape'] = rank_data[position_key]['shape']
                    if rank_data[position_key]['rank_number'] is not None:
                        hero['rank'] = rank_data[position_key]['rank_number']
                        hero['rank_text'] = rank_data[position_key]['rank_text']

                    # Save a debug image with the hero name for easier identification
                    rank_info = f"_rank{hero.get('rank', 'unknown')}" if 'rank' in hero else ""
                    save_debug_image(rank_data[position_key]['banner'],
                                    f"{team.lower()}_pos{position+1}_{hero['hero_localized_name'].replace(' ', '_')}{rank_info}_rank_banner")

                # Extract rank banner for this hero position, only if we haven't already done it in debug mode
                elif os.environ.get("EXTRACT_RANK_BANNERS", "").lower() in ("1", "true", "yes"):
                    performance_timer.start('crop_rank_banner')
                    rank_banner = crop_rank_banner(top_bar, center_x, team, position, debug=False)
                    performance_timer.stop('crop_rank_banner')

                    if rank_banner is not None:
                        # Store the shape of the rank banner
                        hero['rank_banner_shape'] = rank_banner.shape[:2]

                        # Prefer the glyph-matched read; only pay for Tesseract on the
                        # slots it declined. Most declines are slots with no badge drawn
                        # at all (unranked / "Not Calibrated"), which Tesseract also
                        # rejects, so this is a small cost for a meaningful accuracy win.
                        rank_number = font_ranks[slot]
                        rank_text = f"Rank {rank_number}" if rank_number is not None else None
                        if rank_number is None:
                            performance_timer.start('extract_rank_text')
                            rank_number, rank_text = extract_rank_text(rank_banner, debug=debug)
                            performance_timer.stop('extract_rank_text')

                        # Store the rank information
                        if rank_number is not None:
                            hero['rank'] = rank_number
                            hero['rank_text'] = rank_text

                        # Save a debug image with the hero name for easier identification
                        if debug:
                            rank_info = f"_rank{hero.get('rank', 'unknown')}" if 'rank' in hero else ""
                            save_debug_image(rank_banner, f"{team.lower()}_pos{position+1}_{hero['hero_localized_name'].replace(' ', '_')}{rank_info}_rank_banner")

        # Sort by team and position
        identified_heroes.sort(key=lambda h: (h['team'] == 'Dire', h['position']))

        return identified_heroes
    except Exception as e:
        logger.error(f"Error processing frame for heroes: {e}")
        return []
    finally:
        duration = performance_timer.stop('process_frame')
        logger.info(f"Frame processing completed in {duration:.3f} seconds")

_IN_GAME_TEMPLATES = None


def load_in_game_templates():
    """Full-portrait hero templates (base + alt/persona variants) for in-game matching.

    The picking path matches a cropped face region (crop_hero_portrait) because its
    bar shows large loadout portraits. The de-skewed in-game icon is already a tight
    face, so it matches best against the *whole* portrait — these are the raw portrait
    variant files resized to 128x72 with a black border for slide matching. Including
    alt/persona variants is what lets arcana/persona icons (e.g. Terrorblade arcana)
    match. Cached in memory after first load.
    """
    global _IN_GAME_TEMPLATES
    if _IN_GAME_TEMPLATES is not None:
        return _IN_GAME_TEMPLATES
    heroes_data = load_heroes_data()
    templates = []
    bs = IN_GAME_BORDER_SIZE
    for hero in (heroes_data or []):
        hid = hero.get('id')
        for path in sorted(HEROES_DIR.glob(f"{hid}_*.png")):
            img = load_image(str(path))
            if img is None:
                continue
            tpl = cv2.resize(img, (128, 72))
            bordered = cv2.copyMakeBorder(tpl, bs, bs, bs, bs, cv2.BORDER_CONSTANT, value=[0, 0, 0])
            templates.append((hid, hero.get('name'), hero.get('localized_name'), bordered))
    _IN_GAME_TEMPLATES = templates
    logger.info(f"Loaded {len(templates)} in-game hero templates")
    return templates


def match_in_game_icon(icon, templates, top_n=3):
    """Top-N hero matches for a de-skewed in-game icon via TM_CCOEFF_NORMED slide.

    The icon (128x72) slides within each bordered template to tolerate small
    alignment error. CCOEFF (mean-subtracted) discriminates these small icons far
    better than the picking path's CCORR. variant is left blank so duplicate
    resolution keys on hero_id (one slot per hero regardless of which variant won).
    """
    resized = cv2.resize(icon, (128, 72))
    results = []
    for hid, hname, hloc, bordered in templates:
        res = cv2.matchTemplate(bordered, resized, cv2.TM_CCOEFF_NORMED)
        _, score, _, _ = cv2.minMaxLoc(res)
        results.append({
            'hero_id': hid, 'hero_name': hname, 'hero_localized_name': hloc,
            'variant': '', 'match_score': float(score),
        })
    results.sort(key=lambda r: r['match_score'], reverse=True)
    return results[:top_n]


def process_frame_for_in_game_heroes(frame_path, debug=False, frame=None):
    """
    Identify the 10 heroes from the live in-game top HUD bar of a single frame.

    De-skews each top-bar slot (extract_in_game_hero_icons) and matches the upright
    icon against full-portrait templates with CCOEFF (match_in_game_icon), then
    resolves duplicates. Skips the picking-only player-name / rank steps,
    which target the larger loadout layout and aren't legible on the in-game bar.
    Returns hero dicts (team, position, hero_id, hero_localized_name, match_score).

    ``frame`` may be passed pre-decoded to avoid re-reading the file.
    """
    performance_timer.start('process_in_game_frame')
    try:
        if frame is None:
            frame = load_image(frame_path)
        if frame is None:
            logger.error(f"Could not load frame: {frame_path}")
            return []

        templates = load_in_game_templates()
        if not templates:
            logger.error("No in-game hero templates available")
            return []

        hero_icons = extract_in_game_hero_icons(frame, debug=debug)
        if not hero_icons:
            logger.warning(f"No in-game hero icons extracted from frame: {frame_path}")
            return []

        # Match the 10 slots concurrently; cv2.matchTemplate releases the GIL, so
        # threads give a near-linear speedup (mirrors the picking path).
        def _match_slot(slot):
            team, position, hero_icon = slot
            matches = match_in_game_icon(hero_icon, templates)
            for m in matches:
                m['team'] = team
                m['position'] = position
            return matches

        max_workers = min(os.cpu_count() or 4, 4)
        with ThreadPoolExecutor(max_workers=max_workers) as executor:
            hero_candidates = list(executor.map(_match_slot, hero_icons))

        identified_heroes = resolve_hero_duplicates(hero_candidates, debug=debug)
        identified_heroes.sort(key=lambda h: (h['team'] == 'Dire', h['position']))
        return identified_heroes
    except Exception as e:
        logger.error(f"Error processing frame for in-game heroes: {e}")
        return []
    finally:
        duration = performance_timer.stop('process_in_game_frame')
        logger.info(f"In-game frame processing completed in {duration:.3f} seconds")


def _sample_clip_frames(clip_details, count=None):
    """Extract frames spread across a clip, for picking the best one to analyse.

    Returns [] rather than raising when the clip can't be downloaded — the caller still
    has frame 0 and should carry on.
    """
    count = count or SAMPLE_FRAME_COUNT
    clip_path = download_clip(clip_details)
    duration = clip_details.get('duration') or 0
    # A 60s clip at count=8 lands ~7s apart, comfortably finer than the ~30s the
    # roster panel is on screen.
    interval = max(1, int(duration / count)) if duration else 5
    return extract_frames(clip_path, clip_details=clip_details, frame_interval=interval)


def build_players_from_heroes(heroes):
    """Project detected heroes into the user-facing players[] view (1-indexed
    position). Optional rank/player_name/low_confidence are included only
    when present, so it serves both the picking path and the sparser in-game path.
    """
    players = []
    for hero in heroes:
        player = {
            'position': hero['position'] + 1,
            'team': hero['team'],
            'hero': hero['hero_localized_name'],
            'hero_id': hero['hero_id'],
        }
        if 'rank' in hero:
            player['rank'] = hero['rank']
        if 'player_name' in hero:
            player['player_name'] = hero['player_name']
        if hero.get('low_confidence'):
            player['low_confidence'] = True
        players.append(player)
    return players

def detect_hero_color_bars(frame_path, expected_colors, debug=False):
    """
    Detect hero color bars in the top padding section of hero portraits.

    This function checks if a frame contains the expected color bars for all heroes.
    The color bars are located in the top 6px of each hero portrait.

    Args:
        frame_path: Path to the frame image
        expected_colors: Dictionary of expected colors for each team and position
        debug: Whether to save debug images

    Returns:
        tuple: (match_score, detected_colors)
            - match_score: Float between 0.0 and 1.0 indicating how well this frame matches expected colors
            - detected_colors: Dictionary of detected colors for each team and position
    """
    performance_timer.start('detect_hero_color_bars')
    try:
        # Load the frame
        frame = load_image(frame_path)
        if frame is None:
            logger.error(f"Could not load frame: {frame_path}")
            return 0.0, {}

        # Extract the hero bar
        success, top_bar, center_x = extract_hero_bar(frame, debug=debug)
        if not success or top_bar is None:
            logger.warning(f"Could not extract hero bar from frame: {frame_path}")
            return 0.0, {}

        # Extract positions for hero color bars (similar to extract_hero_icons but we only need the top padding area)
        height, width = top_bar.shape[:2]
        detected_colors = {
            "Radiant": {},
            "Dire": {}
        }

        # Calculate skew offset based on height (we're only looking at the top so skew is minimal)
        skew_offset = int(np.tan(np.radians(SKEW_ANGLE_DEGREES)) * HERO_TOP_PADDING)

        # Create a visualization image if in debug mode
        if debug:
            visualization = top_bar.copy()
            cv2.line(visualization, (center_x, 0), (center_x, height), (0, 255, 255), 2)

        # Check Radiant heroes (left side, 5 heroes)
        matches = 0
        total_positions = 10  # 5 Radiant + 5 Dire
        color_similarities = []

        for i in range(5):
            # Calculate position based on center and hero width
            x_start = center_x - CLOCK_LEFT_EXTEND - (5-i) * (HERO_WIDTH + HERO_GAP)

            # Extract the color bar area (top padding only)
            color_bar = top_bar[0:HERO_TOP_PADDING, x_start:x_start+HERO_WIDTH]

            # Skip if empty
            if color_bar.size == 0:
                continue

            # Find the dominant color in the center of the color bar
            # We take a small region in the middle to avoid gradient edges
            mid_width = HERO_WIDTH // 2
            mid_section = color_bar[:, mid_width-10:mid_width+10]

            # Get the average color in BGR format
            avg_color = cv2.mean(mid_section)[:3]
            # Convert BGR to RGB for comparison with expected colors
            avg_color_rgb = (int(avg_color[2]), int(avg_color[1]), int(avg_color[0]))

            # Store the detected color
            detected_colors["Radiant"][i] = avg_color_rgb

            # Check if this color is close to the expected color for this position
            expected_color_hex = expected_colors["Radiant"][i]
            # Convert hex to RGB
            expected_color_rgb = tuple(int(expected_color_hex.lstrip('#')[j:j+2], 16) for j in (0, 2, 4))

            # Calculate color similarity (Euclidean distance)
            color_distance = sum((a - b) ** 2 for a, b in zip(avg_color_rgb, expected_color_rgb)) ** 0.5
            max_distance = 442  # Max possible distance in RGB space is sqrt(255^2 * 3)
            color_similarity = 1.0 - (color_distance / max_distance)
            color_similarities.append(color_similarity)

            # Use a higher threshold for what counts as a match (0.8 instead of 0.7)
            if color_similarity > 0.8:
                matches += 1

            # Draw rectangle in debug mode
            if debug:
                # Draw rectangle for the color bar area
                cv2.rectangle(visualization, (x_start, 0), (x_start+HERO_WIDTH, HERO_TOP_PADDING),
                             (int(avg_color[0]), int(avg_color[1]), int(avg_color[2])), -1)
                # Add color info text
                cv2.putText(visualization, f"R{i+1}: {avg_color_rgb}", (x_start, HERO_TOP_PADDING+15),
                           cv2.FONT_HERSHEY_SIMPLEX, 0.4, (255, 255, 255), 1)
                # Add similarity score
                cv2.putText(visualization, f"{color_similarity:.2f}", (x_start, HERO_TOP_PADDING+30),
                           cv2.FONT_HERSHEY_SIMPLEX, 0.4, (255, 255, 255), 1)
                # Indicate if it's a match or not
                cv2.putText(visualization, "✓" if color_similarity > 0.8 else "✗",
                          (x_start + HERO_WIDTH - 15, HERO_TOP_PADDING+30),
                          cv2.FONT_HERSHEY_SIMPLEX, 0.4,
                          (0, 255, 0) if color_similarity > 0.8 else (0, 0, 255), 1)

        # Check Dire heroes (right side, 5 heroes)
        for i in range(5):
            # Calculate position based on center and hero width
            x_start = center_x + CLOCK_RIGHT_EXTEND + i * (HERO_WIDTH + HERO_GAP)

            # Extract the color bar area (top padding only)
            color_bar = top_bar[0:HERO_TOP_PADDING, x_start:x_start+HERO_WIDTH]

            # Skip if empty
            if color_bar.size == 0:
                continue

            # Find the dominant color in the center of the color bar
            # We take a small region in the middle to avoid gradient edges
            mid_width = HERO_WIDTH // 2
            mid_section = color_bar[:, mid_width-10:mid_width+10]

            # Get the average color in BGR format
            avg_color = cv2.mean(mid_section)[:3]
            # Convert BGR to RGB for comparison with expected colors
            avg_color_rgb = (int(avg_color[2]), int(avg_color[1]), int(avg_color[0]))

            # Store the detected color
            detected_colors["Dire"][i] = avg_color_rgb

            # Check if this color is close to the expected color for this position
            expected_color_hex = expected_colors["Dire"][i]
            # Convert hex to RGB
            expected_color_rgb = tuple(int(expected_color_hex.lstrip('#')[j:j+2], 16) for j in (0, 2, 4))

            # Calculate color similarity (Euclidean distance)
            color_distance = sum((a - b) ** 2 for a, b in zip(avg_color_rgb, expected_color_rgb)) ** 0.5
            max_distance = 442  # Max possible distance in RGB space is sqrt(255^2 * 3)
            color_similarity = 1.0 - (color_distance / max_distance)
            color_similarities.append(color_similarity)

            # Use a higher threshold for what counts as a match (0.8 instead of 0.7)
            if color_similarity > 0.8:
                matches += 1

            # Draw rectangle in debug mode
            if debug:
                # Draw rectangle for the color bar area
                cv2.rectangle(visualization, (x_start, 0), (x_start+HERO_WIDTH, HERO_TOP_PADDING),
                             (int(avg_color[0]), int(avg_color[1]), int(avg_color[2])), -1)
                # Add color info text
                cv2.putText(visualization, f"D{i+1}: {avg_color_rgb}", (x_start, HERO_TOP_PADDING+15),
                           cv2.FONT_HERSHEY_SIMPLEX, 0.4, (255, 255, 255), 1)
                # Add similarity score
                cv2.putText(visualization, f"{color_similarity:.2f}", (x_start, HERO_TOP_PADDING+30),
                           cv2.FONT_HERSHEY_SIMPLEX, 0.4, (255, 255, 255), 1)
                # Indicate if it's a match or not
                cv2.putText(visualization, "✓" if color_similarity > 0.8 else "✗",
                          (x_start + HERO_WIDTH - 15, HERO_TOP_PADDING+30),
                          cv2.FONT_HERSHEY_SIMPLEX, 0.4,
                          (0, 255, 0) if color_similarity > 0.8 else (0, 0, 255), 1)

        # Save the visualization
        if debug:
            save_debug_image(visualization, "hero_color_bars", f"Match score: {matches}/{total_positions}")

        # Add color similarities to the detected colors output for debugging
        detected_colors["color_similarities"] = {i: float(color_similarities[i]) for i in range(len(color_similarities))}
        detected_colors["average_similarity"] = float(sum(color_similarities) / len(color_similarities)) if color_similarities else 0

        # Calculate overall match score
        match_score = matches / total_positions
        logger.debug(f"Frame {frame_path} color bar match score: {match_score:.2f} ({matches}/{total_positions} matches)")

        return match_score, detected_colors
    except Exception as e:
        logger.error(f"Error detecting hero color bars: {e}")
        return 0.0, {}
    finally:
        performance_timer.stop('detect_hero_color_bars')

def process_frames_for_heroes(frame_paths, debug=False):
    """
    Process multiple frames to identify heroes.

    Scans frames in reverse order (last to first) to find a frame with
    a perfect match for hero color bars (10/10 matches), then processes
    only that frame for hero identification.

    Args:
        frame_paths: List of paths to frame images
        debug: Whether to save debug images

    Returns:
        tuple: (heroes, best_frame_info)
            - heroes: List of identified heroes from the best frame
            - best_frame_info: Dictionary containing the best frame details:
                - frame_index: Index of the best frame in frame_paths
                - frame_path: Path to the best frame
                - match_score: Color bar match score (0.0 to 1.0)
                - detected_colors: Dictionary of detected colors for each team and position
    """
    performance_timer.start('process_all_frames')

    logger.info(f"Analyzing {len(frame_paths)} frames for hero color bars (scanning from last to first)")

    # Find the frame with the best color bar matches
    best_color_match_score = 0.0
    best_color_frame_index = -1
    best_color_frame_path = None
    best_detected_colors = {}
    perfect_match_found = False

    # Reverse the frame paths to start from the end
    reversed_frames = list(enumerate(frame_paths))
    reversed_frames.reverse()

    for i, frame_path in tqdm(reversed_frames, desc="Finding frame with best color bars (last to first)"):
        logger.debug(f"Analyzing color bars in frame {i+1}/{len(frame_paths)}: {frame_path}")

        # Check color bars in this frame
        performance_timer.start(f'color_bars_{i+1}')
        match_score, detected_colors = detect_hero_color_bars(frame_path, expected_colors, debug=(debug and len(frame_paths)-i < 3))
        performance_timer.stop(f'color_bars_{i+1}')

        # Keep track of the frame with the best color match
        if match_score > best_color_match_score:
            best_color_match_score = match_score
            best_color_frame_index = i
            best_color_frame_path = frame_path
            best_detected_colors = detected_colors
            logger.debug(f"New best color match: frame {i+1} with score {best_color_match_score:.2f}")

            # If we found a perfect match (10/10), we can stop
            if match_score == 1.0:
                logger.info(f"Found perfect color match (10/10) in frame {i+1}")
                perfect_match_found = True
                break

    # If we didn't find a perfect match, check if we have a reasonably good match
    if not perfect_match_found:
        if best_color_match_score >= 0.7:  # At least 7/10 matches
            logger.warning(f"No perfect match found, using best match with score {best_color_match_score:.2f} (frame {best_color_frame_index+1})")
        else:
            logger.info(f"No good color match found, best score was only {best_color_match_score:.2f} in frame {best_color_frame_index+1}")
            # Stop timing for all frames
            total_duration = performance_timer.stop('process_all_frames')
            logger.info(f"Processing failed due to insufficient color match score (required >= 0.7)")
            return [], {'frame_index': best_color_frame_index, 'frame_path': best_color_frame_path, 'match_score': best_color_match_score, 'detected_colors': best_detected_colors}

    # Process only the best frame for hero identification
    logger.info(f"Processing frame #{best_color_frame_index+1}: {best_color_frame_path} with color match score {best_color_match_score:.2f}")

    # Process the selected frame
    performance_timer.start('process_best_frame')
    heroes = process_frame_for_heroes(best_color_frame_path, debug=debug)
    performance_timer.stop('process_best_frame')

    # Create a dictionary with information about the best frame
    best_frame_info = {
        'frame_index': best_color_frame_index,
        'frame_path': best_color_frame_path,
        'match_score': best_color_match_score,
        'detected_colors': best_detected_colors
    }

    # Stop timing for all frames
    total_duration = performance_timer.stop('process_all_frames')
    logger.info(f"All frames processed in {total_duration:.3f} seconds, {len(heroes)} heroes identified")

    return heroes, best_frame_info


def is_low_confidence(hero, threshold=HERO_CONFIDENCE_THRESHOLD):
    """Whether a detected hero's template match is below the confidence threshold."""
    return hero.get('match_score', 0.0) < threshold


def redetect_low_confidence_slots(heroes, extra_frame_paths, threshold=HERO_CONFIDENCE_THRESHOLD, debug=False):
    """Re-scan additional frames to recover slots whose match_score is below threshold.

    A portrait can be occluded (e.g. an OBS overlay) in the chosen best frame but clear
    in another frame of the same clip. For each (team, position) slot currently below
    threshold, run full detection on the extra frames and keep the highest-confidence
    read. Strong slots are left untouched. Returns the (possibly updated) heroes list.
    """
    if not heroes or not extra_frame_paths:
        return heroes

    weak_slots = {
        (h['team'], h['position'])
        for h in heroes
        if is_low_confidence(h, threshold)
    }
    if not weak_slots:
        return heroes

    by_slot = {(h['team'], h['position']): h for h in heroes}

    for frame_path in extra_frame_paths:
        if not weak_slots:
            break
        try:
            candidates = process_frame_for_heroes(frame_path, debug=debug)
        except Exception as e:
            logger.warning(f"Re-scan failed for frame {frame_path}: {e}")
            continue
        for cand in candidates:
            slot = (cand.get('team'), cand.get('position'))
            if slot not in weak_slots:
                continue
            current = by_slot.get(slot)
            if current is None:
                continue
            if cand.get('match_score', 0.0) > current.get('match_score', 0.0):
                logger.info(
                    f"Re-scan improved {slot[0]} pos {slot[1]+1}: "
                    f"{current.get('hero_localized_name')} ({current.get('match_score', 0.0):.3f}) -> "
                    f"{cand.get('hero_localized_name')} ({cand.get('match_score', 0.0):.3f})"
                )
                by_slot[slot] = cand
                if not is_low_confidence(cand, threshold):
                    weak_slots.discard(slot)

    updated = list(by_slot.values())
    updated.sort(key=lambda h: (h['team'] == 'Dire', h['position']))
    return updated


def is_valid_hud(heroes, threshold=HERO_CONFIDENCE_THRESHOLD, min_valid=MIN_VALID_SLOTS):
    """Whether a frame looks like a live Dota match HUD.

    Guards against non-Dota frames (streamer alt-tabbed / Dota closed) that produce a
    handful of spurious low-confidence template matches. A real live frame yields many
    confident hero slots; garbage frames do not.
    """
    if not heroes:
        return False
    strong = sum(1 for h in heroes if not is_low_confidence(h, threshold))
    return strong >= min_valid

def adjust_levels(image, black_point, white_point, gamma):
    """
    Apply a levels adjustment to an image similar to Photoshop's Levels filter.

    Args:
        image: The input image
        black_point: Input black point (0-255)
        white_point: Input white point (0-255)
        gamma: Gamma correction value

    Returns:
        The adjusted image
    """
    # Convert to float for processing
    img_float = image.astype(np.float32)

    # Scale the image pixel values from the range [black_point, white_point] to [0, 255]
    adjusted = np.clip((img_float - black_point) * (255.0 / (white_point - black_point)), 0, 255)

    # Apply gamma correction
    adjusted = (adjusted / 255.0) ** (1.0 / gamma) * 255

    # Ensure the pixel values are properly scaled
    adjusted = np.clip(adjusted, 0, 255).astype(np.uint8)

    return adjusted

def extract_rank_text(rank_banner, debug=False):
    """
    Extract the rank number from a rank banner using OCR.

    Uses color thresholding to isolate:
    - Banner background (dark purple #482634 with varying shades)
    - Rank text (brownish #9B7B77 with small variances)

    This makes extraction more accurate by focusing on the specific colors.

    Handles various text formats including:
    - "Rank 123" - Standard format
    - "Ранг 123" - Russian format
    - "Rank 2 499" - Space-separated digits (e.g., 2,499)

    Args:
        rank_banner: The cropped rank banner image containing "Rank X" text
        debug: Whether to save debug images

    Returns:
        tuple: (rank_number, full_rank_text)
            - rank_number: Extracted numerical rank (int) or None if not found
            - full_rank_text: Full text extracted from the banner
    """
    if not TESSERACT_AVAILABLE:
        return None, "OCR not available (pytesseract not installed)"

    try:
        # Convert to grayscale for OCR
        gray = cv2.cvtColor(rank_banner, cv2.COLOR_BGR2GRAY)

        # Apply more aggressive levels adjustment with Photoshop-like parameters for better contrast
        # Using more aggressive values to enhance text visibility
        levels_adjusted = adjust_levels(gray, 80, 220, 3.0)

        # Save preprocessed images if debug is enabled
        if debug:
            save_debug_image(gray, "rank_banner_gray")
            save_debug_image(levels_adjusted, "rank_banner_levels_adjusted")

        # Configure pytesseract to focus on digits and rank text
        # Using a more restrictive whitelist and PSM 7 (single line of text)
        # This helps avoid picking up random artifacts or noise as numbers
        # OEM 3 is for LSTM mode, which is better for text recognition
        # PSM 7 is for single line of text
        # tessedit_char_whitelist is for the characters we want to recognize
        # tessedit_char_blacklist is for the characters we don't want to recognize
        custom_config = r'--oem 3 --psm 7 -c tessedit_char_whitelist="RankАНГ0123456789 " -c tessedit_char_blacklist=":;,./\|"'

        # Try OCR on the levels-adjusted image
        text = pytesseract.image_to_string(levels_adjusted, config=custom_config).strip()

        # Clean up the text by removing any unexpected characters that might have slipped through
        text = re.sub(r'[^RankАНГ0-9 ]', '', text)

        # If no text found, try on the original grayscale image
        if not text:
            text = pytesseract.image_to_string(gray, config=custom_config).strip()

        # Extract all digits from the text using regex
        digits = re.findall(r'\d+', text)

        # Handle rank number extraction
        rank_number = None
        if digits:
            # Check if the text contains "Rank" - if so, we're dealing with English text
            # In English, digits won't be space-separated, so take the first group
            if "Rank" in text:
                raw_number = int(digits[0])
                # Apply max rank validation (5,000)
                while raw_number > 5000 and len(str(raw_number)) > 1:
                    # If over 5000, remove the last digit
                    digit_str = str(raw_number)[:-1]
                    raw_number = int(digit_str)
                    logger.debug(f"Removed last digit from rank number, new value: {raw_number}")

                # If we still have a number over 5000 (unlikely), cap it
                if raw_number > 5000:
                    raw_number = 5000
                    logger.debug(f"Capping rank number to maximum value: {raw_number}")

                rank_number = raw_number
            else:
                # Non-English text - digits might be space-separated
                if len(digits) == 1:
                    # Case 1: Single sequence of digits
                    raw_number = int(digits[0])
                    # Check if number exceeds max rank (5,000)
                    while raw_number > 5000 and len(str(raw_number)) > 1:
                        # If over 5000, remove the last digit
                        digit_str = str(raw_number)[:-1]
                        raw_number = int(digit_str)
                        logger.debug(f"Removed last digit from rank number, new value: {raw_number}")

                    # If we still have a number over 5000 (unlikely), cap it
                    if raw_number > 5000:
                        raw_number = 5000
                        logger.debug(f"Capping rank number to maximum value: {raw_number}")

                    rank_number = raw_number
                else:
                    # Case 2: Space-separated digits (e.g., "2 499")
                    # Find if there's a pattern like "number + spaces + number" that suggests one large number
                    matches = re.finditer(r'\b(\d+)(?:\s+(\d+))+\b', text)
                    joined_numbers = []

                    for match in matches:
                        # Join all the numbers in this match
                        full_match = match.group(0)
                        # Extract just the digits and join them
                        joined = ''.join(re.findall(r'\d+', full_match))
                        joined_numbers.append(joined)

                    if joined_numbers:
                        # Use the first joined number
                        raw_number = int(joined_numbers[0])

                        # Apply max rank validation (5,000)
                        while raw_number > 5000 and len(str(raw_number)) > 1:
                            # If over 5000, remove the last digit
                            digit_str = str(raw_number)[:-1]
                            raw_number = int(digit_str)
                            logger.debug(f"Removed last digit from joined rank number, new value: {raw_number}")

                        # If we still have a number over 5000 (unlikely), cap it
                        if raw_number > 5000:
                            raw_number = 5000
                            logger.debug(f"Capping rank number to maximum value: {raw_number}")

                        rank_number = raw_number
                    else:
                        # Fallback: If we couldn't find a clear pattern, use the first number
                        raw_number = int(digits[0])

                        # Apply max rank validation for the first number
                        while raw_number > 5000 and len(str(raw_number)) > 1:
                            # If over 5000, remove the last digit
                            digit_str = str(raw_number)[:-1]
                            raw_number = int(digit_str)
                            logger.debug(f"Removed last digit from rank number, new value: {raw_number}")

                        # If we still have a number over 5000 (unlikely), cap it
                        if raw_number > 5000:
                            raw_number = 5000
                            logger.debug(f"Capping rank number to maximum value: {raw_number}")

                        rank_number = raw_number

        if debug:
            # More detailed debug output
            logger.debug(f"OCR extracted text: '{text}', digits found: {digits}")
            if "Rank" in text:
                logger.debug(f"English text detected, using first digit group: {rank_number}")
            elif len(digits) > 1:
                logger.debug(f"Multiple digits detected, determined rank: {rank_number}")
            else:
                logger.debug(f"Single digit sequence detected: {rank_number}")

            # Annotate the image with the extracted text
            annotated = rank_banner.copy()
            cv2.putText(annotated, f"OCR: {text}", (5, 15),
                      cv2.FONT_HERSHEY_SIMPLEX, 0.4, (0, 255, 0), 1)
            if rank_number:
                cv2.putText(annotated, f"Rank: {rank_number}", (5, 30),
                          cv2.FONT_HERSHEY_SIMPLEX, 0.4, (0, 255, 0), 1)
            save_debug_image(annotated, "rank_banner_ocr_result")

            # Also save an annotated version of the levels-adjusted image
            annotated_levels = cv2.cvtColor(levels_adjusted, cv2.COLOR_GRAY2BGR)
            cv2.putText(annotated_levels, f"OCR: {text}", (5, 15),
                      cv2.FONT_HERSHEY_SIMPLEX, 0.4, (0, 255, 0), 1)
            if rank_number:
                cv2.putText(annotated_levels, f"Rank: {rank_number}", (5, 30),
                          cv2.FONT_HERSHEY_SIMPLEX, 0.4, (0, 255, 0), 1)
            save_debug_image(annotated_levels, "rank_banner_levels_adjusted_result")

        return rank_number, text
    except Exception as e:
        logger.error(f"Error extracting rank text with OCR: {e}")
        return None, f"OCR error: {str(e)}"

def _compute_draft_name_boxes(frame_width, frame_height):
    """Compute draft name bounding boxes with optional scaling.

    Uses user-provided constraints and scales them to the current frame size.
    Environment overrides supported:
      DRAFT_Y_START, DRAFT_Y_END, DRAFT_X_START_1, DRAFT_GAP,
      DRAFT_NUM_NAMES, DRAFT_NAME_WIDTH, DRAFT_BASE_WIDTH, DRAFT_BASE_HEIGHT
    """
    # Default constraints (assumed for 1920x1080 sources unless overridden)
    BASE_W = int(os.environ.get("DRAFT_BASE_WIDTH", 1920))
    BASE_H = int(os.environ.get("DRAFT_BASE_HEIGHT", 1080))

    Y_START = int(os.environ.get("DRAFT_Y_START", 480))
    Y_END = int(os.environ.get("DRAFT_Y_END", 515))
    X_START_1 = int(os.environ.get("DRAFT_X_START_1", 125))
    GAP = int(os.environ.get("DRAFT_GAP", 10))
    NUM_NAMES = int(os.environ.get("DRAFT_NUM_NAMES", 8))
    NAME_WIDTH = int(os.environ.get("DRAFT_NAME_WIDTH", 200))  # Replace with actual width if known

    # Scale to current frame resolution
    scale_x = frame_width / float(BASE_W)
    scale_y = frame_height / float(BASE_H)

    y_start = int(round(Y_START * scale_y))
    y_end = int(round(Y_END * scale_y))
    x_start = int(round(X_START_1 * scale_x))
    gap = int(round(GAP * scale_x))
    name_w = int(round(NAME_WIDTH * scale_x))

    boxes = []
    cur_x = x_start
    for _ in range(NUM_NAMES):
        x1 = cur_x
        x2 = cur_x + name_w
        boxes.append((x1, y_start, x2, y_end))
        cur_x = x2 + gap
    return boxes


def _compute_top_bar_name_boxes(frame_width, frame_height):
    """Name boxes for the ALL PICK / pick-phase top bar.

    Dota has two draft screens that put player names in different places:

    * Team Draft / captains — names on the mid-screen player cards (~y 480 at 1080p). That is
      what `_compute_draft_name_boxes` targets.
    * All Pick / pick phase — names in the TOP BAR under each portrait (~y 82-108 at 1080p),
      while y 480 is the hero-selection grid. Scanning the card band here OCRs hero portraits
      and yields garbage, which is why All Pick drafts used to return no names at all.

    Layout is ten slots: five left of the centre clock from x=196, five right from x=1090, each
    ~124 wide on a 125 pitch. Unlike the card strip this is positionally meaningful — box i is
    top-bar slot i (Radiant 0-4 then Dire 0-4), the same geometry the in-game hero detector
    reads.

    Env overrides mirror the card-band ones so this can be retuned without a deploy.
    """
    BASE_W = int(os.environ.get("DRAFT_BASE_WIDTH", 1920))
    BASE_H = int(os.environ.get("DRAFT_BASE_HEIGHT", 1080))

    Y_START = int(os.environ.get("TOPBAR_Y_START", 82))
    Y_END = int(os.environ.get("TOPBAR_Y_END", 108))
    X_LEFT = int(os.environ.get("TOPBAR_X_LEFT", 196))
    X_RIGHT = int(os.environ.get("TOPBAR_X_RIGHT", 1090))
    PITCH = int(os.environ.get("TOPBAR_PITCH", 125))
    NAME_WIDTH = int(os.environ.get("TOPBAR_NAME_WIDTH", 124))

    scale_x = frame_width / float(BASE_W)
    scale_y = frame_height / float(BASE_H)

    y_start = int(round(Y_START * scale_y))
    y_end = int(round(Y_END * scale_y))

    boxes = []
    for start in (X_LEFT, X_RIGHT):
        cur_x = start
        for _ in range(5):
            x1 = int(round(cur_x * scale_x))
            x2 = int(round((cur_x + NAME_WIDTH) * scale_x))
            boxes.append((x1, y_start, x2, y_end))
            cur_x += PITCH
    return boxes


def _compute_top_bar_rank_boxes(frame_width, frame_height):
    """Rank boxes for the ALL PICK / pick-phase top bar.

    Same ten slots as `_compute_top_bar_name_boxes` (Radiant 0-4, Dire 0-4), but aimed at
    the "Rank N" banner above the name band. Measured against a real 1080p pick-screen
    frame: the banner text sits at y ~56-66, so the band is y 50-72 (the earlier 60-82
    estimate would have clipped the text and caught the top of the name band).

    The x range is inset on both sides: the Immortal medal at the right edge of each slot
    carries its own leaderboard number, which a full-width read OCRs as extra digits
    ('4 Rank 30', '7 Rank 301'), and the left edge catches portrait noise that breaks line
    segmentation (the 'Rank 111' slot read 'akank 111 a' full-width vs clean when inset).
    """
    BASE_W = int(os.environ.get("DRAFT_BASE_WIDTH", 1920))
    BASE_H = int(os.environ.get("DRAFT_BASE_HEIGHT", 1080))

    Y_START = int(os.environ.get("TOPBAR_RANK_Y_START", 50))
    Y_END = int(os.environ.get("TOPBAR_RANK_Y_END", 72))
    X_LEFT = int(os.environ.get("TOPBAR_X_LEFT", 196))
    X_RIGHT = int(os.environ.get("TOPBAR_X_RIGHT", 1090))
    PITCH = int(os.environ.get("TOPBAR_PITCH", 125))
    NAME_WIDTH = int(os.environ.get("TOPBAR_NAME_WIDTH", 124))
    X_INSET_LEFT = int(os.environ.get("TOPBAR_RANK_X_INSET_LEFT", 20))
    X_INSET_RIGHT = int(os.environ.get("TOPBAR_RANK_X_INSET_RIGHT", 24))

    scale_x = frame_width / float(BASE_W)
    scale_y = frame_height / float(BASE_H)

    y_start = int(round(Y_START * scale_y))
    y_end = int(round(Y_END * scale_y))

    boxes = []
    for start in (X_LEFT, X_RIGHT):
        cur_x = start
        for _ in range(5):
            x1 = int(round((cur_x + X_INSET_LEFT) * scale_x))
            x2 = int(round((cur_x + NAME_WIDTH - X_INSET_RIGHT) * scale_x))
            boxes.append((x1, y_start, x2, y_end))
            cur_x += PITCH
    return boxes


def _is_plausible_name(text):
    """Whether an OCR'd string looks like a player name rather than UI noise."""
    return bool(text) and len(text.strip()) >= 2 and bool(re.search(r"[A-Za-zА-Яа-я]", text))


def _looks_like_ocr_noise(text):
    """Whether a 'plausible' string is really an empty-slot artifact.

    Tesseract reads faint UI edges as short repeated glyphs — 'ee', 'ии', 'oo'. These pass the
    plausibility bar, so a band aimed at empty slots can out-count a band reading real names
    (seen on a Team Draft frame: 8 top-bar reads, of which 5 were 'ee', versus 7 genuine card
    names). Scoring bands on non-noise names instead prevents that mis-selection.
    """
    s = (text or "").strip()
    return len(s) <= 2 or len(set(s.lower())) == 1


def _score_names(names):
    """Count names that are both plausible and not obvious OCR noise."""
    return sum(1 for n in names if _is_plausible_name(n) and not _looks_like_ocr_noise(n))


def _ocr_name_boxes(frame, boxes):
    """OCR a band in one call, preserving empty and out-of-frame slots."""
    h, w = frame.shape[:2]
    names = [None] * len(boxes)
    regions = {}
    for idx, (x1, y1, x2, y2) in enumerate(boxes):
        x1c, y1c = max(0, x1), max(0, y1)
        x2c, y2c = min(w, x2), min(h, y2)
        if x2c > x1c and y2c > y1c:
            regions[idx] = frame[y1c:y2c, x1c:x2c]
    for idx, (text, _) in _ocr_regions(regions, "namebox").items():
        names[idx] = text.strip() if text else None
    return names


def _read_draft_names(frame, debug=False):
    """Read player names from whichever draft layout this frame is showing.

    Runs both candidate bands and keeps the one yielding more plausible names, because neither
    covers both screens: measured over 39 production clips, the card band alone produced a
    usable roster (>=5 names) for 82% and the top bar for 87%, but best-of-both reached 92% —
    4 clips were readable only via the top bar and 2 only via the cards. The remaining misses
    are pre-name screens (e.g. the IMMORTAL DRAFT splash) with nothing to read.

    Returns (names, layout) where layout is 'top_bar' or 'cards'. The top_bar list is
    slot-indexed (Radiant 0-4, Dire 0-4); the cards list is not — see the draft ordering note
    in processDraft.

    The result is memoized per frame because draft detection and roster extraction
    read the same bands. Each band uses one Tesseract process.
    """
    cache_key = _frame_cache_key(frame)
    if cache_key in _DRAFT_NAMES_CACHE:
        return _DRAFT_NAMES_CACHE[cache_key]

    h, w = frame.shape[:2]
    card_names = _ocr_name_boxes(frame, _compute_draft_name_boxes(w, h))
    n_cards = _score_names(card_names)

    # The card strip covers ~3/4 of drafts, so when it reads a full roster the top bar can't
    # beat it (it has 10 slots vs 8, but a complete card read already answers the question).
    # Skipping the second pass there keeps the common case at its original one-band cost.
    if n_cards >= 8:
        result = (card_names, "cards")
        _cache_draft_names(frame, result)
        if debug:
            logger.info(f"draft name bands: cards={n_cards}/{len(card_names)} (top_bar skipped)")
        return result

    top_names = _ocr_name_boxes(frame, _compute_top_bar_name_boxes(w, h))
    n_top = _score_names(top_names)

    if debug:
        logger.info(f"draft name bands: cards={n_cards}/{len(card_names)} "
                    f"top_bar={n_top}/{len(top_names)}")

    result = (top_names, "top_bar") if n_top > n_cards else (card_names, "cards")
    _cache_draft_names(frame, result)
    return result


# Frame -> (names, layout). Keyed by content hash rather than set as an attribute, because
# numpy arrays have no __dict__ and reject attribute assignment. Bounded because the worker is
# long-lived and processes a clip every few seconds; only the current frame is ever re-read.
_DRAFT_NAMES_CACHE = {}
_DRAFT_NAMES_CACHE_MAX = 8


def _frame_cache_key(frame):
    """Cheap content key for a frame: shape plus a hash of a strided sample of its bytes."""
    view = frame[::16, ::16]
    return (frame.shape, hash(view.tobytes()))


def _cache_draft_names(frame, result):
    if len(_DRAFT_NAMES_CACHE) >= _DRAFT_NAMES_CACHE_MAX:
        _DRAFT_NAMES_CACHE.clear()
    _DRAFT_NAMES_CACHE[_frame_cache_key(frame)] = result


# Rank-band OCR config: the whitelist keeps the "Rank"/"Ранг" label so the read can be
# anchored on it — the Immortal medal at the slot's right edge carries its own
# leaderboard number, and a bare digit read can't tell those digits apart from the rank.
# Whitelist both cases of both alphabets. The Cyrillic half previously listed only
# uppercase "АНГ", so a Russian client's "Ранг 2 726" lost its lowercase "анг" and
# degraded to "an"/"ann"/"aan" — which the anchor below then rejected, discarding a
# perfectly good rank. Measured on one Russian frame: 0 of 10 slots parsed.
_TOPBAR_RANK_CONFIG = (
    r'--oem 3 --psm 7 -c tessedit_char_whitelist="RankРрАаНнГг0123456789 "'
)
# Tolerate how this small font degrades: the leading R/Р is often dropped and the n
# doubled ("Ran", "ann", "aan"), so anchor on the trailing "n"/"н" of the word rather
# than demanding the whole of it. Still an anchor, not a bare-digit match — the
# Immortal medal at the slot's right edge carries its own leaderboard number, and
# without a word anchor those digits are indistinguishable from the rank.
# The digits group matches either a thousands-separated four-digit standing
# ("2 726" -> 2726) or a plain run. Matching the separated form as an explicit
# 1-then-3 shape rather than a greedy [\d\s]* keeps a trailing medal number out of
# the rank: "Rank 301 7" is rank 301 beside medal 7, not 3017.
_TOPBAR_RANK_ANCHOR = re.compile(
    r"(?:[rр]?\s*[aаoо]\s*[nн]+\s*[kкgг]?|[rр]\s*[aа]\s*[nн])\s*(\d\s\d{3}|\d+)",
    re.IGNORECASE,
)


def _parse_top_bar_rank(text, confidence):
    """Validate one rank-band OCR read, returning the rank int or None.

    Rejects rather than mangles (unlike extract_rank_text, which truncates digits until
    the value fits — silently turning a spurious 88888 into 8): the read must carry the
    Rank/Ранг anchor (otherwise the digits could be the medal's leaderboard number),
    must be 1-4 digits, and must land in 1-5000. Low-confidence reads are dropped too —
    at 8500+ MMR these ranks reach chat with no cross-check.

    Dota renders four-digit standings with a thin-space thousands separator, which OCR
    reproduces as a real space ("Ранг 2 726"). Those inner spaces are stripped rather
    than treated as a delimiter — splitting on them yields 2 or 726 instead of 2726.
    """
    min_conf = float(os.environ.get("TOPBAR_RANK_MIN_CONF", 10))
    if not text or confidence < min_conf:
        return None
    m = _TOPBAR_RANK_ANCHOR.search(text)
    if not m:
        return None
    digits = re.sub(r"\s+", "", m.group(1))
    if not 1 <= len(digits) <= 4:
        return None
    rank = int(digits)
    return rank if 1 <= rank <= 5000 else None


# Valve's own UI font, already vendored beside this module. Rendering it and matching
# glyph-for-glyph beats OCR outright here: Tesseract's docs warn accuracy collapses below
# ~10px x-height and these digits are 9-11px, so it is operating under its documented
# floor no matter how it is tuned. Measured on real 1080p frames — Russian client 10/10
# vs Tesseract 4/10, English 5/5, at ~1.1ms/slot vs ~205ms. A synthetic sweep of all
# 5000 legal ranks in both languages scored 10000/10000.
_RADIANCE_FONT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "radiance-regular.otf")
# Calibrated against real frames, NOT taken from the stylesheet: the Panorama CSS says
# 14px and the pixels are unambiguously 13px.
_RANK_FONT_SIZE = int(os.environ.get("TOPBAR_RANK_FONT_SIZE", 13))
# Both label spellings AND both punctuations: the English badge renders "Rank 30" with no
# colon while the Russian one renders "Ранг: 3 761" with one. Assuming a shared shape
# breaks whichever half you guessed wrong — hardcoding the colon read 0/10 on English.
_RANK_LABELS = ("Rank", "Rank:", "Ранг", "Ранг:")
_RANK_MIN_ANCHOR = 0.62   # real frames measure 0.82-0.95
_RANK_MIN_GLYPH = 0.70    # real frames measure 0.84-0.97
_RANK_GROUPED_MIN_GLYPH = 0.80
# The production box is inset to dodge the Immortal medal, which clips the text at both
# ends; the anchor and trailing digit need those pixels back.
_RANK_PAD_L, _RANK_PAD_R, _RANK_PAD_T, _RANK_PAD_B = 14, 22, 8, 8

_rank_matcher = None


def _get_rank_matcher():
    """Lazily build the glyph matcher; returns None if the font or deps are missing."""
    global _rank_matcher
    if _rank_matcher is None:
        try:
            from glyph_matcher import GlyphMatcher
            _rank_matcher = GlyphMatcher(_RADIANCE_FONT, _RANK_FONT_SIZE)
        except Exception as exc:  # noqa: BLE001 - optional path, Tesseract still works
            logger.warning(f"Font-exact rank reader unavailable, using OCR only: {exc}")
            _rank_matcher = False
    return _rank_matcher or None


def _read_rank_font_exact(frame, x1, y1, x2, y2):
    """Read one rank badge by matching Radiance glyphs. Returns the rank int or None.

    Rejects rather than guesses: these values reach Twitch chat with no cross-check, so a
    missing rank beats a wrong one.

    Each label variant is tried and the best *valid* read wins, rather than trusting the
    strongest anchor. On a Russian badge the colon-less "Ранг" anchors marginally better
    than "Ранг:" but then leaves the pen a colon short, so every digit lands between
    glyphs — scoring on the anchor alone read 0/10 there.
    """
    m = _get_rank_matcher()
    if m is None:
        return None
    try:
        from glyph_matcher import text_signal

        h, w = frame.shape[:2]
        box = (max(0, x1 - _RANK_PAD_L), max(0, y1 - _RANK_PAD_T),
               min(w, x2 + _RANK_PAD_R), min(h, y2 + _RANK_PAD_B))
        if box[2] <= box[0] or box[3] <= box[1]:
            return None
        band = text_signal(frame, box)
        # A normalized match on a completely blank window is undefined and can
        # score 1.0 on x86. Skip empty badges and trim trailing padding while
        # keeping the pen origin and a four-pixel margin for glyph alignment.
        rows, cols = np.nonzero(band)
        if not rows.size:
            return None
        band = band[:rows.max() + 5, :cols.max() + 5]

        best = None
        for label in _RANK_LABELS:
            _, anchor, ox, oy = m.find_anchor(band, {label: label})
            if anchor < _RANK_MIN_ANCHOR:
                continue
            pen = ox + m.advance(label + " ")

            # Dota renders four-digit standings as "3 761". A complete, confidently-read
            # grouped run is decisive: the separator only appears for 4-digit ranks, so
            # this shape cannot arise by chance, and preferring it avoids truncating
            # 2726 to its leading "2".
            grouped, gs = m.read_glyphs(band, pen, oy, "0123456789", 4,
                                        min_score=_RANK_MIN_GLYPH,
                                        pre_advance={1: m.advance(" ")})
            if (len(grouped) == 4 and grouped[0] != "0" and gs
                    and min(gs) >= _RANK_GROUPED_MIN_GLYPH and 1000 <= int(grouped) <= 5000):
                cand, score = int(grouped), min(gs) + anchor
            else:
                plain, ps = m.read_glyphs(band, pen, oy, "0123456789", 3,
                                          min_score=_RANK_MIN_GLYPH)
                if not (plain and plain.lstrip("0") and len(ps) == len(plain)):
                    continue
                cand, score = int(plain), min(ps) + anchor

            if 1 <= cand <= 5000 and (best is None or score > best[1]):
                best = (cand, score)

        return best[0] if best else None
    except Exception as exc:  # noqa: BLE001 - never let this break the OCR fallback
        logger.debug(f"Font-exact rank read failed: {exc}")
        return None


def _read_top_bar_ranks(frame):
    """Read the "Rank N" banner of each All Pick top-bar slot (Radiant 0-4, Dire 0-4).

    Returns a 10-element list of rank ints / None. Slots with no banner (unranked or
    hidden) or an unreadable one come back None — a bad read is dropped, never guessed.
    Not memoized: it runs once per clip, on the colour-gate failure path only.

    Prefers font-exact glyph matching (see _read_rank_font_exact) and falls back to
    Tesseract per slot, so a slot the matcher declines can still be recovered.
    """
    h, w = frame.shape[:2]
    ranks = []
    missing = {}
    for idx, (x1, y1, x2, y2) in enumerate(_compute_top_bar_rank_boxes(w, h)):
        x1c, y1c = max(0, x1), max(0, y1)
        x2c, y2c = min(w, x2), min(h, y2)
        if x2c <= x1c or y2c <= y1c:
            ranks.append(None)
            continue

        rank = _read_rank_font_exact(frame, x1, y1, x2, y2)
        if rank is None:
            missing[idx] = frame[y1c:y2c, x1c:x2c]
        ranks.append(rank)
    if missing:
        reads = _ocr_regions(missing, "rankbox", config=_TOPBAR_RANK_CONFIG, upscale=4)
        for idx, (text, conf) in reads.items():
            ranks[idx] = _parse_top_bar_rank(text, conf)
    return ranks


def _read_pick_screen_roster(frame_path, debug=False):
    """Build heroes[] entries (name + rank, sentinel hero identity) from a pick screen.

    Used when the colour-bar gate fails: on an All Pick pick screen there are no colour
    bars yet, but the top bar shows all ten player names and rank banners. Returns
    slot-indexed entries with hero_id 0 / match_score 0.0 / detection_source
    'pick_screen', or None when the frame isn't a readable pick screen. The sentinel
    scores lose to any real in-game read in _merge_hero_slots, while the name and rank
    persist — they're tracked per-slot independently of the identity winner.
    """
    if not frame_path:
        return None
    frame = load_image(frame_path)
    if frame is None:
        return None
    names, layout = _read_draft_names(frame)  # memoized, so a repeat read is free
    if layout != "top_bar":
        # Card-band names aren't slot-indexed, so they can't be mapped to team/position.
        return None
    if sum(1 for n in names if n) < MIN_PICK_SCREEN_SLOTS:
        return None
    ranks = _read_top_bar_ranks(frame)

    heroes = []
    for idx in range(10):
        name = names[idx] if idx < len(names) else None
        rank = ranks[idx] if idx < len(ranks) else None
        if not name and rank is None:
            continue
        hero = {
            'team': 'Radiant' if idx < 5 else 'Dire',
            'position': idx % 5,
            'hero_id': 0,
            'hero_name': None,
            'hero_localized_name': None,
            'match_score': 0.0,
            'detection_source': 'pick_screen',
        }
        if name:
            hero['player_name'] = name
        if rank is not None:
            hero['rank'] = rank
        heroes.append(hero)

    if debug:
        logger.info(f"pick-screen roster: {len(heroes)} slots, "
                    f"ranks={[h.get('rank') for h in heroes]}")
    return heroes


def _ocr_polarities(region, upscale):
    if upscale != 1:
        region = cv2.resize(region, None, fx=upscale, fy=upscale, interpolation=cv2.INTER_CUBIC)
    gray = cv2.cvtColor(region, cv2.COLOR_BGR2GRAY)
    levels = adjust_levels(gray, 80, 220, 3.0)
    _, binary = cv2.threshold(levels, 150, 255, cv2.THRESH_BINARY)
    return binary, cv2.bitwise_not(binary)


def _ocr_pages(images, config):
    """Run one Tesseract process for a list of independent, single-line images."""
    options = dict(config=config or "--oem 3 --psm 7", lang="eng+rus",
                   output_type=pytesseract.Output.DICT)
    if len(images) == 1:
        data = pytesseract.image_to_data(images[0], **options)
        return [list(zip(data["text"], data["conf"], strict=True))]

    # Each invocation has a private directory, including across gunicorn threads.
    with tempfile.TemporaryDirectory(prefix="roster-") as directory:
        paths = []
        for i, image in enumerate(images):
            path = str(Path(directory) / f"{i}.png")
            if not cv2.imwrite(path, image):
                raise OSError("Failed to write OCR crop")
            paths.append(path)
        manifest = Path(directory) / "pages.txt"
        manifest.write_text("\n".join(paths) + "\n", encoding="utf-8")
        data = pytesseract.image_to_data(str(manifest), **options)

    # Even a blank page has a level-1 row. Never shift reads into a different
    # player's slot if Tesseract returns an incomplete or malformed document.
    pages = []
    for page, level, text, conf in zip(data["page_num"], data["level"], data["text"],
                                       data["conf"], strict=True):
        if level == 1:
            pages.append([])
        if page != len(pages) or not pages:
            raise ValueError("Unexpected OCR page number")
        pages[-1].append((text, conf))
    if len(pages) != len(images):
        raise ValueError("Missing OCR pages")
    return pages


def _best_ocr_read(images, pages, debug_name):
    variants = []
    for image, words in zip(images, pages, strict=True):
        texts = [t for t, _ in words if t and t.strip()]
        confs = [c for t, c in words if t and t.strip() and c > 0]
        variants.append((" ".join(texts).strip(), sum(confs) / len(confs) if confs else 0.0, image))
    best_text, best_conf, best_img = max(variants, key=lambda x: (x[1], len(x[0])))
    if os.environ.get("DEBUG_IMAGES", "").lower() in ("1", "true", "yes"):
        save_debug_image(cv2.cvtColor(best_img, cv2.COLOR_GRAY2BGR), f"draft_ocr_{debug_name}",
                         f"text='{best_text[:24]}', conf={best_conf:.1f}")
    cleaned = re.sub(r"[^\w\s\-.]", "", best_text).strip()
    return cleaned or None, float(best_conf)


def _ocr_regions(regions, prefix, config=None, upscale=1):
    """Read both polarities of every crop. Fall back to single images on batch failure."""
    if not regions or not TESSERACT_AVAILABLE:
        return {}
    try:
        images = [image for crop in regions.values() for image in _ocr_polarities(crop, upscale)]
        pages = _ocr_pages(images, config)
        reads = {}
        for index, idx in enumerate(regions):
            start = index * 2
            reads[idx] = _best_ocr_read(images[start:start+2], pages[start:start+2], f"{prefix}{idx+1}")
        return reads
    except Exception as exc:
        logger.warning("Batch OCR failed, retrying individual crops: %s", exc)

    reads = {}
    for idx, crop in regions.items():
        try:
            pair = _ocr_polarities(crop, upscale)
            words = [_ocr_pages([image], config)[0] for image in pair]
            reads[idx] = _best_ocr_read(pair, words, f"{prefix}{idx+1}")
        except Exception as exc:
            logger.debug("OCR failed for %s%d: %s", prefix, idx + 1, exc)
    return reads


def isFrameDraft(frame):
    """Check if the given frame is a draft screen by OCR'ing fixed name lanes.

    Heuristic: detect readable names in a row of NUM_NAMES boxes. If at least
    half of the boxes yield plausible text, consider it a draft screen.
    Coordinates are scaled from a 1920x1080 baseline unless overridden.
    """
    logger.info("Checking if frame is a draft screen")

    try:
        h, w = frame.shape[:2]

        # Try both draft layouts — a frame is a draft screen if EITHER band reads names.
        # Gating on the card band alone rejected every All Pick draft, whose names live in the
        # top bar (the card band lands on the hero grid there and reads portrait noise).
        extracted, layout = _read_draft_names(frame, debug=True)
        boxes = (
            _compute_top_bar_name_boxes(w, h) if layout == "top_bar"
            else _compute_draft_name_boxes(w, h)
        )

        # Optional debug visualization. Zip rather than index by box: a stubbed or partial OCR
        # result can be shorter than the box list, and the box count differs per layout.
        vis = frame.copy()
        detected_count = 0
        for idx, ((x1, y1, x2, y2), text) in enumerate(zip(boxes, extracted)):
            ok = _is_plausible_name(text)
            detected_count += 1 if ok else 0
            color = (0, 200, 0) if ok else (0, 0, 200)
            cv2.rectangle(vis, (x1, y1), (x2, y2), color, 1)
            label = f"{idx+1}:{(text or '').strip()[:18]}"
            cv2.putText(vis, label, (x1, max(0, y1-5)), cv2.FONT_HERSHEY_SIMPLEX, 0.4, color, 1)

            # Save individual ROI with annotation
            x1c, y1c = max(0, x1), max(0, y1)
            x2c, y2c = min(w, x2), min(h, y2)
            if x2c > x1c and y2c > y1c:
                roi = frame[y1c:y2c, x1c:x2c]
                save_debug_image(roi, f"draft_name_box_{idx+1}", f"{text or 'None'}")

        save_debug_image(vis, "draft_name_boxes",
                         f"Detected {detected_count}/{len(boxes)} ({layout})")

        names = [t for t in extracted if _is_plausible_name(t)]

        # Require minimum number of detected names
        min_required = max(3, len(boxes) // 2)  # at least half, but not less than 3
        is_draft = len(names) >= min_required

        logger.info(names)

        if is_draft:
            logger.info(f"Draft likely: detected {len(names)}/{len(boxes)} names")
        else:
            logger.debug(f"Draft unlikely: detected {len(names)}/{len(boxes)} names")

        return is_draft
    except Exception as e:
        logger.error(f"Error during draft detection: {e}")
        return False

def processDraft(frame, debug=False):
    """Process the draft screen frame and extract team captains.

    Uses the existing top-bar player name extraction to read captains:
    - Radiant captain at position 0
    - Dire captain at position 0

    Returns a dict with 'is_draft': True and 'captains'.
    """
    logger.info("Processing draft screen: extracting team captains")

    result = { 'is_draft': True, 'captains': {'Radiant': None, 'Dire': None} }

    try:
        success, top_bar, center_x = extract_hero_bar(frame, debug=debug)
        if not success or top_bar is None:
            logger.warning("Could not extract hero top bar on draft frame")
            return result

        # Optionally annotate areas for debugging
        if debug:
            annotated = annotate_player_name_areas(top_bar, center_x, debug=debug)
            save_debug_image(annotated, "draft_top_bar_player_areas", "Player name areas on draft screen")

        # Extract captains using existing OCR routine
        if TESSERACT_AVAILABLE:
            rad = extract_player_name(top_bar, center_x, 'Radiant', 0, debug=debug)
            dire = extract_player_name(top_bar, center_x, 'Dire', 0, debug=debug)
            result['captains']['Radiant'] = rad
            result['captains']['Dire'] = dire
        else:
            logger.warning("pytesseract not available; cannot OCR captain names on draft")

        # Also extract draft-phase player names, from whichever layout this frame shows.
        try:
            raw_names, layout = _read_draft_names(frame, debug=debug)
            names = [n if _is_plausible_name(n) else None for n in raw_names]

            result['draft_lane_names'] = names
            result['draft_name_layout'] = layout

            if layout == "top_bar":
                # The top bar is already slot-indexed (Radiant 0-4 then Dire 0-4) and holds all
                # ten players, so it IS the draft order — no captain prefix, no reshuffle. This
                # is the same physical bar the in-game hero detector reads, which makes these
                # indices comparable across the two clips.
                draft_order = names
            else:
                # The card strip carries eight lane names and reads captains separately, and its
                # order is NOT slot order — verified across three matches, the draft->slot map
                # came out as three different permutations with only index 0 (Radiant captain)
                # stable. Downstream must fuzzy-match these by name rather than by position.
                draft_order = [result['captains']['Radiant'], result['captains']['Dire']] + names

            result['draft_player_order'] = (draft_order + [None] * 10)[:10]
        except Exception as e:
            logger.debug(f"Error extracting draft lane names: {e}")

        return result
    except Exception as e:
        logger.error(f"Error processing draft frame: {e}")
        return result

def process_media(media_source, source_type="clip", debug=False, min_score=0.4, debug_templates=False, show_timings=False, num_frames=3, only_draft=False, in_game=False):
    """Process a clip URL or stream username and return the hero detection results.

    Args:
        media_source (str): URL of the Twitch clip or Twitch username
        source_type (str): Type of media source ("clip" or "stream")
        debug (bool): Enable debug mode
        min_score (float): Minimum score threshold
        debug_templates (bool): Enable template debugging
        show_timings (bool): Show timing information
        num_frames (int): Number of frames to capture from the stream (only used for streams)

    Returns:
        dict: Detection results or None if processing failed
    """
    # Start the overall timing
    performance_timer.start('total_execution')

    os.environ["ADD_BORDER"] = "1"
    os.environ["APPLY_BLUR"] = "1"

    # Set debug level
    if debug:
        logger.info("Debug mode enabled")
        logging.getLogger().setLevel(logging.DEBUG)
        os.environ["DEBUG_IMAGES"] = "1"

        # Clear debug directory at the start of the run
        clear_debug_directory()

    # Enable template matching debug images if requested
    if debug_templates:
        os.environ["DEBUG_TEMPLATE_MATCHES"] = "1"
        logger.info("Template matching debug images enabled")

        # Also clear debug directory for template debugging
        if not debug:
            clear_debug_directory()

    # Enable rank banner extraction if requested
    os.environ["EXTRACT_RANK_BANNERS"] = "1"
    os.environ["OCR_RANKS"] = "1"
    os.environ["EXTRACT_PLAYERS"] = "1"

    # Log OCR availability
    if TESSERACT_AVAILABLE:
        logger.info("OCR for rank detection enabled")
    else:
        logger.warning("OCR for rank detection requested but pytesseract is not available")
        if debug:
            print("Warning: OCR for rank detection requested but pytesseract is not available")
            print("Install with: pip install pytesseract")
            print("You also need to install Tesseract OCR: https://github.com/tesseract-ocr/tesseract")

    try:
        frame_paths = []
        clip_details = None

        if source_type == "clip":
            clip_url = media_source
            logger.info(f"Processing clip: {clip_url}")

            # Check if clip_utils is available
            if 'get_clip_details' not in globals():
                logger.error("clip_utils module not available")
                if debug:
                    print("Error: clip_utils module not available")
                return None

            # Get clip details
            performance_timer.start('get_clip_details')
            clip_details = get_clip_details(clip_url)
            performance_timer.stop('get_clip_details')
            logger.info("Clip details retrieved")

            # Ensure frames directory exists
            frames_dir = TEMP_DIR / "frames"
            frames_dir.mkdir(exist_ok=True)

            # Instead of downloading the entire clip and extracting frames
            performance_timer.start('download_clip')
            frame_path = download_single_frame(clip_details)
            frame_paths.append(frame_path)
            performance_timer.stop('download_clip')
            # You can also specify a timestamp (in seconds)
            # frame_path = download_single_frame(clip_details, timestamp=10)  # frame at 10 seconds

            # Extract frames
            # Download the clip
            # performance_timer.start('download_clip')
            # clip_path = download_clip(clip_details)
            # logger.info(f"Clip downloaded to: {clip_path}")
            # frame_paths = extract_frames(clip_path, clip_details=clip_details, frame_interval=10)
            # performance_timer.stop('download_clip')
            logger.info(f"Extracted {len(frame_paths)} frames")

        elif source_type == "stream":
            username = media_source
            logger.info(f"Processing stream for user: {username}")

            # Check if capture_multiple_frames is available in the global scope
            capture_frames_func = None
            if 'capture_multiple_frames' in globals():
                capture_frames_func = globals()['capture_multiple_frames']

            # If not found in globals, try importing it
            if not capture_frames_func:
                try:
                    # Try direct import first
                    import sys
                    sys.path.append(os.path.dirname(os.path.abspath(__file__)))
                    from stream_utils import capture_multiple_frames
                    capture_frames_func = capture_multiple_frames
                except ImportError:
                    try:
                        # Try relative import
                        from .stream_utils import capture_multiple_frames
                        capture_frames_func = capture_multiple_frames
                    except ImportError:
                        logger.error("stream_utils module not available")
                        if debug:
                            print("Error: stream_utils module not available")
                            print("Make sure stream_utils.py is in the same directory as dota_hero_detection.py")
                        return None

            # Ensure frames directory exists
            frames_dir = TEMP_DIR / "frames"
            frames_dir.mkdir(exist_ok=True)

            # Capture frames from the stream
            performance_timer.start('capture_frames')
            frame_paths = capture_frames_func(username, num_frames=num_frames)
            performance_timer.stop('capture_frames')

            if not frame_paths:
                logger.error(f"Failed to capture frames from stream: {username}")
                return None

            logger.info(f"Captured {len(frame_paths)} frames from stream")

        # Strategy scans decode their own candidates. Do not hold a redundant
        # full-resolution frame throughout sampling, recognition and OCR.
        if only_draft or in_game:
            frame = load_image(frame_paths[0])
            if frame is None:
                logger.error(f"Could not load frame: {frame_paths[0]}")
                return None

        # If explicitly handling draft-only endpoint, run draft detection here
        if only_draft:
            if isFrameDraft(frame):
                logger.info("Draft frame confirmed; extracting captains and draft lane names")
                draft_result = processDraft(frame, debug=debug)
                draft_result['source_type'] = source_type
                draft_result['source'] = media_source
                return draft_result
            else:
                logger.info("Not a draft frame according to detector")
                return { 'is_draft': False, 'source_type': source_type, 'source': media_source }

        # In-game (live HUD) detection: the smaller top-bar geometry, heroes only.
        # CCOEFF scores are lower than the picking path's CCORR, so gate on the
        # in-game confidence threshold rather than the default.
        if in_game:
            thr = IN_GAME_CONFIDENCE_THRESHOLD
            heroes = process_frame_for_in_game_heroes(frame_paths[0], debug=debug, frame=frame)
            if heroes:
                heroes.sort(key=lambda h: (h['team'] == 'Dire', h['position']))
                for hero in heroes:
                    if is_low_confidence(hero, thr):
                        hero['low_confidence'] = True
            if not heroes or not is_valid_hud(heroes, threshold=thr):
                strong = sum(1 for h in heroes if not is_low_confidence(h, thr)) if heroes else 0
                logger.warning(
                    f"Rejecting in-game frame: only {strong} confident hero slot(s) "
                    f"(need >= {MIN_VALID_SLOTS}); likely not a live Dota match"
                )
                return None
            players = build_players_from_heroes(heroes)
            return {
                'heroes': heroes,
                'players': players,
                'is_draft': False,
                'detection_source': 'in_game',
                'source_type': source_type,
                'source': media_source,
            }

        # Widen to several frames across the clip before scoring. Reading only frame 0
        # makes the result hostage to capture timing: the roster panel is up for ~30s of
        # a 60s clip, so a clip aimed slightly late has the panel later in the file even
        # though frame 0 shows the pick screen or gameplay. process_frames_for_heroes
        # already scores a list and keeps the best, so this just gives it candidates.
        #
        # Cheap by construction: sampling reuses the clip download the low-confidence
        # rescan below already performs, and colour-bar scoring is a fast template
        # compare — no OCR runs until a winning frame is chosen.
        if source_type == "clip" and clip_details is not None and len(frame_paths) <= 1:
            try:
                performance_timer.start('sample_frames')
                sampled = _sample_clip_frames(clip_details)
                performance_timer.stop('sample_frames')
                if sampled:
                    # Keep frame 0 first so an unchanged clip still scores identically.
                    frame_paths = list(dict.fromkeys(frame_paths + sampled))
                    logger.info(f"Sampled {len(frame_paths)} frames across the clip")
            except Exception as e:
                # Sampling is an optimisation; frame 0 alone still works.
                logger.warning(f"Could not sample extra frames, using frame 0 only: {e}")

        # Use all frames for color bar detection and hero identification
        logger.info(f"Analyzing all frames for hero color bars")

        # Process frames for heroes using our approach
        performance_timer.start('process_frames')
        heroes, best_frame_info = process_frames_for_heroes(frame_paths, debug=debug)
        processing_time = performance_timer.stop('process_frames')

        # Re-scan extra frames to recover low-confidence slots (e.g. a portrait occluded
        # by an overlay in the chosen frame but clear elsewhere) before flagging/gating.
        if heroes and any(is_low_confidence(h) for h in heroes):
            extra_frames = []
            if source_type == "clip" and clip_details is not None:
                try:
                    clip_path = download_clip(clip_details)
                    duration = clip_details.get('duration') or 0
                    interval = max(1, int(duration / (RESCAN_FRAME_COUNT + 1))) if duration else 5
                    rescan_frames = extract_frames(clip_path, clip_details=clip_details, frame_interval=interval)
                    extra_frames = [f for f in rescan_frames if f != best_frame_info.get('frame_path')]
                except Exception as e:
                    logger.warning(f"Could not gather re-scan frames for clip: {e}")
            elif source_type == "stream":
                extra_frames = [f for f in frame_paths if f != best_frame_info.get('frame_path')]

            if extra_frames:
                logger.info(f"Re-scanning {len(extra_frames)} extra frame(s) for low-confidence slots")
                heroes = redetect_low_confidence_slots(heroes, extra_frames, debug=debug)

        # Reject frames that aren't a confident live Dota HUD (e.g. streamer alt-tabbed,
        # Dota not open) instead of emitting garbage heroes.
        if heroes and not is_valid_hud(heroes):
            strong = sum(1 for h in heroes if not is_low_confidence(h))
            logger.warning(
                f"Rejecting frame: only {strong} confident hero slot(s) "
                f"(need >= {MIN_VALID_SLOTS}); likely not a live Dota match"
            )
            return None

        if heroes:
            # Get the best frame information from process_frames_for_heroes
            best_frame_index = best_frame_info['frame_index']
            best_frame_path = best_frame_info['frame_path']
            best_match_score = best_frame_info['match_score']
            detected_colors = best_frame_info['detected_colors']

            # Log the best match results
            if best_match_score == 1.0:
                logger.info(f"Using frame {best_frame_index+1} with perfect color match (10/10)")
            elif best_match_score >= 0.7:
                logger.info(f"Using frame {best_frame_index+1} with partial color match ({int(best_match_score*10)}/10)")
            else:
                logger.warning(f"Best frame only has {int(best_match_score*10)}/10 color matches, results may be unreliable")

            # Sort by team and position
            heroes.sort(key=lambda h: (h['team'] == 'Dire', h['position']))

            # Flag slots that remain below the confidence threshold after re-scan so
            # consumers can caveat or hide a likely-wrong hero.
            for hero in heroes:
                if is_low_confidence(hero):
                    hero['low_confidence'] = True

            # Check if rank banners were extracted
            rank_banners_extracted = any('rank_banner_shape' in hero for hero in heroes)
            if rank_banners_extracted:
                logger.info("Rank banners extracted from hero portraits")

                # Check if ranks were detected with OCR
                ranks_detected = any('rank' in hero for hero in heroes)
                if ranks_detected:
                    logger.info(f"Rank numbers detected for {sum(1 for h in heroes if 'rank' in h)}/{len(heroes)} heroes")

                if debug:
                    logger.info("Rank banner debug images saved with prefix 'rank_banner_'")

            # Check if player names were extracted
            player_names_extracted = any('player_name' in hero for hero in heroes)
            if player_names_extracted:
                logger.info(f"Player names detected for {sum(1 for h in heroes if 'player_name' in h)}/{len(heroes)} heroes")

            # Create a more accessible players structure
            players = build_players_from_heroes(heroes)

            # Extract team captains from the best frame
            captains = extract_team_captains_from_frame(best_frame_path, debug=debug)

            # Format the result as a dictionary
            result = {
                'heroes': heroes,
                'players': players,
                'captains': captains,
                'color_match_score': best_match_score,
                'color_match_percentage': f"{int(best_match_score*100)}%",
                'processing_time': f"{processing_time:.2f}s",
                'frame_count': len(frame_paths),
                'best_frame_index': best_frame_index,
                'source_type': source_type,
                'source': media_source,
                'best_frame_info': best_frame_info
            }

            # Add detected colors for debugging
            if debug:
                result['detected_colors'] = detected_colors

            # Add performance metrics if requested
            if show_timings:
                total_time = performance_timer.stop('total_execution')
                result['total_execution_time'] = f"{total_time:.2f}s"
                result['performance_metrics'] = performance_timer.get_summary()

            return result
        else:
            # The colour gate finds nothing on an All Pick pick screen (heroes aren't
            # picked yet, so there are no colour bars), but that frame carries every
            # player name and rank in the top bar — the richest roster view in the
            # pipeline. Recover it instead of discarding the clip. This third OCR band
            # only ever runs here, on the gate-failure path, never on the success path.
            pick_heroes = _read_pick_screen_roster(best_frame_info.get('frame_path'), debug=debug)
            if pick_heroes:
                players = build_players_from_heroes(pick_heroes)
                return {
                    'heroes': pick_heroes,
                    'players': players,
                    'is_draft': False,
                    'detection_source': 'pick_screen',
                    # Names are known but heroes aren't picked yet — lets consumers
                    # render the roster without a "(?)" hero suffix, same convention
                    # as draft results.
                    'heroes_status': 'waiting',
                    'source_type': source_type,
                    'source': media_source,
                }
            logger.warning("Neither heroes nor a pick-screen roster could be identified")
            return None
    except Exception as e:
        logger.error(f"Error processing media: {e}")
        traceback.print_exc()
        # Clip-not-found from clip_utils.get_clip_details is transient (Twitch's
        # public GQL lags Helix on fresh clips), and so is all-renditions-404
        # (Helix reports the clip ready before CloudFront has the files).
        # Propagate both so the queue worker can re-queue this request instead
        # of generic-failing it through the "no heroes detected" fall-through.
        # Everything else stays as the soft-None failure mode it always was.
        if isinstance(e, ValueError) and (
            'Clip not found or inaccessible' in str(e)
            or 'Clip renditions not yet available' in str(e)
        ):
            raise
        return None
    finally:
        # Make sure to stop the timer if not already stopped
        if 'total_execution' in performance_timer.timings and not performance_timer.timings['total_execution']['stopped']:
            performance_timer.stop('total_execution')

def process_clip_url(clip_url, debug=False, min_score=0.4, debug_templates=False, show_timings=False, only_draft=False, in_game=False):
    """Process a clip URL and return the hero detection results.

    Args:
        clip_url (str): URL of the Twitch clip
        debug (bool): Enable debug mode
        min_score (float): Minimum score threshold
        debug_templates (bool): Enable template debugging
        show_timings (bool): Show timing information
        in_game (bool): Detect from the live in-game top bar instead of the picking layout

    Returns:
        dict: Detection results or None if processing failed
    """
    return process_media(clip_url, source_type="clip", debug=debug, min_score=min_score,
                        debug_templates=debug_templates, show_timings=show_timings, only_draft=only_draft, in_game=in_game)

def process_stream_username(username, debug=False, min_score=0.4, debug_templates=False, show_timings=False, num_frames=3, only_draft=False):
    """Process a Twitch stream by username and return the hero detection results.

    Args:
        username (str): Twitch username
        debug (bool): Enable debug mode
        min_score (float): Minimum score threshold
        debug_templates (bool): Enable template debugging
        show_timings (bool): Show timing information
        num_frames (int): Number of frames to capture from the stream

    Returns:
        dict: Detection results or None if processing failed
    """
    return process_media(username, source_type="stream", debug=debug, min_score=min_score,
                         debug_templates=debug_templates, show_timings=show_timings, num_frames=num_frames, only_draft=only_draft)

def annotate_rank_areas(top_bar, center_x, debug=False):
    """
    Create an annotated version of the top bar with 1px outlines around each rank banner area.

    Args:
        top_bar: The top bar image containing all heroes
        center_x: X-coordinate of the center of the frame
        debug: Whether to save debug images

    Returns:
        Annotated image with rank areas outlined
    """
    try:
        # Start with the existing hero bar from extract_hero_bar function
        visualization = top_bar.copy()
        height, width = visualization.shape[:2]

        # Calculate skew offset based on height
        skew_offset = int(np.tan(np.radians(SKEW_ANGLE_DEGREES)) * HERO_ACTUAL_HEIGHT)

        # Draw outlines for both teams
        for team in ["Radiant", "Dire"]:
            for position in range(5):
                # Calculate hero position
                if team == "Radiant":
                    # Radiant heroes are on the left side
                    x_start = center_x - CLOCK_LEFT_EXTEND - (5-position) * (HERO_WIDTH + HERO_GAP)
                else:  # Dire
                    # Dire heroes are on the right side
                    x_start = center_x + CLOCK_RIGHT_EXTEND + position * (HERO_WIDTH + HERO_GAP) - 10

                # Define the rank banner location (from crop_rank_banner function)
                ref_y_start = 50  # Start a bit higher to ensure we catch the banner
                ref_banner_height = 15  # Taller to ensure we include the entire banner
                ref_banner_width = HERO_WIDTH - 35  # Full hero width to start with
                ref_x_start = x_start + 25  # Start from left edge of hero portrait

                # Make sure we're within bounds
                if ref_x_start < 0:
                    ref_x_start = 0

                if ref_x_start + ref_banner_width > width:
                    ref_banner_width = width - ref_x_start

                if ref_y_start + ref_banner_height > height:
                    ref_banner_height = height - ref_y_start

                # Draw 1px outline around the rank banner area
                color = (0, 255, 0) if team == "Radiant" else (0, 0, 255)  # Green for Radiant, Red for Dire
                cv2.rectangle(visualization,
                             (ref_x_start, ref_y_start),
                             (ref_x_start + ref_banner_width, ref_y_start + ref_banner_height),
                             color, 1)  # 1px outline

                # Add text label
                cv2.putText(visualization, f"{team[0]}{position+1} Rank",
                           (ref_x_start, ref_y_start - 5),
                           cv2.FONT_HERSHEY_SIMPLEX, 0.4, color, 1)

        # Save the visualization
        if debug:
            save_debug_image(visualization, "top_bar_rank_areas_outlined", "Rank banner areas outlined with 1px border")

        return visualization
    except Exception as e:
        logger.error(f"Error creating rank area annotation: {e}")
        return top_bar

def main():
    """Main function."""
    # Start the overall timing
    performance_timer.start('total_execution')

    try:
        parser = argparse.ArgumentParser(description="Detect Dota 2 heroes in a Twitch clip or stream")
        parser.add_argument("clip_url", nargs="?",
                          help="URL of the Twitch clip (required if --stream not provided)")
        parser.add_argument("--stream", help="Twitch username for live stream capture")
        parser.add_argument("--frames", type=int, default=3,
                          help="Number of frames to capture from the stream (default: 3)")
        parser.add_argument("--frame-path", help="Path to a single frame to process")
        parser.add_argument("--debug", action="store_true", help="Enable debug mode")
        parser.add_argument("--output", "-o", default="heroes.json",
                          help="Output file path (default: heroes.json)")
        parser.add_argument("--min-score", type=float, default=0.4,
                          help="Minimum match score (0.0-1.0) to consider a hero identified (default: 0.4)")
        parser.add_argument("--debug-templates", action="store_true",
                          help="Save debug images of template matching results")
        parser.add_argument("--show-timings", action="store_true",
                          help="Show detailed performance timing information")
        parser.add_argument("--keep-debug", action="store_true",
                          help="Don't clear debug directory between runs")
        parser.add_argument("--json-only", action="store_true",
                          help="Only output JSON with no additional text (for API use)")

        args = parser.parse_args()

        # Process a live stream if username is provided
        if args.stream:
            result = process_stream_username(
                username=args.stream,
                debug=args.debug,
                min_score=args.min_score,
                debug_templates=args.debug_templates,
                show_timings=args.show_timings,
                num_frames=args.frames
            )

            if result:
                # If json-only flag is set, just print the JSON output
                if args.json_only:
                    print(json.dumps(result, indent=2))
                elif args.debug:
                    # Debug output is already handled in process_stream_username
                    pass

                # Save to file if output is specified
                if not args.output == "heroes.json" or not args.json_only:
                    with open(args.output, 'w') as f:
                        json.dump(result, f, indent=2)
                    if args.debug:
                        logger.info(f"Saved hero data to {args.output}")

                return 0
            else:
                return 1
        # Process a single frame if path is provided
        elif args.frame_path:
            result = process_frame_for_heroes(
                frame_path=args.frame_path,
                debug=args.debug
            )

            if result:
                # Format the result for output
                output_data = {
                    "heroes": result,
                    "processing_time": f"{performance_timer.get_elapsed('total_execution'):.2f}s",
                    "source_type": "frame",
                    "source": args.frame_path
                }

                # If json-only flag is set, just print the JSON output
                if args.json_only:
                    print(json.dumps(output_data, indent=2))
                elif args.debug:
                    logger.info(f"Processed frame: {args.frame_path}")

                # Save to file if output is specified
                if not args.output == "heroes.json" or not args.json_only:
                    with open(args.output, 'w') as f:
                        json.dump(output_data, f, indent=2)
                    if args.debug:
                        logger.info(f"Saved hero data to {args.output}")

                return 0
            else:
                logger.error(f"Failed to process frame: {args.frame_path}")
                return 1
        # Process a clip if URL is provided
        elif args.clip_url:
            result = process_clip_url(
                clip_url=args.clip_url,
                debug=args.debug,
                min_score=args.min_score,
                debug_templates=args.debug_templates,
                show_timings=args.show_timings
            )

            if result:
                # If json-only flag is set, just print the JSON output
                if args.json_only:
                    print(json.dumps(result, indent=2))
                elif args.debug:
                    # Debug output is already handled in process_clip_url
                    pass

                # Save to file if output is specified
                if not args.output == "heroes.json" or not args.json_only:
                    with open(args.output, 'w') as f:
                        json.dump(result, f, indent=2)
                    if args.debug:
                        logger.info(f"Saved hero data to {args.output}")

                return 0
            else:
                return 1
        else:
            logger.error("Either --frame-path, --stream, or clip_url must be provided")
            parser.print_help()
            return 1
    finally:
        # Always stop the timer at the end
        if 'total_execution' in performance_timer.timings and not performance_timer.timings['total_execution']['stopped']:
            total_time = performance_timer.stop('total_execution')
            logger.info(f"Total execution time: {total_time:.3f} seconds")

if __name__ == "__main__":
    sys.exit(main())
