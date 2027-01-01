"""Characterization tests for api_server: pure helpers, the queue worker
dispatch, and the process_clip_request cache matrix.

These pin behavior before `process_queue_worker` (145 lines) and
`process_clip_request` (243 lines) get decomposed.
"""

import os
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from threading import Barrier, Event, Lock, Semaphore, Thread
from unittest.mock import MagicMock, patch

import pytest

import api_server


def test_concurrent_initialization_shares_refresh_and_worker_start(monkeypatch):
    monkeypatch.setattr(api_server, "app_initialized", False)
    monkeypatch.setattr(api_server, "heroes_data", None)
    callers = Barrier(4)
    entered = Event()
    resume = Event()

    def refresh(*, refresh):
        assert refresh
        entered.set()
        assert resume.wait(timeout=5)
        return [{"id": 1}]

    def initialize():
        callers.wait(timeout=5)
        return api_server.initialize_app()

    with (
        patch.object(api_server, "get_hero_data", side_effect=refresh) as fetch,
        patch.object(api_server, "load_heroes_data", return_value=[{"id": 1}]) as load,
        patch("src.db_migration.run_migrations", return_value=True) as migrate,
        patch.object(api_server, "db_client") as database,
        patch.object(api_server, "start_worker_thread") as start,
        ThreadPoolExecutor(max_workers=4) as pool,
    ):
        results = [pool.submit(initialize) for _ in range(4)]
        assert entered.wait(timeout=5)
        resume.set()
        assert all(result.result(timeout=5) for result in results)
    fetch.assert_called_once_with(refresh=True)
    load.assert_called_once_with()
    migrate.assert_called_once_with()
    database.initialize.assert_called_once_with()
    start.assert_called_once_with()


def test_concurrent_worker_recovery_only_replaces_stopped_threads(monkeypatch):
    monkeypatch.setenv("RUN_LOCALLY", "false")
    monkeypatch.setattr(api_server, "NUM_WORKER_THREADS", 3)
    monkeypatch.setattr(api_server, "worker_running", True)
    first, stopped, last = MagicMock(), MagicMock(), MagicMock()
    first.is_alive.return_value = last.is_alive.return_value = True
    stopped.is_alive.return_value = False
    monkeypatch.setattr(api_server, "worker_threads", [first, stopped, last])

    callers = Barrier(4)

    def recover():
        callers.wait(timeout=5)
        api_server.start_worker_thread()

    # Only stub the thread factory in api_server. The executor uses real threads.
    with patch.object(api_server, "threading") as threads, ThreadPoolExecutor(max_workers=4) as pool:
        replacement = threads.Thread.return_value
        replacement.is_alive.return_value = True
        results = [pool.submit(recover) for _ in range(4)]
        for result in results:
            result.result(timeout=5)
        threads.Thread.assert_called_once_with(
            target=api_server.process_queue_worker, daemon=True, name="Worker-2"
        )
        replacement.start.assert_called_once_with()
        assert api_server.worker_threads == [first, replacement, last]
        assert api_server.worker_running


class _StopLoop(Exception):
    """Sentinel used to break process_queue_worker's `while True` after one pass."""


@pytest.mark.parametrize(
    "value, default, expected",
    [
        ("1", False, True),
        ("TRUE", False, True),
        ("yes", False, True),
        ("on", False, True),
        ("0", True, False),
        ("False", True, False),
        ("no", True, False),
        ("off", True, False),
        (None, True, True),
        (None, False, False),
        ("unknown", False, False),
        ("unknown", True, True),
    ],
)
def test_parse_bool_param(value, default, expected):
    assert api_server.parse_bool_param(value, default) is expected


@pytest.mark.parametrize(
    "url, expected",
    [
        ("https://clips.twitch.tv/AbcDef123", "AbcDef123"),
        ("https://www.twitch.tv/streamer/clip/Funny-Clip-Name", "Funny-Clip-Name"),
        ("https://example.com/x?clip=My-Clip-99", "My-Clip-99"),
        # pattern 1 stops at the first non-alnum (hyphen not allowed there)
        ("https://clips.twitch.tv/Foo-Bar", "Foo"),
        # no pattern matches -> last path segment fallback
        ("https://example.com/some/path/segment", "segment"),
    ],
)
def test_extract_clip_id(url, expected):
    assert api_server.extract_clip_id(url) == expected


