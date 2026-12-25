"""Tests for Dota hero roster refresh behavior (ported to pytest)."""

import json
import logging
import tempfile
import threading
import time
from pathlib import Path
from unittest.mock import MagicMock, patch

import pytest
import requests
from urllib3.exceptions import ProtocolError

import dota_heroes


class FakeImageResponse:
    def raise_for_status(self):
        return None

    content = b"fake-image-bytes"


class FakeProbeResponse:
    """Mimics a streamed HEAD/GET probe response for variant discovery."""

    def __init__(self, status_code=200, content_type="image/png"):
        self.status_code = status_code
        self.headers = {"Content-Type": content_type} if content_type else {}

    def close(self):
        return None

    def raise_for_status(self):
        return None

    content = b"fake-image-bytes"


def _probe_session(existing_urls):
    """Build a mock requests.Session whose .get() returns 200 only for known urls."""
    session = MagicMock()

    def fake_get(url, **kwargs):
        if url in existing_urls:
            return FakeProbeResponse(200, "image/png")
        return FakeProbeResponse(404, "text/html")

    session.get.side_effect = fake_get
    # Usable as a context manager (`with requests.Session() as session:`).
    session.__enter__ = MagicMock(return_value=session)
    session.__exit__ = MagicMock(return_value=False)
    return session


class FakeJsonResponse:
    def __init__(self, data):
        self.data = data

    def raise_for_status(self):
        return None

    def json(self):
        return self.data


def test_parse_valve_hero_list_normalizes_new_heroes():
    heroes = dota_heroes.parse_valve_hero_list(
        {
            "result": {
                "data": {
                    "heroes": [
                        {
                            "id": 155,
                            "name": "npc_dota_hero_largo",
                            "name_loc": "Largo",
                            "name_english_loc": "Largo",
                        }
                    ]
                }
            }
        }
    )
    assert heroes[0]["id"] == 155
    assert heroes[0]["tag"] == "largo"
    assert heroes[0]["localized_name"] == "Largo"


def test_get_hero_list_uses_valve_roster_and_spectral_alticons():
    valve_response = {
        "result": {
            "data": {
                "heroes": [
                    {"id": 5, "name": "npc_dota_hero_crystal_maiden", "name_english_loc": "Crystal Maiden"},
                    {"id": 155, "name": "npc_dota_hero_largo", "name_english_loc": "Largo"},
                ]
            }
        }
    }
    odota_response = {}
    spectral_response = {
        "result": {
            "heroes": [
                {
                    "id": 5,
                    "name": "npc_dota_hero_crystal_maiden",
                    "tag": "crystal_maiden",
                    "localized_name": "Crystal Maiden",
                    "aliases": "cm",
                    "alticons": ["arcana"],
                }
            ]
        }
    }
    with patch.object(
        dota_heroes.requests,
        "get",
        side_effect=[
            FakeJsonResponse(valve_response),
            FakeJsonResponse(odota_response),
            FakeJsonResponse(spectral_response),
        ],
    ):
        heroes = dota_heroes.get_hero_list()

    crystal_maiden = next(h for h in heroes if h["id"] == 5)
    largo = next(h for h in heroes if h["id"] == 155)
    assert crystal_maiden["alticons"] == ["arcana"]
    assert crystal_maiden["aliases"] == "cm"
    assert largo["localized_name"] == "Largo"


