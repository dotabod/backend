import os
import re
import requests
import tempfile
from pathlib import Path
import logging
from tqdm import tqdm
import json
from urllib.parse import quote
import cv2
import numpy as np
import time
import uuid


# Configure logging
logging.basicConfig(
    level=getattr(logging, os.environ.get("LOG_LEVEL", "INFO").upper(), logging.INFO), format="%(asctime)s - %(levelname)s - %(message)s"
)
logger = logging.getLogger(__name__)

# Create temp directory
TEMP_DIR = Path("temp")
TEMP_DIR.mkdir(exist_ok=True)

# Longest wait to connect, or between two reads. It does not limit the whole download.
DOWNLOAD_TIMEOUT_SECONDS = 30


def extract_clip_id(url):
    """Extract the clip ID from a Twitch clip URL."""
    # Expected format: clips.twitch.tv/WonderfulEntertainingWasabiCopyThis-I2pCrWZFkn_EFiZi
    regex = r"clips\.twitch\.tv\/([^\/\s\-]+)(?:\-([^\/\s]+))?"
    match = re.search(regex, url)

    if not match:
        raise ValueError(f"Could not extract clip ID from URL: {url}")

    # Return the slug (first part) or the full ID if the second part exists
    if match.group(2):
        return f"{match.group(1)}-{match.group(2)}"
    return match.group(1)


def _build_download_url(source_url, token):
    """Sign a rendition's sourceURL with the clip's playback access token."""
    return f"{source_url}?token={quote(token['value'])}&sig={token['signature']}"


def _resolve_available_download_url(qualities, token):
    """Pick a download URL whose rendition actually exists on the CDN.

    Twitch's videoQualities sometimes advertises a quality (e.g. 1080) whose file
    was never produced, so CloudFront returns 404. Probe candidates highest->lowest
    with a tiny Range request and fall back to the token's signed clip_uri (which is
    guaranteed to exist). Returns (download_url, quality) for the first candidate
    that does not 404; if every candidate 404s or cannot be probed, raises a
    ValueError marking the clip as still transcoding (transient) so the caller
    can retry later instead of downloading from a URL we know is dead.
    """
    candidates = []  # (download_url, quality)
    for q in qualities:
        source_url = q.get("sourceURL")
        if source_url and source_url.startswith("http"):
            candidates.append((_build_download_url(source_url, token), q.get("quality")))

    # Append the token's signed clip_uri as a guaranteed-good fallback.
    try:
        clip_uri = json.loads(token["value"]).get("clip_uri")
        if clip_uri and clip_uri.startswith("http"):
            fallback_url = _build_download_url(clip_uri, token)
            if all(fallback_url != url for url, _ in candidates):
                m = re.search(r"/(\d+)/index\.mp4", clip_uri)
                candidates.append((fallback_url, m.group(1) if m else None))
    except (ValueError, KeyError, TypeError) as e:
        logger.warning(f"Could not parse clip_uri from token value: {e}")

    if not candidates:
        raise ValueError("No valid sourceURL or clip_uri available for clip")

    headers = {
        "Range": "bytes=0-0",
        "User-Agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/91.0.4472.124 Safari/537.36",
    }
    for download_url, quality in candidates:
        try:
            response = requests.get(download_url, headers=headers, stream=True, timeout=10)
            response.close()
            if response.status_code == 404:
                logger.warning(
                    f"Rendition missing (404) for quality {quality}, trying next candidate"
                )
                continue
            logger.info(
                f"Resolved available download URL at quality {quality} (status {response.status_code})"
            )
            return download_url, quality
        except requests.RequestException as e:
            logger.warning(f"Probe failed for quality {quality}: {e}; trying next candidate")

    # Every candidate 404'd (or couldn't be probed) — the clip is almost
    # certainly still transcoding: Helix reports duration > 0 from capture
    # metadata before the renditions exist on CloudFront. Raise a distinct
    # error instead of returning a URL we know is dead, so the queue worker
    # can classify this as transient and retry rather than burning four
    # escalating downloads in download_single_frame and failing permanently.
    raise ValueError(
        "Clip renditions not yet available (all candidates returned 404); "
        "clip is likely still transcoding"
    )