@pytest.mark.parametrize(
    "url",
    [
        "https://example.com",       # bare domain, no path
        "https://example.com/",      # trailing slash only
        "https://clips.twitch.tv/?x=1",  # query only, no clip slug
    ],
)
def test_extract_clip_id_junk_urls_return_none(url):
    # BUG TARGET #4: for URLs with no usable clip slug, extract_clip_id falls
    # through to the last path segment and returns "" (empty string) instead of
    # None. An empty clip_id then becomes a cache key / queue-dedup key downstream
    # and can collide across unrelated requests. Correct behavior: return None.
    assert api_server.extract_clip_id(url) is None


def test_reset_stuck_counts_both_started_and_null_started():
    db = MagicMock()
    cursor = MagicMock()
    db._get_connection.return_value.cursor.return_value = cursor
    # one row with started_at, two rows with NULL started_at -> total 3
    cursor.fetchall.side_effect = [[("r1",)], [("r2",), ("r3",)]]
    with patch.object(api_server, "db_client", db):
        total = api_server.reset_stuck_processing_requests(timeout_minutes=2)
    assert total == 3
    assert cursor.execute.call_count == 2
    db._get_connection.return_value.commit.assert_called_once()


def test_reset_stuck_returns_zero_on_db_error():
    db = MagicMock()
    db._get_connection.return_value.cursor.return_value.execute.side_effect = RuntimeError("boom")
    with patch.object(api_server, "db_client", db):
        assert api_server.reset_stuck_processing_requests() == 0


def test_process_stream_request_direct_returns_result():
    # conftest sets RUN_LOCALLY=true, which forces add_to_queue=False (direct path).
    stream_result = {"players": [{"player_name": "x"}]}
    with patch.object(api_server, "process_stream_username", return_value=stream_result) as psu:
        result = api_server.process_stream_request(
            "streamer", num_frames=3, include_image=False, from_worker=True
        )
    psu.assert_called_once()
    assert result["players"] == [{"player_name": "x"}]
    assert "processing_time" in result


def test_process_stream_request_direct_handles_no_result():
    with patch.object(api_server, "process_stream_username", return_value=None):
        result = api_server.process_stream_request(
            "streamer", include_image=False, from_worker=True
        )
    assert "error" in result


def test_process_stream_request_new_insert_starts_worker(monkeypatch):
    # A fresh enqueue (no 'deduplicated' flag) must start the worker and report
    # it as newly queued -- NOT as "already in the queue".
    monkeypatch.setenv("RUN_LOCALLY", "false")
    db = MagicMock()
    db.add_to_queue.return_value = ("rid", {"status": "pending", "position": 2, "estimated_wait_seconds": 30})
    with patch.object(api_server, "db_client", db), \
         patch.object(api_server, "start_worker_thread") as start_worker:
        result = api_server.process_stream_request("streamer", add_to_queue=True)
    assert result["queued"] is True
    assert result["request_id"] == "rid"
    assert result["position"] == 2
    assert "already in the processing queue" not in result.get("message", "")
    start_worker.assert_called_once()


def test_process_stream_request_dedup_hit_does_not_start_worker(monkeypatch):
    monkeypatch.setenv("RUN_LOCALLY", "false")
    db = MagicMock()
    db.add_to_queue.return_value = (
        "existing", {"status": "pending", "position": 5, "deduplicated": True},
    )
    with patch.object(api_server, "db_client", db), \
         patch.object(api_server, "start_worker_thread") as start_worker:
        result = api_server.process_stream_request("streamer", add_to_queue=True)
    assert result["request_id"] == "existing"
    assert result["message"] == "This stream is already in the processing queue"
    start_worker.assert_not_called()