def test_get_hero_data_refreshes_missing_remote_hero_and_missing_variants():
    with tempfile.TemporaryDirectory() as temp_dir:
        assets_dir = Path(temp_dir) / "dota_heroes"
        assets_dir.mkdir(parents=True)

        (assets_dir / "5_base.png").write_bytes(b"existing-base")
        (assets_dir / "5_persona1.png").write_bytes(b"existing-persona")
        (assets_dir / "templates_cache.npz").write_bytes(b"stale-cache")

        cached_hero_data = [
            {
                "id": 5,
                "name": "npc_dota_hero_crystal_maiden",
                "tag": "crystal_maiden",
                "localized_name": "Crystal Maiden",
                "aliases": "cm",
                "alt_name": "Rylai",
                "variants": [
                    {
                        "variant": "base",
                        "image_path": str(assets_dir / "5_base.png"),
                        "image_url": "https://old.example/crystal_maiden.png",
                    },
                    {
                        "variant": "persona1",
                        "image_path": str(assets_dir / "5_persona1.png"),
                        "image_url": "https://old.example/crystal_maiden_persona1.png",
                    },
                ],
            }
        ]
        (assets_dir / "hero_data.json").write_text(json.dumps(cached_hero_data))

        current_heroes = [
            dota_heroes.normalize_hero(
                {"id": 5, "name": "npc_dota_hero_crystal_maiden", "name_english_loc": "Crystal Maiden", "alticons": ["arcana"]}
            ),
            dota_heroes.normalize_hero(
                {"id": 155, "name": "npc_dota_hero_largo", "name_english_loc": "Largo"}
            ),
        ]

        with patch.object(dota_heroes, "ASSETS_DIR", assets_dir), \
             patch.object(dota_heroes, "download_hero_abilities", return_value={}), \
             patch.object(dota_heroes, "get_hero_list", return_value=current_heroes), \
             patch.object(dota_heroes.requests, "Session", return_value=_probe_session(set())), \
             patch.object(dota_heroes.requests.Session, "get", return_value=FakeImageResponse()):
            refreshed = dota_heroes.get_hero_data(refresh=True)

        hero_ids = {h["id"] for h in refreshed}
        assert hero_ids == {5, 155}
        assert (assets_dir / "5_arcana.png").exists()
        assert (assets_dir / "155_base.png").exists()
        assert not (assets_dir / "templates_cache.npz").exists()

        crystal_maiden = next(h for h in refreshed if h["id"] == 5)
        crystal_variants = {v["variant"] for v in crystal_maiden["variants"]}
        assert crystal_variants == {"base", "persona1", "arcana"}

        largo = next(h for h in refreshed if h["id"] == 155)
        assert largo["variants"][0]["image_url"] == dota_heroes.steam_hero_image_url("largo")


# --------------------------------------------------------------------------- #
# parse_odota_hero_list / parse_legacy_hero_list
# --------------------------------------------------------------------------- #
def test_parse_odota_hero_list_handles_dict_keyed_by_id():
    data = {
        "1": {"id": 1, "name": "npc_dota_hero_antimage", "localized_name": "Anti-Mage"},
        "2": {"id": 2, "name": "npc_dota_hero_axe", "localized_name": "Axe"},
    }
    heroes = dota_heroes.parse_odota_hero_list(data)
    by_id = {h["id"]: h for h in heroes}
    assert by_id[1]["tag"] == "antimage"
    assert by_id[1]["localized_name"] == "Anti-Mage"
    assert by_id[2]["tag"] == "axe"


def test_parse_legacy_hero_list_reads_result_heroes():
    data = {"result": {"heroes": [
        {"id": 5, "name": "npc_dota_hero_crystal_maiden", "tag": "crystal_maiden",
         "localized_name": "Crystal Maiden", "alticons": ["arcana"]},
    ]}}
    heroes = dota_heroes.parse_legacy_hero_list(data)
    assert heroes[0]["alticons"] == ["arcana"]
    assert heroes[0]["tag"] == "crystal_maiden"


# --------------------------------------------------------------------------- #
# merge_hero_metadata
# --------------------------------------------------------------------------- #
def test_merge_hero_metadata_merges_alticons_and_aliases():
    base = [dota_heroes.normalize_hero(
        {"id": 5, "name": "npc_dota_hero_crystal_maiden", "name_english_loc": "Crystal Maiden"}
    )]
    augment = [{"id": 5, "aliases": "cm", "alt_name": "Rylai", "alticons": ["arcana", "winter"]}]
    merged = dota_heroes.merge_hero_metadata(base, augment)
    assert merged[0]["aliases"] == "cm"
    assert merged[0]["alt_name"] == "Rylai"
    assert merged[0]["alticons"] == ["arcana", "winter"]  # sorted union


def test_merge_hero_metadata_keeps_base_when_no_augment_match():
    base = [dota_heroes.normalize_hero(
        {"id": 7, "name": "npc_dota_hero_earthshaker", "name_english_loc": "Earthshaker"}
    )]
    merged = dota_heroes.merge_hero_metadata(base, [])
    assert merged[0]["id"] == 7
    assert merged[0]["alticons"] == []