def get_clip_details(url, max_retries=10, retry_delay=2, max_retry_delay=15):
    """Get clip details and download URL using Twitch's API.

    Twitch's public GQL graph lags behind Helix by tens of seconds after a fresh
    clip is created — Helix reports the clip ready, but `VideoAccessToken_Clip`
    still returns `data.clip = null` for ~30s+. The earlier 5-attempt budget
    (~26s wall time) abandoned ~half the production clips mid-lag. Wait long
    enough to cover the observed Helix→GQL gap; capping per-delay at
    max_retry_delay keeps the schedule from running away at high retry counts.
    """
    clip_id = extract_clip_id(url)

    # Initialize retry counter
    retry_count = 0
    last_error = None

    while retry_count < max_retries:
        try:
            # First request: Get clip token and video qualities
            headers = {
                "Client-ID": "kimne78kx3ncx6brgo4mv6wki5h1ko",  # Public client ID used by web client
                "User-Agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/91.0.4472.124 Safari/537.36",
            }

            # Twitch periodically rotates the sha256Hash for `VideoAccessToken_Clip`
            # (last seen returning `PersistedQueryNotFound` 2026-05-26), which made
            # every clip lookup raise "Clip not found or inaccessible" even though
            # the clip existed. Sending the full query body costs ~1KB extra per
            # request and is immune to that rotation. Same operationName + shape
            # the web player uses.
            gql_query = {
                "operationName": "VideoAccessToken_Clip",
                "query": (
                    "query VideoAccessToken_Clip($slug: ID!) {"
                    " clip(slug: $slug) {"
                    " id"
                    " playbackAccessToken("
                    "params: {platform: \"web\", playerBackend: \"mediaplayer\", playerType: \"site\"}"
                    ") { signature value }"
                    " videoQualities { sourceURL quality frameRate }"
                    " durationSeconds title broadcaster { displayName } createdAt"
                    " } }"
                ),
                "variables": {"slug": clip_id},
            }

            logger.info(
                f"Sending GQL request for clip: {clip_id} (attempt {retry_count + 1}/{max_retries})"
            )
            response = requests.post(
                "https://gql.twitch.tv/gql", headers=headers, json=gql_query
            )
            response.raise_for_status()

            # Parse response
            data = response.json()
            logger.debug(f"API response: {json.dumps(data, indent=2)}")

            clip_data = data.get("data", {}).get("clip")

            if not clip_data:
                logger.error(
                    f"Clip data not found in response: {json.dumps(data, indent=2)}"
                )
                raise ValueError(f"Clip not found or inaccessible: {clip_id}")

            # Check if we have playback token and video qualities
            if not clip_data.get("playbackAccessToken") or not clip_data.get(
                "videoQualities"
            ):
                clip_created_at = clip_data.get("createdAt")
                logger.warning(
                    f"Missing playback token or qualities for clip: {clip_id}, created at: {clip_created_at}"
                )

                # If we've tried the maximum number of times, log the clip data and raise an error
                if retry_count >= max_retries - 1:
                    logger.error(
                        f"Missing playback token or qualities after {max_retries} attempts: {json.dumps(clip_data, indent=2)}"
                    )
                    raise ValueError(
                        f"Could not obtain playback token or video qualities for clip: {clip_id}"
                    )

                # Otherwise, increment retry counter and wait before trying again
                retry_count += 1
                logger.info(
                    f"Clip may be newly created, waiting {retry_delay} seconds before retry {retry_count}/{max_retries}"
                )
                time.sleep(retry_delay)
                # Increase the delay for subsequent retries
                retry_delay *= 1.5
                continue

            # Store all available qualities for reference
            available_qualities = [q["quality"] for q in clip_data["videoQualities"]]
            logger.info(f"Available qualities: {available_qualities}")

            token = clip_data["playbackAccessToken"]

            # Pick a rendition that actually exists on the CDN. Twitch sometimes
            # advertises a quality whose file was never produced (CloudFront 404s),
            # so probe candidates highest->lowest and fall back to the token clip_uri.
            download_url, selected_quality = _resolve_available_download_url(
                clip_data["videoQualities"], token
            )
            logger.info(f"Selected quality: {selected_quality}p")
            logger.debug(f"Constructed download URL: {download_url}")

            return {
                "id": clip_id,
                "url": url,
                "download_url": download_url,
                "duration": clip_data.get("durationSeconds"),
                "title": clip_data.get("title"),
                "broadcaster": clip_data.get("broadcaster", {}).get("displayName"),
                "created_at": clip_data.get("createdAt"),
                "qualities": clip_data["videoQualities"],
                "selected_quality": selected_quality,  # Actual rendition downloaded
                "available_qualities": available_qualities,  # All advertised qualities
            }
        except Exception as e:
            last_error = e
            if retry_count >= max_retries - 1:
                logger.error(
                    f"Error getting clip details using API after {max_retries} attempts: {e}"
                )
                raise

            retry_count += 1
            logger.warning(
                f"Error on attempt {retry_count}/{max_retries}: {e}. Waiting {retry_delay} seconds before retry."
            )
            time.sleep(retry_delay)
            # Increase the delay for subsequent retries, capped to keep the
            # tail of a 10-attempt schedule bounded (~15s per wait, ~2min total).
            retry_delay = min(retry_delay * 1.5, max_retry_delay)

    # This code should not be reached due to the raise in the loop, but just in case
    raise last_error or ValueError(
        f"Failed to get clip details after {max_retries} attempts"
    )