def test_process_clip_request_dedup_hit_reports_already_queued(monkeypatch):
    monkeypatch.setenv("RUN_LOCALLY", "false")
    db = MagicMock()
    db.get_clip_result.return_value = None
    db.check_for_match_processing.return_value = {"found": False}
    db.add_to_queue.return_value = (
        "existing", {"status": "processing", "position": 1, "deduplicated": True},
    )
    with patch.object(api_server, "db_client", db), \
         patch.object(api_server, "start_worker_thread") as start_worker:
        result = api_server.process_clip_request(
            clip_url="u", clip_id="abc", add_to_queue=True,
        )
    assert result["message"] == "This clip is currently being processed"
    start_worker.assert_not_called()


def test_get_image_url_builds_url_from_request_host(tmp_path):
    fake_request = MagicMock()
    fake_request.host_url = "http://vision.local/"
    with patch.object(api_server, "IMAGE_DIR", tmp_path), \
         patch.object(api_server, "request", fake_request), \
         patch("shutil.copy2") as copy2:
        image_url, saved = api_server.get_image_url("/frames/best.jpg", "clip42")
    copy2.assert_called_once()
    assert image_url == "http://vision.local/images/clip42.jpg"
    assert saved == image_url


def test_get_image_url_returns_none_on_copy_failure(tmp_path):
    with patch.object(api_server, "IMAGE_DIR", tmp_path), \
         patch("shutil.copy2", side_effect=OSError("disk full")):
        assert api_server.get_image_url("/frames/best.jpg", "clip42") == (None, None)


def _run_worker_once(db, first_request):
    """Drive process_queue_worker through exactly one request then stop."""
    db.get_next_pending_request.side_effect = [first_request, _StopLoop()]
    with patch.object(api_server, "db_client", db), \
         patch.object(api_server.time, "sleep"):
        # _StopLoop propagates to the worker's broad except and ends the loop.
        api_server.process_queue_worker()


def test_worker_clip_branch_saves_result_without_frame_image_url():
    db = MagicMock()
    clip_request = {
        "request_id": "req1",
        "request_type": "clip",
        "clip_url": "https://clips.twitch.tv/abc",
        "clip_id": "abc",
        "debug": False,
        "force": False,
        "include_image": True,
    }
    worker_result = {"players": [{"player_name": "x"}], "frame_image_url": "http://img/x.jpg"}

    with patch.object(api_server, "process_clip_request", return_value=worker_result) as pcr:
        _run_worker_once(db, clip_request)

    # routed to clip processing as a worker call
    assert pcr.call_count == 1
    assert pcr.call_args.kwargs["from_worker"] is True
    assert pcr.call_args.kwargs["add_to_queue"] is False

    # frame_image_url stripped before persisting
    db.save_clip_result.assert_called_once()
    saved_result = db.save_clip_result.call_args[0][2]
    assert "frame_image_url" not in saved_result

    # status transitions: processing -> completed
    statuses = [c.args[1] for c in db.update_queue_status.call_args_list]
    assert statuses == ["processing", "completed"]


def test_worker_stream_branch_does_not_call_save_clip_result():
    db = MagicMock()
    stream_request = {
        "request_id": "req2",
        "request_type": "stream",
        "stream_username": "streamer",
        "num_frames": 3,
        "debug": False,
        "include_image": True,
    }
    worker_result = {"players": [{"player_name": "x"}]}

    with patch.object(api_server, "process_stream_request", return_value=worker_result) as psr:
        _run_worker_once(db, stream_request)

    assert psr.call_count == 1
    assert psr.call_args.kwargs["from_worker"] is True
    db.save_clip_result.assert_not_called()
    statuses = [c.args[1] for c in db.update_queue_status.call_args_list]
    assert statuses == ["processing", "completed"]


def test_worker_clip_in_game_branch_calls_process_with_in_game_true():
    db = MagicMock()
    request = {
        "request_id": "rig1",
        "request_type": "clip_in_game",
        "clip_url": "https://clips.twitch.tv/abc",
        "clip_id": "abc",
        "debug": False,
        "force": False,
        "include_image": True,
        "match_id": "999",
    }
    worker_result = {"players": [{"player_name": "x"}]}
    with patch.object(api_server, "process_clip_request", return_value=worker_result) as pcr:
        _run_worker_once(db, request)

    assert pcr.call_count == 1
    assert pcr.call_args.kwargs["in_game"] is True
    assert pcr.call_args.kwargs["from_worker"] is True