# --------------------------------------------------------------------------- #
# hero_roster_signature
# --------------------------------------------------------------------------- #
def test_roster_signature_changes_when_variant_path_changes():
    hero = {"id": 5, "name": "npc_dota_hero_crystal_maiden", "tag": "crystal_maiden",
            "localized_name": "Crystal Maiden",
            "variants": [{"variant": "base", "image_path": "/a/5_base.png"}]}
    sig_a = dota_heroes.hero_roster_signature([hero])
    hero2 = dict(hero)
    hero2["variants"] = [{"variant": "base", "image_path": "/b/5_base.png"}]
    sig_b = dota_heroes.hero_roster_signature([hero2])
    assert sig_a == dota_heroes.hero_roster_signature([hero])  # deterministic
    assert sig_a != sig_b


# --------------------------------------------------------------------------- #
# all_variant_images_exist / get_missing_expected_variants
# --------------------------------------------------------------------------- #
def test_all_variant_images_exist_true_then_false(tmp_path):
    img = tmp_path / "5_base.png"
    img.write_bytes(b"x")
    hero = {"id": 5, "localized_name": "Crystal Maiden",
            "variants": [{"variant": "base", "image_path": str(img)}]}
    assert dota_heroes.all_variant_images_exist([hero]) is True

    hero_missing = {"id": 6, "localized_name": "Axe",
                    "variants": [{"variant": "base", "image_path": str(tmp_path / "6_base.png")}]}
    assert dota_heroes.all_variant_images_exist([hero_missing]) is False


def test_get_missing_expected_variants_detects_new_alticon():
    cached = [{"id": 5, "variants": [{"variant": "base"}]}]
    heroes = [{"id": 5, "localized_name": "Crystal Maiden", "alticons": ["arcana"]}]
    missing = dota_heroes.get_missing_expected_variants(cached, heroes)
    assert (5, "Crystal Maiden", "arcana") in missing
    assert all(m[2] != "base" for m in missing)  # base already cached


def test_get_missing_expected_variants_skips_unknown_hero():
    cached = []  # nothing cached
    heroes = [{"id": 99, "localized_name": "New", "alticons": ["x"]}]
    # hero not in cache -> skipped (handled by full download path, not "missing")
    assert dota_heroes.get_missing_expected_variants(cached, heroes) == []


# --------------------------------------------------------------------------- #
# spectral_variant_exists / discover_spectral_variants
# --------------------------------------------------------------------------- #
def test_spectral_variant_exists_true_for_image_200():
    session = _probe_session({dota_heroes.legacy_hero_image_url("wisp", "alt")})
    assert dota_heroes.spectral_variant_exists(session, "wisp", "alt") is True


def test_spectral_variant_exists_false_for_404():
    session = _probe_session(set())  # nothing exists
    assert dota_heroes.spectral_variant_exists(session, "wisp", "alt") is False


def test_spectral_variant_exists_false_for_non_image_200():
    session = MagicMock()
    session.get.return_value = FakeProbeResponse(200, "text/html")
    assert dota_heroes.spectral_variant_exists(session, "wisp", "alt") is False


def test_spectral_variant_exists_swallows_probe_exception():
    session = MagicMock()
    session.get.side_effect = RuntimeError("network down")
    # A probe failure must be swallowed and treated as "does not exist".
    assert dota_heroes.spectral_variant_exists(session, "wisp", "alt") is False


def test_discover_spectral_variants_adds_existing_suffixes():
    heroes = [
        dota_heroes.normalize_hero(
            {"id": 91, "name": "npc_dota_hero_wisp", "name_english_loc": "Io"}
        ),
        dota_heroes.normalize_hero(
            {"id": 20, "name": "npc_dota_hero_vengefulspirit", "name_english_loc": "Vengeful Spirit"}
        ),
    ]
    existing = {
        dota_heroes.legacy_hero_image_url("wisp", "alt"),
        dota_heroes.legacy_hero_image_url("vengefulspirit", "alt1"),
        dota_heroes.legacy_hero_image_url("vengefulspirit", "alt2"),
        dota_heroes.legacy_hero_image_url("vengefulspirit", "alt3"),
    }
    with patch.object(dota_heroes.requests, "Session", return_value=_probe_session(existing)):
        dota_heroes.discover_spectral_variants(heroes, cached_hero_data=None)

    by_id = {h["id"]: h for h in heroes}
    assert by_id[91]["alticons"] == ["alt"]
    assert by_id[20]["alticons"] == ["alt1", "alt2", "alt3"]
    assert all(h["spectral_probed"] for h in heroes)