def _clip_file(clip_id):
    """Path of a finished clip. The ID can come from a request, so it must stay inside TEMP_DIR."""
    folder = os.path.realpath(TEMP_DIR)
    path = os.path.realpath(os.path.join(folder, f"{clip_id}.mp4"))
    if not path.startswith(folder + os.sep):
        raise ValueError("Invalid clip ID")
    return Path(path)


def download_clip(clip_details):
    """Download the clip, or reuse an earlier complete download.

    Data goes to a temporary name that is renamed at the end. A file at the final
    path is therefore always complete, even when a download is cut off or another
    worker is still fetching the same clip.
    """
    if not clip_details.get("download_url"):
        raise ValueError("No download URL available")

    clip_id = clip_details["id"]
    output_path = _clip_file(clip_id)

    # Check if the file already exists in temp directory
    if output_path.exists():
        logger.info(f"Clip already exists at {output_path}, skipping download")
        return str(output_path)

    # Keep the .mp4 suffix so the temp sweeper in api_server.py removes files left by a crash.
    partial_path = TEMP_DIR / f"{uuid.uuid4().hex}.part.mp4"
    try:
        logger.info(f"Downloading clip to {output_path}")

        # Stream download with progress bar
        response = requests.get(
            clip_details["download_url"], stream=True, timeout=DOWNLOAD_TIMEOUT_SECONDS
        )
        response.raise_for_status()

        total_size = int(response.headers.get("content-length", 0))
        block_size = 64 * 1024  # Amortize Python and progress updates over 64 KiB.

        with (
            open(partial_path, "wb") as f,
            tqdm(
                desc="Downloading",
                total=total_size,
                unit="iB",
                unit_scale=True,
                unit_divisor=1024,
            ) as bar,
        ):
            for data in response.iter_content(block_size):
                size = f.write(data)
                bar.update(size)

        partial_path.replace(output_path)
        return str(output_path)
    except Exception as e:
        partial_path.unlink(missing_ok=True)
        logger.error(f"Error downloading clip: {e}")
        raise