def test_worker_clip_in_game_not_skipped_by_completed_match():
    # A completed match short-circuits a normal 'clip' request, but an in-game
    # request must always process (it's a fresh, higher-confidence detection).
    db = MagicMock()
    db.check_for_match_processing.return_value = {
        "found": True, "status": "completed", "clip_id": "old",
    }
    db.get_clip_result.return_value = {"players": [{"player_name": "cached"}]}
    request = {
        "request_id": "rig2",
        "request_type": "clip_in_game",
        "clip_url": "https://clips.twitch.tv/abc",
        "clip_id": "abc",
        "debug": False,
        "force": False,
        "include_image": True,
        "match_id": "999",
    }
    with patch.object(api_server, "process_clip_request",
                      return_value={"players": [{"player_name": "fresh"}]}) as pcr:
        _run_worker_once(db, request)

    # Must NOT short-circuit on the completed match -> processing actually ran.
    pcr.assert_called_once()
    assert pcr.call_args.kwargs["in_game"] is True
    # The completed-match dedup branch is skipped for in-game, so the existing
    # result is never fetched.
    db.check_for_match_processing.assert_not_called()


def test_worker_normal_clip_is_skipped_by_completed_match():
    # Contrast case: a plain 'clip' request with a completed match short-circuits
    # WITHOUT calling process_clip_request.
    db = MagicMock()
    db.check_for_match_processing.return_value = {
        "found": True, "status": "completed", "clip_id": "old",
    }
    db.get_clip_result.return_value = {"players": [{"player_name": "cached"}]}
    request = {
        "request_id": "rc1",
        "request_type": "clip",
        "clip_url": "https://clips.twitch.tv/abc",
        "clip_id": "abc",
        "debug": False,
        "force": False,
        "include_image": True,
        "match_id": "999",
    }
    with patch.object(api_server, "process_clip_request") as pcr:
        _run_worker_once(db, request)

    pcr.assert_not_called()
    statuses = [c.args[1] for c in db.update_queue_status.call_args_list]
    assert statuses[-1] == "completed"


def test_worker_clip_not_found_is_requeued_not_failed():
    # When Twitch GQL says "Clip not found or inaccessible" the clip is usually
    # just lagging behind Helix readiness. The worker must re-queue (transient)
    # rather than terminally fail; otherwise we permanently drop the only clip
    # we'll get for that match phase.
    db = MagicMock()
    db.requeue_for_retry.return_value = True
    request = {
        "request_id": "req_transient",
        "request_type": "clip",
        "clip_url": "https://clips.twitch.tv/abc",
        "clip_id": "abc",
        "debug": False,
        "force": False,
        "include_image": True,
        "match_id": "m1",
    }
    transient = ValueError("Clip not found or inaccessible: abc")
    with patch.object(api_server, "process_clip_request", side_effect=transient):
        _run_worker_once(db, request)

    db.requeue_for_retry.assert_called_once_with("req_transient")
    # Must NOT mark failed — only the initial 'processing' transition is allowed.
    statuses = [c.args[1] for c in db.update_queue_status.call_args_list]
    assert statuses == ["processing"]


def test_worker_all_renditions_404_is_requeued_not_failed():
    # All renditions 404 means Helix reported the clip ready (duration > 0, from
    # capture metadata) before CloudFront had the files — the clip was simply
    # submitted while Twitch was still transcoding. Same transient class as
    # "Clip not found or inaccessible": re-queue, never permanently drop.
    db = MagicMock()
    db.requeue_for_retry.return_value = True
    request = {
        "request_id": "req_renditions_404",
        "request_type": "clip",
        "clip_url": "https://clips.twitch.tv/abc",
        "clip_id": "abc",
        "debug": False,
        "force": False,
        "include_image": True,
        "match_id": "m1",
    }
    transient = ValueError(
        "Clip renditions not yet available (all candidates returned 404); "
        "clip is likely still transcoding"
    )
    with patch.object(api_server, "process_clip_request", side_effect=transient):
        _run_worker_once(db, request)

    db.requeue_for_retry.assert_called_once_with("req_renditions_404")
    # Must NOT mark failed — only the initial 'processing' transition is allowed.
    statuses = [c.args[1] for c in db.update_queue_status.call_args_list]
    assert statuses == ["processing"]