def test_discover_spectral_variants_skips_already_probed_heroes():
    heroes = [
        dota_heroes.normalize_hero(
            {"id": 91, "name": "npc_dota_hero_wisp", "name_english_loc": "Io"}
        ),
    ]
    cached = [{"id": 91, "spectral_probed": True}]
    session = _probe_session({dota_heroes.legacy_hero_image_url("wisp", "alt")})
    with patch.object(dota_heroes.requests, "Session", return_value=session):
        dota_heroes.discover_spectral_variants(heroes, cached_hero_data=cached)

    # Already probed -> no network probe, marker carried forward, no new alticons.
    session.get.assert_not_called()
    assert heroes[0]["alticons"] == []
    assert heroes[0]["spectral_probed"] is True


def test_discover_spectral_variants_swallows_session_failures():
    heroes = [
        dota_heroes.normalize_hero(
            {"id": 91, "name": "npc_dota_hero_wisp", "name_english_loc": "Io"}
        ),
    ]
    session = MagicMock()
    session.get.side_effect = RuntimeError("boom")
    session.__enter__ = MagicMock(return_value=session)
    session.__exit__ = MagicMock(return_value=False)
    with patch.object(dota_heroes.requests, "Session", return_value=session):
        # Per-hero probe failures must not crash discovery.
        dota_heroes.discover_spectral_variants(heroes, cached_hero_data=None)

    assert heroes[0]["alticons"] == []
    assert heroes[0]["spectral_probed"] is True


def test_get_hero_data_downloads_discovered_variant_and_persists_marker():
    with tempfile.TemporaryDirectory() as temp_dir:
        assets_dir = Path(temp_dir) / "dota_heroes"
        assets_dir.mkdir(parents=True)
        (assets_dir / "91_base.png").write_bytes(b"existing-base")

        cached_hero_data = [
            {
                "id": 91,
                "name": "npc_dota_hero_wisp",
                "tag": "wisp",
                "localized_name": "Io",
                "aliases": "",
                "alt_name": "",
                "variants": [
                    {
                        "variant": "base",
                        "image_path": str(assets_dir / "91_base.png"),
                        "image_url": "https://old.example/wisp.png",
                    },
                ],
            }
        ]
        (assets_dir / "hero_data.json").write_text(json.dumps(cached_hero_data))

        current_heroes = [
            dota_heroes.normalize_hero(
                {"id": 91, "name": "npc_dota_hero_wisp", "name_english_loc": "Io"}
            ),
        ]
        existing = {dota_heroes.legacy_hero_image_url("wisp", "alt")}

        with patch.object(dota_heroes, "ASSETS_DIR", assets_dir), \
             patch.object(dota_heroes, "download_hero_abilities", return_value={}), \
             patch.object(dota_heroes, "get_hero_list", return_value=current_heroes), \
             patch.object(dota_heroes.requests, "Session", return_value=_probe_session(existing)):
            refreshed = dota_heroes.get_hero_data(refresh=True)

        # Discovered "_alt" portrait was downloaded and recorded.
        assert (assets_dir / "91_alt.png").exists()
        io_hero = next(h for h in refreshed if h["id"] == 91)
        variants = {v["variant"] for v in io_hero["variants"]}
        assert variants == {"base", "alt"}
        assert io_hero["spectral_probed"] is True

        # Marker persisted to disk so a second pass is a no-op (no re-probe).
        on_disk = json.loads((assets_dir / "hero_data.json").read_text())
        assert on_disk[0]["spectral_probed"] is True


# --------------------------------------------------------------------------- #
# get_hero_list fallback when every remote source fails
# --------------------------------------------------------------------------- #
def test_get_hero_list_returns_empty_when_all_sources_raise():
    with patch.object(dota_heroes.requests, "get", side_effect=RuntimeError("network down")):
        assert dota_heroes.get_hero_list() == []


@pytest.fixture
def portrait_roster(tmp_path, monkeypatch):
    monkeypatch.setattr(dota_heroes, "ASSETS_DIR", tmp_path)
    return [{"id": 18, "tag": "sven", "localized_name": "Sven",
             "alticons": ["carnival"], "spectral_probed": True}]


def missing_portrait(status):
    response = requests.Response()
    response.status_code = status
    response.headers["Content-Type"] = "image/png"
    return response