def extract_frames(
    video_path, clip_details=None, start_time=0, end_time=None, frame_interval=1
):
    """
    Extract frames from the video starting from the end and working backwards.
    Uses OpenCV directly instead of MoviePy for better compatibility with Twitch clips.
    Will reuse existing frames if they've already been extracted.
    Resizes frames to 1080p if the video quality is different to ensure hero detection works properly.

    Args:
        video_path: Path to the video file
        clip_details: Dictionary containing clip details, including 'selected_quality'
        start_time: Start time in seconds
        end_time: End time in seconds (if None, uses video duration)
        frame_interval: Interval between frames in seconds

    Returns:
        List of paths to extracted frames
    """
    try:
        # Create frames directory
        frames_dir = TEMP_DIR / "frames"
        frames_dir.mkdir(exist_ok=True)

        # Get clip ID from video path to create a unique prefix for this clip's frames
        video_file = Path(video_path).name
        clip_id = video_file.split(".")[0]  # Remove extension
        frame_prefix = f"{clip_id}_frame_"

        # Check if frames for this clip already exist
        existing_frames = sorted(list(frames_dir.glob(f"{clip_id}_frame_*.jpg")))

        if existing_frames:
            logger.info(
                f"Found {len(existing_frames)} existing frames for this clip, reusing them"
            )
            return [str(frame) for frame in existing_frames]

        # Open the video file
        logger.info(f"Opening video file with OpenCV: {video_path}")
        cap = cv2.VideoCapture(video_path)

        if not cap.isOpened():
            raise ValueError(f"Could not open video file: {video_path}")

        # Get video properties
        fps = cap.get(cv2.CAP_PROP_FPS)
        frame_count = int(cap.get(cv2.CAP_PROP_FRAME_COUNT))
        duration = frame_count / fps if fps > 0 else 0

        # Get current video dimensions
        orig_width = int(cap.get(cv2.CAP_PROP_FRAME_WIDTH))
        orig_height = int(cap.get(cv2.CAP_PROP_FRAME_HEIGHT))

        # Determine if resizing is needed
        need_resize = False
        target_width, target_height = 1920, 1080  # 1080p resolution

        if clip_details and "selected_quality" in clip_details:
            selected_quality = clip_details["selected_quality"]
            logger.info(f"Original video quality: {selected_quality}p")

            # Check if we need to resize based on selected quality
            if selected_quality != "1080":
                need_resize = True
                logger.info(
                    f"Frames will be resized from {orig_width}x{orig_height} to {target_width}x{target_height}"
                )

        logger.info(
            f"Video properties: FPS={fps}, Frames={frame_count}, Resolution={orig_width}x{orig_height}, Duration={duration:.2f}s"
        )

        # If end_time is not specified, use the video duration
        if end_time is None:
            end_time = duration

        # Generate frame timestamps (working backwards)
        timestamps = []
        current_time = min(end_time, duration)
        while current_time >= start_time:
            timestamps.append(current_time)
            current_time -= frame_interval

        # Sort timestamps in ascending order for sequential reading
        timestamps.sort()

        # Extract frames
        frame_paths = []
        logger.info(f"Extracting {len(timestamps)} frames")

        with tqdm(total=len(timestamps), desc="Extracting frames") as progress_bar:
            for i, timestamp in enumerate(timestamps):
                # Convert timestamp to frame index
                frame_idx = int(timestamp * fps)

                # Set the video capture to the desired frame
                cap.set(cv2.CAP_PROP_POS_FRAMES, frame_idx)

                # Read the frame
                ret, frame = cap.read()

                if not ret:
                    logger.warning(
                        f"Could not read frame at timestamp {timestamp}s (frame {frame_idx})"
                    )
                    continue

                # Resize frame to 1080p if needed
                if need_resize and frame is not None:
                    frame = cv2.resize(
                        frame,
                        (target_width, target_height),
                        interpolation=cv2.INTER_LANCZOS4,
                    )

                # Save the frame as an image with clip ID prefix
                frame_path = frames_dir / f"{frame_prefix}{i:05d}.jpg"
                cv2.imwrite(str(frame_path), frame)

                # Verify that the frame was actually saved
                if not frame_path.exists():
                    logger.warning(f"Failed to save frame at {frame_path}")
                    continue

                # Verify the saved file is a valid image file with non-zero size
                if frame_path.stat().st_size == 0:
                    logger.warning(f"Frame file at {frame_path} has zero size")
                    continue

                frame_paths.append(str(frame_path))
                progress_bar.update(1)

        # Release the video capture
        cap.release()

        # Final verification - make sure we actually extracted some frames
        if not frame_paths:
            logger.error("No frames were successfully extracted")
            # Check if frames directory exists and is accessible
            if not frames_dir.exists():
                logger.error(f"Frames directory {frames_dir} does not exist")
            elif not os.access(str(frames_dir), os.W_OK):
                logger.error(f"No write permission for frames directory {frames_dir}")
            # List contents of temp directory to help diagnose issues
            logger.info(f"Contents of temp directory: {os.listdir(TEMP_DIR)}")

        else:
            logger.info(
                f"Successfully extracted {len(frame_paths)} frames to {frames_dir}"
            )

        return frame_paths
    except Exception as e:
        logger.error(f"Error extracting frames: {e}")
        raise


