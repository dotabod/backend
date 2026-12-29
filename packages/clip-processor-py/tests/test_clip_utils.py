"""Tests for clip_utils.get_clip_details: CDN quality fallback + retry/backoff.

Ported from the old unittest module and extended with retry characterization so
the retry loop's behavior is pinned before it gets extracted into a shared helper.
"""

import json
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from unittest.mock import MagicMock, patch
from urllib.parse import quote

import pytest

import clip_utils

CLIP_SLUG = "SoftAlluringPorcupineWoofer-S0qyX3h5b6Xh-KqE"
BASE = "https://d1ndex63qxojbr.cloudfront.net/nauth/abc/landscape/h264"
URL_1080 = f"{BASE}/1080/index.mp4"
URL_720 = f"{BASE}/720/index.mp4"


def make_token(clip_uri):
    return {
        "value": json.dumps({"clip_uri": clip_uri, "clip_slug": CLIP_SLUG}),
        "signature": "sigvalue",
    }


def gql_response(qualities, token):
    resp = MagicMock()
    resp.raise_for_status.return_value = None
    resp.json.return_value = {
        "data": {
            "clip": {
                "playbackAccessToken": token,
                "videoQualities": qualities,
                "durationSeconds": 30,
                "title": "t",
                "broadcaster": {"displayName": "b"},
                "createdAt": "2026-05-20T00:00:00Z",
            }
        }
    }
    return resp


def probe(status_code):
    resp = MagicMock()
    resp.status_code = status_code
    resp.close.return_value = None
    return resp


def test_falls_back_to_720_when_1080_is_404():
    qualities = [
        {"quality": "1080", "sourceURL": URL_1080},
        {"quality": "720", "sourceURL": URL_720},
    ]
    token = make_token(URL_720)
    with patch("clip_utils.requests") as mock_requests:
        mock_requests.RequestException = Exception
        mock_requests.post.return_value = gql_response(qualities, token)
        mock_requests.get.side_effect = [probe(404), probe(206)]
        details = clip_utils.get_clip_details(f"https://clips.twitch.tv/{CLIP_SLUG}")
    assert details["selected_quality"] == "720"
    assert details["download_url"].startswith(URL_720)
    assert f"sig={token['signature']}" in details["download_url"]
    assert quote(token["value"]) in details["download_url"]


def test_uses_1080_when_available():
    qualities = [
        {"quality": "1080", "sourceURL": URL_1080},
        {"quality": "720", "sourceURL": URL_720},
    ]
    token = make_token(URL_720)
    with patch("clip_utils.requests") as mock_requests:
        mock_requests.RequestException = Exception
        mock_requests.post.return_value = gql_response(qualities, token)
        mock_requests.get.side_effect = [probe(206)]
        details = clip_utils.get_clip_details(f"https://clips.twitch.tv/{CLIP_SLUG}")
    assert details["selected_quality"] == "1080"
    assert details["download_url"].startswith(URL_1080)


def test_clip_uri_fallback_when_all_qualities_404():
    qualities = [{"quality": "1080", "sourceURL": URL_1080}]
    token = make_token(URL_720)
    with patch("clip_utils.requests") as mock_requests:
        mock_requests.RequestException = Exception
        mock_requests.post.return_value = gql_response(qualities, token)
        mock_requests.get.side_effect = [probe(404), probe(206)]
        details = clip_utils.get_clip_details(f"https://clips.twitch.tv/{CLIP_SLUG}")
    assert details["selected_quality"] == "720"
    assert details["download_url"].startswith(URL_720)