def test_worker_clip_not_found_falls_back_to_failed_when_budget_exhausted():
    # Once requeue_for_retry returns False (retry_count >= cap), the worker must
    # fall through to the normal failed path so the row doesn't sit pending forever.
    # Reason='transient' here is harmless: retry_count is already at the cap so
    # the sweep's retry_count<6 filter excludes it.
    db = MagicMock()
    db.requeue_for_retry.return_value = False
    request = {
        "request_id": "req_exhausted",
        "request_type": "clip",
        "clip_url": "https://clips.twitch.tv/abc",
        "clip_id": "abc",
        "debug": False,
        "force": False,
        "include_image": True,
        "match_id": "m1",
    }
    with patch.object(api_server, "process_clip_request",
                      side_effect=ValueError("Clip not found or inaccessible: abc")):
        _run_worker_once(db, request)

    statuses = [c.args[1] for c in db.update_queue_status.call_args_list]
    assert statuses == ["processing", "failed"]
    failed_call = db.update_queue_status.call_args_list[-1]
    assert failed_call.kwargs.get("failure_reason") == "transient"


def test_replay_failed_clips_once_requeues_each_eligible_row():
    db = MagicMock()
    db.fetch_recent_failed_clips.return_value = [
        {"request_id": "r1", "clip_id": "c1", "match_id": "m1", "request_type": "clip", "retry_count": 1},
        {"request_id": "r2", "clip_id": "c2", "match_id": "m2", "request_type": "clip_in_game", "retry_count": 0},
    ]
    db.requeue_for_retry.return_value = True
    with patch.object(api_server, "db_client", db):
        requeued = api_server.replay_failed_clips_once()
    assert requeued == 2
    # delay_seconds=0 because the sweep cadence already throttles us.
    assert db.requeue_for_retry.call_args_list == [
        (("r1",), {"delay_seconds": 0}),
        (("r2",), {"delay_seconds": 0}),
    ]


def test_replay_failed_clips_once_returns_zero_when_nothing_requeued():
    # Cap-exhausted rows: requeue_for_retry returns False; sweep reports 0.
    db = MagicMock()
    db.fetch_recent_failed_clips.return_value = [
        {"request_id": "r1", "clip_id": "c1", "match_id": "m1", "request_type": "clip", "retry_count": 3},
    ]
    db.requeue_for_retry.return_value = False
    with patch.object(api_server, "db_client", db):
        assert api_server.replay_failed_clips_once() == 0


def test_replay_failed_clips_once_swallows_fetch_errors():
    # A transient DB error must not crash the sweep thread.
    db = MagicMock()
    db.fetch_recent_failed_clips.side_effect = RuntimeError("conn dropped")
    with patch.object(api_server, "db_client", db):
        assert api_server.replay_failed_clips_once() == 0


def test_worker_other_error_does_not_requeue():
    # Non-transient errors (e.g. download/decode crashes) must not exhaust the
    # retry budget — they should fail immediately, AND be tagged 'permanent'
    # so the replay sweep doesn't pick them up either.
    db = MagicMock()
    request = {
        "request_id": "req_real_fail",
        "request_type": "clip",
        "clip_url": "https://clips.twitch.tv/abc",
        "clip_id": "abc",
        "debug": False,
        "force": False,
        "include_image": True,
    }
    with patch.object(api_server, "process_clip_request",
                      side_effect=RuntimeError("ffmpeg decode crashed")):
        _run_worker_once(db, request)

    db.requeue_for_retry.assert_not_called()
    statuses = [c.args[1] for c in db.update_queue_status.call_args_list]
    assert statuses == ["processing", "failed"]
    failed_call = db.update_queue_status.call_args_list[-1]
    assert failed_call.kwargs.get("failure_reason") == "permanent"