def test_alternate_404_is_cached_until_retry_then_recovered(portrait_roster, tmp_path, caplog):
    # Image processing imports configure INFO logging when the suite runs together.
    caplog.set_level(logging.WARNING)
    with patch.object(dota_heroes, "get_hero_list", return_value=portrait_roster), \
         patch.object(dota_heroes, "download_hero_abilities", return_value={}), \
         patch.object(dota_heroes, "discover_spectral_variants"), \
         patch.object(dota_heroes.requests.Session, "get", side_effect=[
             FakeImageResponse(), missing_portrait(404), FakeImageResponse()
         ]) as fetch:
        data = dota_heroes.get_hero_data()
        assert [v["variant"] for v in data[0]["variants"]] == ["base"]
        assert not (tmp_path / "18_carnival.png").exists()
        assert not caplog.records

        cached = dota_heroes.get_hero_data()
        assert fetch.call_count == 2
        # Another hero can force a roster rebuild while the 404 is cached.
        dota_heroes.download_hero_images(portrait_roster, cached)
        assert fetch.call_count == 2

        retry_at = cached[0]["alternate_retry_at"]["carnival"]
        with patch.object(dota_heroes.time, "time", return_value=retry_at + 1):
            recovered = dota_heroes.get_hero_data()
        assert fetch.call_count == 3
        assert recovered[0]["alternate_retry_at"] == {}
        assert [v["variant"] for v in recovered[0]["variants"]] == ["base", "carnival"]


def test_base_404_remains_an_error(portrait_roster, caplog):
    with patch.object(dota_heroes.requests.Session, "get", return_value=missing_portrait(404)):
        assert dota_heroes.download_hero_images(portrait_roster) == []
    assert "Error downloading Sven base portrait" in caplog.text


def test_alternate_server_error_is_retryable_immediately(portrait_roster, caplog):
    with patch.object(dota_heroes.requests.Session, "get", side_effect=[
        FakeImageResponse(), missing_portrait(503), FakeImageResponse()
    ]):
        data = dota_heroes.download_hero_images(portrait_roster)
        assert data[0]["alternate_retry_at"] == {}
        assert "Error downloading Sven carnival portrait" in caplog.text
        recovered = dota_heroes.download_hero_images(portrait_roster, data)
        assert len(recovered[0]["variants"]) == 2


# --------------------------------------------------------------------------- #
# Parallel portrait downloads
# --------------------------------------------------------------------------- #
def roster(count, alticons=()):
    return [
        {"id": i, "name": f"npc_dota_hero_h{i}", "tag": f"h{i}", "localized_name": f"H{i}",
         "alticons": list(alticons), "spectral_probed": True}
        for i in range(1, count + 1)
    ]


def test_parallel_downloads_are_bounded_and_keep_roster_order(tmp_path, monkeypatch):
    monkeypatch.setattr(dota_heroes, "ASSETS_DIR", tmp_path)
    workers = dota_heroes.PORTRAIT_DOWNLOAD_MAX_WORKERS
    # Only passes if a full set of workers is downloading at the same time.
    all_busy = threading.Barrier(workers, timeout=10)
    lock = threading.Lock()
    active = peak = 0
    finished = []

    def fake_get(self, url, **kwargs):
        nonlocal active, peak
        with lock:
            active += 1
            peak = max(peak, active)
        all_busy.wait()
        number = int(url.rsplit("/h", 1)[1].removesuffix(".png"))
        time.sleep((workers - number % workers) * 0.005)
        with lock:
            active -= 1
            finished.append(number)
        return FakeImageResponse()

    with patch.object(dota_heroes.requests.Session, "get", fake_get):
        data = dota_heroes.download_hero_images(roster(workers * 2))

    expected = list(range(1, workers * 2 + 1))
    assert peak == workers
    assert finished != expected
    assert [hero["id"] for hero in data] == expected
    assert json.loads((tmp_path / "hero_data.json").read_text()) == data


def test_only_missing_portraits_are_requested_and_cache_is_kept_otherwise(tmp_path, monkeypatch):
    monkeypatch.setattr(dota_heroes, "ASSETS_DIR", tmp_path)
    heroes = roster(3)
    for hero in heroes:
        (tmp_path / f"{hero['id']}_base.png").write_bytes(b"existing")
    cache = tmp_path / "templates_cache.npz"
    cache.write_bytes(b"cache")

    with patch.object(dota_heroes.requests.Session, "get", return_value=FakeImageResponse()) as fetch:
        dota_heroes.download_hero_images(heroes)
        fetch.assert_not_called()
        assert cache.exists()

        (tmp_path / "2_base.png").unlink()
        dota_heroes.download_hero_images(heroes)
        assert [call.args[0] for call in fetch.call_args_list] == [
            dota_heroes.steam_hero_image_url("h2")
        ]
        assert not cache.exists()
    assert (tmp_path / "1_base.png").read_bytes() == b"existing"


