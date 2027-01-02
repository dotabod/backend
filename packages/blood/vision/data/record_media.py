"""Records what OpenCV reads from a small clip, for media_tests.blood.

Run it in the image `dotabod-compare/vision-media`, from this folder:
    python -I record_media.py
"""

import json
import subprocess
import zlib
from pathlib import Path

import cv2

folder = Path(__file__).parent
# Production is ARM, where OpenCV has no IPP and resizes with its own code.
cv2.ipp.setUseIPP(False)

clip = folder / "clip.mp4"
subprocess.run(
    ["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=426x240:rate=30:duration=4",
     "-pix_fmt", "yuv420p", "-c:v", "libx264", "-crf", "32", "-g", "45", "-bf", "2", str(clip)],
    check=True,
)

capture = cv2.VideoCapture(str(clip))
recorded = {
    "fps": capture.get(cv2.CAP_PROP_FPS),
    "frames": capture.get(cv2.CAP_PROP_FRAME_COUNT),
    "reads": [],
}
for index in (0, 37, 90, 119):
    if index:
        capture.set(cv2.CAP_PROP_POS_FRAMES, index)
    ok, frame = capture.read()
    assert ok, index
    large = cv2.resize(frame, (1920, 1080), interpolation=cv2.INTER_LANCZOS4)
    ok, jpeg = cv2.imencode(".jpg", large)
    recorded["reads"].append(
        {"index": index, "resized": zlib.crc32(large.tobytes()), "jpeg": zlib.crc32(jpeg.tobytes())}
    )
(folder / "media.json").write_text(json.dumps(recorded) + "\n")