def test_process_clip_request_in_game_enqueues_as_clip_in_game(monkeypatch):
    # in_game=True + add_to_queue must enqueue with request_type='clip_in_game'.
    monkeypatch.setenv("RUN_LOCALLY", "false")
    db = MagicMock()
    db.get_clip_result.return_value = None
    db.add_to_queue.return_value = (
        "rid", {"status": "pending", "position": 1},
    )
    with patch.object(api_server, "db_client", db), \
         patch.object(api_server, "start_worker_thread"):
        api_server.process_clip_request(
            clip_url="u", clip_id="abc", add_to_queue=True, in_game=True,
        )
    assert db.add_to_queue.call_args.kwargs["request_type"] == "clip_in_game"


def test_process_clip_request_in_game_skips_completed_match_cache(monkeypatch):
    # in_game=True must not reuse a completed non-draft match result.
    monkeypatch.setenv("RUN_LOCALLY", "false")
    db = MagicMock()
    db.get_clip_result.return_value = None
    db.add_to_queue.return_value = ("rid", {"status": "pending", "position": 1})
    with patch.object(api_server, "db_client", db), \
         patch.object(api_server, "start_worker_thread"):
        api_server.process_clip_request(
            clip_url="u", clip_id="abc", match_id="m1",
            add_to_queue=True, in_game=True,
        )
    # The completed-match reuse branch is gated on `not in_game`, so it's skipped.
    db.check_for_match_processing.assert_not_called()
    db.add_to_queue.assert_called_once()


def test_worker_completes_draft_with_names_and_no_heroes():
    db = MagicMock()
    request = {
        "request_id": "req_draft", "request_type": "clip", "only_draft": True,
        "clip_id": "abc", "clip_url": "https://clips.twitch.tv/abc",
        "debug": False, "force": False, "include_image": False,
    }
    draft = {"is_draft": True, "draft_player_order": [None, "Player"]}
    with patch.object(api_server, "process_clip_request", return_value=draft):
        _run_worker_once(db, request)

    db.update_queue_status.assert_called_with("req_draft", "completed", result_id="abc")
    db.save_clip_result.assert_called_once()


def test_worker_marks_failed_when_no_players_detected():
    db = MagicMock()
    clip_request = {
        "request_id": "req3",
        "request_type": "clip",
        "clip_url": "https://clips.twitch.tv/abc",
        "clip_id": "abc",
        "debug": False,
        "force": False,
        "include_image": True,
    }
    with patch.object(api_server, "process_clip_request", return_value={"players": []}):
        _run_worker_once(db, clip_request)

    statuses = [c.args[1] for c in db.update_queue_status.call_args_list]
    assert statuses == ["processing", "failed"]
    db.save_clip_result.assert_not_called()


# --------------------------------------------------------------------------- #
# process_clip_request cache matrix (force=False)
# --------------------------------------------------------------------------- #
def test_clip_request_returns_existing_draft_for_match():
    db = MagicMock()
    db.get_latest_draft_for_match.return_value = {"is_draft": True, "clip_id": "old", "draft_player_order": ["Player"]}
    with patch.object(api_server, "db_client", db):
        result = api_server.process_clip_request(
            clip_url="u", clip_id="abc", match_id="m1", only_draft=True,
            add_to_queue=False, from_worker=True,
        )
    assert result["match_id"] == "m1"
    db.get_clip_result.assert_not_called()


def test_clip_request_reuses_completed_match_result():
    db = MagicMock()
    db.check_for_match_processing.return_value = {"found": True, "status": "completed", "clip_id": "old"}
    db.get_clip_result.return_value = {"players": [{"player_name": "x"}]}
    with patch.object(api_server, "db_client", db):
        result = api_server.process_clip_request(
            clip_url="u", clip_id="abc", match_id="m1", only_draft=False,
            add_to_queue=False, from_worker=True,
        )
    assert result["match_id"] == "m1"
    assert result["clip_id"] == "old"


def test_clip_request_returns_cached_draft_when_only_draft():
    db = MagicMock()
    db.get_clip_result.return_value = {"is_draft": True, "draft_player_order": ["Player"], "saved_image_path": None}
    with patch.object(api_server, "db_client", db):
        result = api_server.process_clip_request(
            clip_url="u", clip_id="abc", only_draft=True,
            add_to_queue=False, from_worker=True,
        )
    assert result["is_draft"] is True