def test_failed_base_skips_only_that_heros_variants(tmp_path, monkeypatch):
    monkeypatch.setattr(dota_heroes, "ASSETS_DIR", tmp_path)
    requested = []

    def fake_get(self, url, **kwargs):
        requested.append(url)
        if url == dota_heroes.steam_hero_image_url("h2"):
            return missing_portrait(500)
        return FakeImageResponse()

    with patch.object(dota_heroes.requests.Session, "get", fake_get):
        data = dota_heroes.download_hero_images(roster(3, ["alt"]))

    assert [hero["id"] for hero in data] == [1, 3]
    assert dota_heroes.legacy_hero_image_url("h2", "alt") not in requested


def test_rate_limit_falls_back_to_one_request_at_a_time(tmp_path, monkeypatch):
    monkeypatch.setattr(dota_heroes, "ASSETS_DIR", tmp_path)
    monkeypatch.setattr(dota_heroes, "PORTRAIT_THROTTLE_PAUSE_SECONDS", 0)
    workers = dota_heroes.PORTRAIT_DOWNLOAD_MAX_WORKERS
    with patch.object(dota_heroes.requests.Session, "get",
                      side_effect=lambda *a, **k: missing_portrait(429)) as parallel, \
         patch.object(dota_heroes.requests, "get", return_value=FakeImageResponse()) as sequential:
        data = dota_heroes.download_hero_images(roster(40))

    assert 1 <= parallel.call_count <= workers
    assert sequential.call_count == 40
    assert [hero["id"] for hero in data] == list(range(1, 41))


def test_persistent_rate_limit_is_not_retried_again(tmp_path, monkeypatch):
    monkeypatch.setattr(dota_heroes, "ASSETS_DIR", tmp_path)
    monkeypatch.setattr(dota_heroes, "PORTRAIT_THROTTLE_PAUSE_SECONDS", 0)
    limited = missing_portrait(429)
    with patch.object(dota_heroes.requests.Session, "get", return_value=limited), \
         patch.object(dota_heroes.requests, "get", return_value=limited) as sequential:
        assert dota_heroes.download_hero_images(roster(20)) == []
    assert sequential.call_count == 20
    assert not list(tmp_path.glob("*.png"))


def test_interrupted_write_leaves_no_portrait_and_is_downloaded_again(tmp_path, monkeypatch):
    monkeypatch.setattr(dota_heroes, "ASSETS_DIR", tmp_path)
    write_bytes = Path.write_bytes

    def killed_halfway(path, content):
        write_bytes(path, content[:4])
        raise KeyboardInterrupt

    with patch.object(dota_heroes.requests.Session, "get", return_value=FakeImageResponse()):
        with patch.object(Path, "write_bytes", killed_halfway), pytest.raises(KeyboardInterrupt):
            dota_heroes.download_hero_images(roster(1))
        assert not list(tmp_path.glob("*.png"))

        dota_heroes.download_hero_images(roster(1))
    assert (tmp_path / "1_base.png").read_bytes() == FakeImageResponse.content
    assert not list(tmp_path.glob("*.part"))


def test_closed_keep_alive_connection_is_replaced_once():
    url = dota_heroes.steam_hero_image_url("sven")
    closed = requests.ConnectionError(ProtocolError("Connection aborted."))
    connection = dota_heroes.PortraitConnection()
    with patch.object(dota_heroes.requests.Session, "get", side_effect=[
        closed, FakeImageResponse(), closed, closed, FakeImageResponse(), requests.ReadTimeout()
    ]), patch.object(dota_heroes.requests, "get", return_value=FakeImageResponse()) as fresh:
        # The host has not answered yet, so this is an outage.
        with pytest.raises(requests.ConnectionError):
            connection.get(url)
        connection.get(url)
        connection.get(url)
        assert fresh.call_count == 1
        # Closed again without an answer in between: no second replacement.
        with pytest.raises(requests.ConnectionError):
            connection.get(url)
        connection.get(url)
        with pytest.raises(requests.ReadTimeout):
            connection.get(url)
        assert fresh.call_count == 1