def test_raises_when_every_candidate_404():
    # All renditions 404 = clip still transcoding. get_clip_details retries the
    # whole GQL+probe cycle, then raises the transient marker error so the
    # queue worker re-queues instead of failing permanently on a dead URL.
    qualities = [
        {"quality": "1080", "sourceURL": URL_1080},
        {"quality": "720", "sourceURL": URL_720},
    ]
    token = make_token(URL_720)
    with patch("clip_utils.requests") as mock_requests, \
         patch("clip_utils.time.sleep"):
        mock_requests.RequestException = Exception
        mock_requests.post.return_value = gql_response(qualities, token)
        # 2 advertised candidates probed per attempt, 3 attempts.
        mock_requests.get.side_effect = [probe(404), probe(404)] * 3
        with pytest.raises(ValueError, match="Clip renditions not yet available"):
            clip_utils.get_clip_details(
                f"https://clips.twitch.tv/{CLIP_SLUG}", max_retries=3
            )
    assert mock_requests.post.call_count == 3


def test_retries_then_raises_after_max_attempts():
    with patch("clip_utils.requests") as mock_requests, \
         patch("clip_utils.time.sleep") as sleep:
        mock_requests.RequestException = Exception
        mock_requests.post.side_effect = RuntimeError("network down")
        with pytest.raises(RuntimeError, match="network down"):
            clip_utils.get_clip_details(
                f"https://clips.twitch.tv/{CLIP_SLUG}", max_retries=3, retry_delay=2
            )
    # 3 attempts, sleeping between (not after the last) with 1.5x backoff
    assert mock_requests.post.call_count == 3
    assert [c.args[0] for c in sleep.call_args_list] == [2, 3.0]


def test_succeeds_on_second_attempt():
    qualities = [{"quality": "1080", "sourceURL": URL_1080}]
    token = make_token(URL_1080)
    with patch("clip_utils.requests") as mock_requests, \
         patch("clip_utils.time.sleep"):
        mock_requests.RequestException = Exception
        mock_requests.post.side_effect = [RuntimeError("blip"), gql_response(qualities, token)]
        mock_requests.get.side_effect = [probe(206)]
        details = clip_utils.get_clip_details(
            f"https://clips.twitch.tv/{CLIP_SLUG}", max_retries=3
        )
    assert details["selected_quality"] == "1080"
    assert mock_requests.post.call_count == 2


def test_build_download_url_encodes_token_and_signature():
    token = make_token(URL_1080)
    url = clip_utils._build_download_url(URL_1080, token)
    assert url.startswith(URL_1080 + "?token=")
    assert quote(token["value"]) in url
    assert f"sig={token['signature']}" in url


def test_resolve_raises_when_no_candidates():
    token = {"value": json.dumps({}), "signature": "s"}  # no clip_uri
    with patch("clip_utils.requests") as mock_requests:
        mock_requests.RequestException = Exception
        with pytest.raises(ValueError, match="No valid sourceURL"):
            clip_utils._resolve_available_download_url([], token)


# --------------------------------------------------------------------------- #
# get_clip_details — malformed GQL
# --------------------------------------------------------------------------- #
def test_get_clip_details_raises_when_clip_missing():
    resp = MagicMock()
    resp.raise_for_status.return_value = None
    resp.json.return_value = {"data": {"clip": None}}
    with patch("clip_utils.requests") as mock_requests, \
         patch("clip_utils.time.sleep"):
        mock_requests.RequestException = Exception
        mock_requests.post.return_value = resp
        with pytest.raises(ValueError, match="Clip not found"):
            clip_utils.get_clip_details(f"https://clips.twitch.tv/{CLIP_SLUG}", max_retries=1)


# --------------------------------------------------------------------------- #
# download_single_frame — early-return seams (no network/cv2)
# --------------------------------------------------------------------------- #
def test_download_single_frame_raises_without_url():
    with pytest.raises(ValueError, match="No download URL"):
        clip_utils.download_single_frame({"id": "c1"})


def test_download_single_frame_reuses_existing_frame(tmp_path):
    frames_dir = tmp_path / "frames"
    frames_dir.mkdir()
    (frames_dir / "c1.jpg").write_bytes(b"cached")
    with patch.object(clip_utils, "TEMP_DIR", tmp_path), \
         patch("clip_utils.requests") as mock_requests:
        out = clip_utils.download_single_frame({"id": "c1", "download_url": "http://x"})
    assert out.endswith("c1.jpg")
    mock_requests.get.assert_not_called()  # reused, never hit the network