def test_clip_request_returns_filtered_cache_for_non_draft():
    db = MagicMock()
    db.get_clip_result.return_value = {
        "is_draft": False,
        "players": [{"player_name": "x"}],
        "heroes": [{"name": "h"}],
        "saved_image_path": "/img/x.jpg",
        "extra": "should-be-dropped",
    }
    with patch.object(api_server, "db_client", db):
        result = api_server.process_clip_request(
            clip_url="u", clip_id="abc", only_draft=False,
            add_to_queue=False, from_worker=True,
        )
    assert set(result.keys()) == {"saved_image_path", "players", "heroes"}
    assert "extra" not in result


def test_clip_request_force_skips_cache_and_processes():
    db = MagicMock()
    with patch.object(api_server, "db_client", db), \
         patch.object(api_server, "process_clip_url", return_value={"players": [{"player_name": "x"}]}) as pcu:
        result = api_server.process_clip_request(
            clip_url="u", clip_id="abc", force=True,
            add_to_queue=False, from_worker=True, include_image=False,
        )
    db.get_clip_result.assert_not_called()
    pcu.assert_called_once()
    assert result["players"] == [{"player_name": "x"}]


# --------------------------------------------------------------------------- #
# cleanup_old_temp_files
# --------------------------------------------------------------------------- #
def test_cleanup_old_temp_files_removes_only_stale_files(tmp_path):
    frames_dir = tmp_path / "frames"
    frames_dir.mkdir()
    old_mp4 = tmp_path / "old.mp4"
    new_mp4 = tmp_path / "new.mp4"
    old_jpg = frames_dir / "old_frame_00000.jpg"
    new_jpg = frames_dir / "new_frame_00000.jpg"
    for f in (old_mp4, new_mp4, old_jpg, new_jpg):
        f.write_bytes(b"x")

    stale = time.time() - 10_000
    os.utime(old_mp4, (stale, stale))
    os.utime(old_jpg, (stale, stale))

    with patch.object(api_server, "TEMP_DIR", tmp_path), \
         patch.object(api_server, "IMAGE_DIR", frames_dir), \
         patch.object(api_server, "TEMP_FILE_TTL_S", 3600):
        removed = api_server.cleanup_old_temp_files()

    assert removed == 2
    assert not old_mp4.exists()
    assert not old_jpg.exists()
    assert new_mp4.exists()
    assert new_jpg.exists()


def test_cleanup_old_temp_files_empty_dirs_remove_nothing(tmp_path):
    frames_dir = tmp_path / "frames"
    frames_dir.mkdir()
    with patch.object(api_server, "TEMP_DIR", tmp_path), \
         patch.object(api_server, "IMAGE_DIR", frames_dir):
        assert api_server.cleanup_old_temp_files() == 0


def test_cleanup_old_temp_files_survives_file_removed_mid_pass(tmp_path):
    # A file can vanish between glob() and unlink() (e.g. a concurrent request
    # re-processing the same clip); the sweep must not crash on that race.
    frames_dir = tmp_path / "frames"
    frames_dir.mkdir()
    old_mp4 = tmp_path / "old.mp4"
    old_mp4.write_bytes(b"x")
    stale = time.time() - 10_000
    os.utime(old_mp4, (stale, stale))

    with patch.object(api_server, "TEMP_DIR", tmp_path), \
         patch.object(api_server, "IMAGE_DIR", frames_dir), \
         patch.object(api_server, "TEMP_FILE_TTL_S", 3600), \
         patch("pathlib.Path.unlink", side_effect=FileNotFoundError):
        assert api_server.cleanup_old_temp_files() == 0


class _FakeQueue:
    """In-memory queue. An empty check is recorded so a test can await an idle worker."""

    def __init__(self):
        self.lock = Lock()
        self.pending = []
        self.stopping = False
        self.empty_checks = Semaphore(0)
        self.picked = Semaphore(0)
        self.before_empty_return = None

    def get_next_pending_request(self):
        with self.lock:
            if self.stopping:
                raise _StopLoop()
            if self.pending:
                self.picked.release()
                return self.pending.pop(0)
        if self.before_empty_return:
            hook, self.before_empty_return = self.before_empty_return, None
            hook()
        self.empty_checks.release()
        return None

    def add_to_queue(self, **fields):
        with self.lock:
            request_id = f"req{len(self.pending)}"
            self.pending.append({"request_id": request_id, "request_type": "unknown"})
        return request_id, {}

    def update_queue_status(self, *args, **kwargs):
        pass