def download_single_frame(clip_details, timestamp=None):
    """
    Download and extract a single frame from a Twitch clip without downloading the entire clip.
    Uses HTTP Range requests to efficiently fetch a small portion of the video.

    Args:
        clip_details: Dictionary containing clip details from get_clip_details()
        timestamp: Time in seconds to extract the frame from (default: first frame of the clip)

    Returns:
        Path to the extracted frame image
    """
    if not clip_details.get("download_url"):
        raise ValueError("No download URL available")

    clip_id = clip_details["id"]

    # Create frames directory
    frames_dir = TEMP_DIR / "frames"
    frames_dir.mkdir(exist_ok=True)

    # Define output path for the frame
    frame_path = frames_dir / f"{clip_id}.jpg"

    # Check if we already have this frame
    if frame_path.exists():
        logger.info(f"Frame already exists at {frame_path}, reusing it")
        return str(frame_path)

    # If timestamp not specified, use the first frame of the clip
    if timestamp is None:
        timestamp = 0  # Use the beginning of the clip
        logger.info(f"No timestamp specified, using first frame: {timestamp}s")

    logger.info(f"Fetching single frame at timestamp {timestamp}s from clip {clip_id}")

    temp_path = None
    cap = None
    frame = None
    try:
        # Create a temporary file for the video segment
        with tempfile.NamedTemporaryFile(suffix=".mp4", delete=False) as temp_file:
            temp_path = temp_file.name

        # More aggressive approach to minimize download size:
        # 1. Download a small header portion (to get metadata)
        # 2. Then download a small chunk around our target timestamp

        # Step 1: Download just enough to get the MP4 header (typically within first 1MB)
        header_size = 512 * 1024  # 512KB should be enough for most MP4 headers

        # First, try to get just the MP4 header
        headers = {
            "Range": f"bytes=0-{header_size - 1}",
            "User-Agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/91.0.4472.124 Safari/537.36",
        }

        logger.info(f"Downloading MP4 header (first {header_size} bytes)")
        response = requests.get(
            clip_details["download_url"], headers=headers, stream=True
        )

        # Check if we got a partial content response
        if response.status_code != 206:
            logger.warning(
                f"Server doesn't support range requests (status: {response.status_code}). Falling back to alternative method."
            )
            # Fall back to downloading a larger chunk from the beginning
            header_size = 5 * 1024 * 1024  # 5MB
            headers = {
                "Range": f"bytes=0-{header_size - 1}",
                "User-Agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/91.0.4472.124 Safari/537.36",
            }
            response = requests.get(
                clip_details["download_url"], headers=headers, stream=True
            )

        # Write header portion to temp file
        with open(temp_path, "wb") as f:
            for chunk in response.iter_content(chunk_size=8192):
                if chunk:
                    f.write(chunk)

        # Open the file to check if we have enough data to get video info
        cap = cv2.VideoCapture(temp_path)
        if not cap.isOpened():
            logger.warning(
                "Couldn't open video with header only, downloading more data"
            )
            cap.release()

            # If we couldn't open with just the header, download a bit more
            # Since we want the first frame, we'll download more from the beginning
            download_size = 10 * 1024 * 1024  # 10MB from the beginning

            headers = {
                "Range": f"bytes=0-{download_size - 1}",
                "User-Agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/91.0.4472.124 Safari/537.36",
            }

            logger.info(
                f"Downloading larger portion of video from beginning: {download_size / (1024 * 1024):.1f}MB"
            )
            response = requests.get(
                clip_details["download_url"], headers=headers, stream=True
            )

            with open(temp_path, "wb") as f:
                for chunk in response.iter_content(chunk_size=8192):
                    if chunk:
                        f.write(chunk)

            # Try opening again
            cap = cv2.VideoCapture(temp_path)

            if not cap.isOpened():
                logger.warning(
                    "Still couldn't open video, attempting one final approach"
                )
                cap.release()

                # Last resort: try a direct seek approach
                # This works for some streaming formats where the moov atom is at the end
                # For first frame, we just need a larger chunk from the beginning
                first_chunk_size = 20 * 1024 * 1024  # 20MB from the beginning

                # Download first chunk
                headers = {
                    "Range": f"bytes=0-{first_chunk_size - 1}",
                    "User-Agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/91.0.4472.124 Safari/537.36",
                }

                logger.info(
                    f"Trying larger chunk approach: 0-{first_chunk_size - 1} bytes"
                )
                response = requests.get(
                    clip_details["download_url"], headers=headers, stream=True
                )

                with open(temp_path, "wb") as f:
                    for chunk in response.iter_content(chunk_size=8192):
                        if chunk:
                            f.write(chunk)

                # Try opening again
                cap = cv2.VideoCapture(temp_path)

                if not cap.isOpened():
                    # If all approaches fail, fall back to downloading the whole clip
                    logger.warning(
                        "All optimized download approaches failed. Falling back to downloading the entire clip."
                    )
                    full_download = True
                else:
                    full_download = False
            else:
                full_download = False
        else:
            # Check if we can actually read a frame with just the header
            ret, frame = cap.read()
            if not ret:
                # If we can't read a frame, we need more data
                logger.info(
                    "Header downloaded but can't read frames yet, downloading more data from beginning"
                )
                cap.release()

                # Since we want the first frame, download more from the beginning
                download_size = 10 * 1024 * 1024  # 10MB
                headers = {
                    "Range": f"bytes=0-{download_size}",
                    "User-Agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/91.0.4472.124 Safari/537.36",
                }

                logger.info(
                    f"Downloading {download_size / (1024 * 1024):.1f}MB from beginning"
                )
                response = requests.get(
                    clip_details["download_url"], headers=headers, stream=True
                )

                with open(temp_path, "wb") as f:  # Overwrite with a fresh download
                    for chunk in response.iter_content(chunk_size=8192):
                        if chunk:
                            f.write(chunk)

                cap = cv2.VideoCapture(temp_path)
                full_download = True
                if cap.isOpened():
                    ret, frame = cap.read()
                    full_download = not ret
            else:
                full_download = False

        # If we need to download the full clip as a last resort
        if full_download:
            cap.release()
            frame = None
            logger.warning(
                "Optimized approaches failed. Downloading entire clip as last resort."
            )
            headers = {
                "User-Agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/91.0.4472.124 Safari/537.36"
            }

            logger.info("Downloading the entire clip")
            response = requests.get(
                clip_details["download_url"], headers=headers, stream=True
            )
            response.raise_for_status()

            with open(temp_path, "wb") as f:
                for chunk in response.iter_content(chunk_size=8192):
                    if chunk:
                        f.write(chunk)

            cap = cv2.VideoCapture(temp_path)
            if not cap.isOpened():
                raise ValueError(
                    f"Could not open video file even after downloading the entire clip: {temp_path}"
                )

        # Get video properties
        fps = cap.get(cv2.CAP_PROP_FPS)
        frame_count = int(cap.get(cv2.CAP_PROP_FRAME_COUNT))
        orig_width = int(cap.get(cv2.CAP_PROP_FRAME_WIDTH))
        orig_height = int(cap.get(cv2.CAP_PROP_FRAME_HEIGHT))
        actual_duration = frame_count / fps if fps > 0 else 0

        logger.info(
            f"Video properties: FPS={fps}, Frames={frame_count}, Duration={actual_duration:.2f}s, Resolution={orig_width}x{orig_height}"
        )

        # A successful probe already decoded frame zero. Only read again
        # after switching to a new file that has not been probed.
        if frame is None:
            ret, frame = cap.read()
            if not ret:
                frame = None

        if frame is None:
            # If seeking to first frame fails, try getting a frame near the beginning
            logger.warning(f"Could not read first frame, trying alternate frames")

            # Try a few different frames near the beginning
            test_positions = [1, 5, 10, 30]
            for pos in test_positions:
                cap.set(cv2.CAP_PROP_POS_FRAMES, pos)
                ret, frame = cap.read()
                if ret:
                    logger.info(f"Successfully read frame at position {pos}")
                    break

            if not ret:
                raise ValueError(f"Could not read any frames from the video")

        # Resize frame to 1080p if needed
        target_width, target_height = 1920, 1080
        if orig_width != target_width or orig_height != target_height:
            frame = cv2.resize(
                frame, (target_width, target_height), interpolation=cv2.INTER_LANCZOS4
            )

        # Save the frame
        cv2.imwrite(str(frame_path), frame)

        # Verify the frame was saved successfully
        if not frame_path.exists() or frame_path.stat().st_size == 0:
            raise ValueError(f"Failed to save frame to {frame_path}")

        logger.info(f"Successfully extracted first frame to {frame_path}")
        return str(frame_path)

    except Exception as e:
        logger.error(f"Error extracting single frame: {e}")
        raise
    finally:
        if cap is not None:
            cap.release()
        if temp_path is not None:
            try:
                os.unlink(temp_path)
            except OSError as error:
                logger.warning(f"Failed to delete temporary file {temp_path}: {error}")