# --------------------------------------------------------------------------- #
# download_clip
# --------------------------------------------------------------------------- #
def test_download_clip_raises_without_url():
    with pytest.raises(ValueError, match="No download URL"):
        clip_utils.download_clip({"id": "c1"})


def test_download_clip_reuses_existing_file(tmp_path):
    (tmp_path / "c1.mp4").write_bytes(b"cached")
    with patch.object(clip_utils, "TEMP_DIR", tmp_path), \
         patch("clip_utils.requests") as req:
        out = clip_utils.download_clip({"id": "c1", "download_url": "http://x"})
    assert out.endswith("c1.mp4")
    req.get.assert_not_called()


def test_download_clip_streams_and_writes(tmp_path):
    resp = MagicMock()
    resp.raise_for_status.return_value = None
    resp.headers.get.return_value = 6
    resp.iter_content.return_value = [b"abc", b"def"]
    with patch.object(clip_utils, "TEMP_DIR", tmp_path), \
         patch.object(clip_utils, "tqdm", MagicMock()), \
         patch("clip_utils.requests") as req:
        req.get.return_value = resp
        out = clip_utils.download_clip({"id": "c2", "download_url": "http://x"})
    assert (tmp_path / "c2.mp4").read_bytes() == b"abcdef"
    assert out.endswith("c2.mp4")


def test_download_clip_does_not_reuse_a_cut_off_download(tmp_path):
    body = b"x" * 200_000
    sent_lengths = [70_000, len(body)]

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body[: sent_lengths.pop(0)])

        def log_message(self, *args):
            pass

    server = HTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    details = {"id": "c3", "download_url": f"http://127.0.0.1:{server.server_port}/"}
    try:
        with patch.object(clip_utils, "TEMP_DIR", tmp_path), \
             patch.object(clip_utils, "tqdm", MagicMock()):
            with pytest.raises(clip_utils.requests.RequestException):
                clip_utils.download_clip(details)
            assert list(tmp_path.iterdir()) == []

            clip_utils.download_clip(details)
    finally:
        server.shutdown()
        server.server_close()
    assert [f.name for f in tmp_path.iterdir()] == ["c3.mp4"]
    assert (tmp_path / "c3.mp4").read_bytes() == body


@pytest.mark.parametrize("clip_id", ["../outside", "a/../../outside", "/outside"])
def test_download_clip_refuses_an_id_outside_the_temp_folder(tmp_path, clip_id):
    with patch.object(clip_utils, "TEMP_DIR", tmp_path / "temp"), \
         patch("clip_utils.requests") as req:
        with pytest.raises(ValueError, match="Invalid clip ID"):
            clip_utils.download_clip({"id": clip_id, "download_url": "http://x"})
    req.get.assert_not_called()
    assert list(tmp_path.iterdir()) == []


def test_download_clip_hides_the_file_until_it_is_complete(tmp_path):
    names_during_download = []

    def chunks(_size):
        yield b"abc"
        names_during_download.extend(f.name for f in tmp_path.glob("*.mp4"))
        yield b"def"

    resp = MagicMock()
    resp.headers.get.return_value = 6
    resp.iter_content.side_effect = chunks
    with patch.object(clip_utils, "TEMP_DIR", tmp_path), \
         patch.object(clip_utils, "tqdm", MagicMock()), \
         patch("clip_utils.requests") as req:
        req.get.return_value = resp
        clip_utils.download_clip({"id": "c4", "download_url": "http://x"})
    # The temp sweeper only finds *.mp4, so a file left by a crash must match it.
    assert len(names_during_download) == 1
    assert names_during_download != ["c4.mp4"]
    assert [f.name for f in tmp_path.iterdir()] == ["c4.mp4"]
    assert req.get.call_args.kwargs["timeout"] == clip_utils.DOWNLOAD_TIMEOUT_SECONDS