@contextmanager
def _idle_workers(monkeypatch, queue, count):
    monkeypatch.delenv("RUN_LOCALLY", raising=False)
    monkeypatch.setattr(api_server, "db_client", queue)
    monkeypatch.setattr(api_server, "_queue_wakeups", Semaphore(0))
    monkeypatch.setattr(api_server, "start_worker_thread", lambda: None)
    monkeypatch.setattr(api_server, "_build_queue_response", lambda *args: {})
    workers = [Thread(target=api_server.process_queue_worker, daemon=True) for _ in range(count)]
    for worker in workers:
        worker.start()
    try:
        for _ in workers:
            assert queue.empty_checks.acquire(timeout=3)
        yield
    finally:
        queue.stopping = True
        api_server._queue_wakeups.release(count)
        for worker in workers:
            worker.join(timeout=3)
        assert not any(worker.is_alive() for worker in workers)


# An idle worker first waits five seconds, so a pickup within two proves the wake-up.
def test_enqueue_wakes_one_idle_worker_per_request(monkeypatch):
    queue = _FakeQueue()
    with _idle_workers(monkeypatch, queue, 2):
        api_server.process_stream_request("one")
        api_server.process_stream_request("two")
        assert queue.picked.acquire(timeout=2)
        assert queue.picked.acquire(timeout=2)


def test_enqueue_between_the_empty_check_and_the_wait_is_not_missed(monkeypatch):
    queue = _FakeQueue()
    queue.before_empty_return = lambda: api_server.process_stream_request("late")
    with _idle_workers(monkeypatch, queue, 1):
        assert queue.picked.acquire(timeout=2)


def test_worker_without_a_wakeup_still_polls_with_backoff(monkeypatch):
    waits = []

    class Wakeups:
        def acquire(self, timeout):
            waits.append(timeout)
            return False

    queue = MagicMock()
    queue.get_next_pending_request.side_effect = [None] * 13 + [_StopLoop()]
    monkeypatch.setattr(api_server, "db_client", queue)
    monkeypatch.setattr(api_server, "_queue_wakeups", Wakeups())
    api_server.process_queue_worker()
    assert waits == [5, 10, 15, 20, 25, 30, 35, 40, 45, 50, 55, 60, 60]


def test_leftover_wakeups_do_not_lengthen_the_backoff(monkeypatch):
    waits = []

    class Wakeups:
        def acquire(self, timeout):
            waits.append(timeout)
            return len(waits) <= 3

    queue = MagicMock()
    queue.get_next_pending_request.side_effect = [None] * 5 + [_StopLoop()]
    monkeypatch.setattr(api_server, "db_client", queue)
    monkeypatch.setattr(api_server, "_queue_wakeups", Wakeups())
    api_server.process_queue_worker()
    assert waits == [5, 5, 5, 5, 10]


@pytest.mark.parametrize(("deduplicated", "wakeups"), [(False, 1), (True, 0)])
def test_only_a_new_clip_request_wakes_a_worker(monkeypatch, deduplicated, wakeups):
    monkeypatch.delenv("RUN_LOCALLY", raising=False)
    queue = MagicMock()
    queue.get_clip_result.return_value = None
    queue.check_for_match_processing.return_value = None
    queue.add_to_queue.return_value = ("req1", {"deduplicated": deduplicated})
    signal = MagicMock()
    monkeypatch.setattr(api_server, "db_client", queue)
    monkeypatch.setattr(api_server, "_queue_wakeups", signal)
    monkeypatch.setattr(api_server, "start_worker_thread", lambda: None)
    monkeypatch.setattr(api_server, "_build_queue_response", lambda *args: {})
    api_server.process_clip_request("https://clips.twitch.tv/abc", "abc")
    queue.add_to_queue.assert_called_once()
    assert signal.release.call_count == wakeups