# --------------------------------------------------------------------------- #
# extract_frames
# --------------------------------------------------------------------------- #
def test_extract_frames_reuses_existing(tmp_path):
    frames = tmp_path / "frames"
    frames.mkdir()
    (frames / "clip9_frame_00000.jpg").write_bytes(b"x")
    with patch.object(clip_utils, "TEMP_DIR", tmp_path), \
         patch.object(clip_utils, "cv2") as cv2:
        out = clip_utils.extract_frames(str(tmp_path / "clip9.mp4"))
    assert len(out) == 1
    cv2.VideoCapture.assert_not_called()


def test_extract_frames_raises_when_video_unopenable(tmp_path):
    cap = MagicMock()
    cap.isOpened.return_value = False
    with patch.object(clip_utils, "TEMP_DIR", tmp_path), \
         patch.object(clip_utils, "cv2") as cv2:
        cv2.VideoCapture.return_value = cap
        with pytest.raises(ValueError, match="Could not open video"):
            clip_utils.extract_frames(str(tmp_path / "missing.mp4"))


def _opened_capture(cv2):
    # 30fps over 30 frames -> 1s duration (2 timestamps); 1280x720 -> sub-1080.
    cv2.CAP_PROP_FPS, cv2.CAP_PROP_FRAME_COUNT = "fps", "count"
    cv2.CAP_PROP_FRAME_WIDTH, cv2.CAP_PROP_FRAME_HEIGHT = "w", "h"
    props = {"fps": 30, "count": 30, "w": 1280, "h": 720}
    cap = MagicMock()
    cap.isOpened.return_value = True
    cap.get.side_effect = lambda prop: props[prop]
    cap.read.return_value = (True, object())
    cv2.VideoCapture.return_value = cap

    def _imwrite(path, frame):
        from pathlib import Path
        Path(path).write_bytes(b"jpegbytes")
        return True

    cv2.imwrite.side_effect = _imwrite
    return cap


def test_extract_frames_resizes_when_not_1080(tmp_path):
    with patch.object(clip_utils, "TEMP_DIR", tmp_path), \
         patch.object(clip_utils, "tqdm", MagicMock()), \
         patch.object(clip_utils, "cv2") as cv2:
        _opened_capture(cv2)
        out = clip_utils.extract_frames(
            str(tmp_path / "c3.mp4"), clip_details={"selected_quality": "720"}
        )
    assert len(out) == 2  # timestamps 0.0 and 1.0
    cv2.resize.assert_called()


def test_extract_frames_no_resize_when_1080(tmp_path):
    with patch.object(clip_utils, "TEMP_DIR", tmp_path), \
         patch.object(clip_utils, "tqdm", MagicMock()), \
         patch.object(clip_utils, "cv2") as cv2:
        _opened_capture(cv2)
        out = clip_utils.extract_frames(
            str(tmp_path / "c4.mp4"), clip_details={"selected_quality": "1080"}
        )
    assert len(out) == 2
    cv2.resize.assert_not_called()


@pytest.mark.parametrize("failed_probe", [False, True])
def test_single_frame_reuses_successful_probe_and_releases_capture(tmp_path, failed_probe):
    response = MagicMock(status_code=206)
    response.iter_content.return_value = [b"video"]
    with (
        patch.object(clip_utils, "TEMP_DIR", tmp_path),
        patch.object(clip_utils, "cv2") as cv2,
        patch.object(clip_utils.requests, "get", return_value=response) as get,
    ):
        cap = _opened_capture(cv2)
        if failed_probe:
            failed = MagicMock()
            failed.isOpened.return_value = True
            failed.read.return_value = (False, None)
            cv2.VideoCapture.side_effect = [failed, cap]
        result = clip_utils.download_single_frame({"id": "first", "download_url": "http://x"})
        assert result.endswith("first.jpg")
        assert get.call_count == cv2.VideoCapture.call_count == 1 + int(failed_probe)
        if failed_probe:
            failed.release.assert_called_once()
        cap.read.assert_called_once()
        cap.set.assert_not_called()
        cap.release.assert_called_once()
        assert cv2.resize.call_args.args[0] is cap.read.return_value[1]
