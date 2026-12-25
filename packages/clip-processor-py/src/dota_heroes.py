import os
import json
import requests
import logging
import threading
import time
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path
from urllib.parse import urlsplit

from tqdm import tqdm
from urllib3.exceptions import ProtocolError

# Configure logging
logging.basicConfig(level=getattr(logging, os.environ.get("LOG_LEVEL", "INFO").upper(), logging.INFO), format='%(asctime)s - %(levelname)s - %(message)s')
logger = logging.getLogger(__name__)

# Constants
ASSETS_DIR = Path("assets") / "dota_heroes"
ASSETS_DIR.mkdir(exist_ok=True, parents=True)

# Prefer Valve/OpenDota sources so new heroes are picked up even if the legacy
# Spectral metadata endpoint is unavailable.
VALVE_HERO_LIST_URL = "https://www.dota2.com/datafeed/herolist?language=english"
ODOTA_HERO_LIST_URL = "https://raw.githubusercontent.com/odota/dotaconstants/master/build/heroes.json"
LEGACY_HERO_LIST_URL = "https://stats.spectral.gg/lrg2/api/?mod=metadata&gets=heroes&legacyh"
STEAM_HERO_IMAGE_BASE_URL = "https://cdn.cloudflare.steamstatic.com/apps/dota2/images/dota_react/heroes/"
LEGACY_HERO_IMAGE_BASE_URL = "https://courier.spectral.gg/images/dota/portraits_lg/"
HERO_ABILITIES_URL = "https://raw.githubusercontent.com/odota/dotaconstants/refs/heads/master/build/hero_abilities.json"
REQUEST_TIMEOUT_SECONDS = 20
ALTERNATE_RETRY_SECONDS = 24 * 60 * 60

# Alternate-portrait suffixes that exist for *some* heroes on the Spectral CDN
# but are not reliably listed in each hero's `alticons` metadata. We probe these
# per hero so the asset pipeline self-heals on prod (where assets/ is gitignored
# and re-downloaded at startup). `_persona2`/`_arcana` are intentionally omitted
# because they do not exist anywhere on Spectral.
CANDIDATE_SPECTRAL_SUFFIXES = ("alt", "alt1", "alt2", "alt3", "persona1")
SPECTRAL_PROBE_TIMEOUT_SECONDS = 10
SPECTRAL_PROBE_MAX_WORKERS = 16

# Each worker has at most one request open, so this also caps the load on either
# image host. It is half of what the variant probe already sends to Spectral.
PORTRAIT_DOWNLOAD_MAX_WORKERS = 8
PORTRAIT_THROTTLE_PAUSE_SECONDS = 5


def hero_tag_from_internal_name(internal_name):
    """Return the Dota asset tag from an internal hero name."""
    return internal_name.replace("npc_dota_hero_", "", 1)


def steam_hero_image_url(tag):
    """Build the current Valve CDN portrait URL for a hero tag."""
    return f"{STEAM_HERO_IMAGE_BASE_URL}{tag}.png"


def legacy_hero_image_url(tag, variant=None):
    """Build the legacy portrait URL for cached alternate portraits."""
    suffix = f"_{variant}" if variant and variant != "base" else ""
    return f"{LEGACY_HERO_IMAGE_BASE_URL}{tag}{suffix}.png"


def normalize_hero(hero):
    """Normalize hero metadata from Valve, OpenDota, or the legacy Spectral API."""
    internal_name = hero.get("name", "")
    tag = hero.get("tag") or hero_tag_from_internal_name(internal_name)
    localized_name = (
        hero.get("localized_name")
        or hero.get("name_english_loc")
        or hero.get("name_loc")
        or tag.replace("_", " ").title()
    )

    return {
        "id": hero.get("id"),
        "name": internal_name or f"npc_dota_hero_{tag}",
        "tag": tag,
        "localized_name": localized_name,
        "aliases": hero.get("aliases", ""),
        "alt_name": hero.get("alt_name", ""),
        "alticons": hero.get("alticons", []),
    }


def load_cached_hero_data(hero_data_path):
    """Load cached hero data if available."""
    if not hero_data_path.exists():
        return None

    try:
        with open(hero_data_path, 'r') as f:
            return json.load(f)
    except Exception as e:
        logger.error(f"Error loading cached hero data: {e}")
        return None


def hero_roster_signature(hero_data):
    """Build a stable signature for deciding when template cache is stale."""
    return [
        (
            hero.get("id"),
            hero.get("name"),
            hero.get("tag"),
            hero.get("localized_name"),
            tuple(
                (variant.get("variant"), variant.get("image_path"))
                for variant in hero.get("variants", [])
            ),
        )
        for hero in hero_data or []
    ]


def all_variant_images_exist(hero_data):
    """Return whether all cached variant files exist on disk."""
    for hero in hero_data or []:
        for variant in hero.get("variants", []):
            if not Path(variant["image_path"]).exists():
                logger.warning(
                    f"Image file missing for {hero['localized_name']} "
                    f"({variant['variant']}): {variant['image_path']}"
                )
                return False
    return True


def unavailable_alternates(cached_hero, tag):
    """Keep confirmed alternate 404s only until the next daily metadata check."""
    if not cached_hero or cached_hero.get("tag") != tag:
        return {}
    now = time.time()
    return {
        name: retry_at
        for name, retry_at in cached_hero.get("alternate_retry_at", {}).items()
        if name != "base" and retry_at > now
    }


def get_missing_expected_variants(cached_hero_data, heroes):
    """Return variants expected by live metadata but missing from cached hero data."""
    cached_by_id = {
        hero.get("id"): hero
        for hero in cached_hero_data or []
    }
    missing_variants = []

    for hero in heroes or []:
        cached_hero = cached_by_id.get(hero.get("id"))
        if not cached_hero:
            continue

        expected_variants = {"base", *hero.get("alticons", [])}
        cached_variants = {
            variant.get("variant")
            for variant in cached_hero.get("variants", [])
        }

        expected_variants.difference_update(unavailable_alternates(cached_hero, hero.get("tag")))
        for variant in sorted(expected_variants - cached_variants):
            missing_variants.append((hero.get("id"), hero.get("localized_name"), variant))

    return missing_variants


def invalidate_template_cache():
    """Remove the precomputed template cache after roster or image changes."""
    cache_path = ASSETS_DIR / "templates_cache.npz"
    if cache_path.exists():
        try:
            cache_path.unlink()
            logger.info(f"Removed stale template cache: {cache_path}")
        except Exception as e:
            logger.warning(f"Failed to remove stale template cache {cache_path}: {e}")


def get_hero_list():
    """Fetch the current Dota 2 hero list and augment it with portrait variants."""
    source_results = {}

    for source_name, source_url, parser in (
        ("Valve", VALVE_HERO_LIST_URL, parse_valve_hero_list),
        ("OpenDota", ODOTA_HERO_LIST_URL, parse_odota_hero_list),
        ("Spectral", LEGACY_HERO_LIST_URL, parse_legacy_hero_list),
    ):
        logger.info(f"Fetching hero list from {source_name}: {source_url}")
        try:
            response = requests.get(source_url, timeout=REQUEST_TIMEOUT_SECONDS)
            response.raise_for_status()
            heroes = parser(response.json())

            if heroes:
                logger.info(f"Successfully fetched {len(heroes)} heroes from {source_name}")
                source_results[source_name] = heroes
                continue

            logger.warning(f"No heroes found in {source_name} response")
        except Exception as e:
            logger.warning(f"Error fetching hero list from {source_name}: {e}")

    heroes = (
        source_results.get("Valve")
        or source_results.get("OpenDota")
        or source_results.get("Spectral")
        or []
    )

    if not heroes:
        logger.error("Unable to fetch hero list from any source")
        return []

    spectral_heroes = source_results.get("Spectral")
    if spectral_heroes and spectral_heroes is not heroes:
        heroes = merge_hero_metadata(heroes, spectral_heroes)
        logger.info("Augmented hero list with Spectral portrait variant metadata")

    return heroes


def parse_valve_hero_list(data):
    """Parse Valve's Dota datafeed hero response."""
    heroes = data.get("result", {}).get("data", {}).get("heroes", [])
    return [normalize_hero(hero) for hero in heroes]


def parse_odota_hero_list(data):
    """Parse OpenDota dotaconstants hero metadata."""
    heroes = data.values() if isinstance(data, dict) else data
    return [normalize_hero(hero) for hero in heroes]


def parse_legacy_hero_list(data):
    """Parse the legacy Spectral hero response used by earlier builds."""
    heroes = data.get("result", {}).get("heroes", [])
    return [normalize_hero(hero) for hero in heroes]


def merge_hero_metadata(base_heroes, augmenting_heroes):
    """Merge richer metadata such as Spectral alticons into the current roster."""
    augmenting_by_id = {
        hero.get("id"): hero
        for hero in augmenting_heroes
    }
    merged_heroes = []

    for hero in base_heroes:
        merged_hero = dict(hero)
        augmenting_hero = augmenting_by_id.get(hero.get("id"))

        if augmenting_hero:
            for field in ("aliases", "alt_name"):
                if not merged_hero.get(field) and augmenting_hero.get(field):
                    merged_hero[field] = augmenting_hero[field]

            merged_alticons = set(merged_hero.get("alticons", []))
            merged_alticons.update(augmenting_hero.get("alticons", []))
            merged_hero["alticons"] = sorted(merged_alticons)

        merged_heroes.append(merged_hero)

    return merged_heroes


def spectral_variant_exists(session, tag, variant):
    """Return True if a Spectral portrait for ``tag``/``variant`` is available.

    Treats an HTTP 200 with an image content-type as "exists". Any transient
    error is swallowed (treated as "does not exist") so one bad probe never
    crashes the wider refresh.
    """
    url = legacy_hero_image_url(tag, variant)
    try:
        response = session.get(url, timeout=SPECTRAL_PROBE_TIMEOUT_SECONDS, stream=True)
        try:
            content_type = response.headers.get("Content-Type", "")
            exists = response.status_code == 200 and content_type.startswith("image/")
        finally:
            response.close()
        return exists
    except Exception as e:
        logger.debug(f"Probe failed for {url}: {e}")
        return False


def discover_spectral_variants(heroes, cached_hero_data=None):
    """Probe the Spectral CDN for extra portrait variants and merge them in.

    For each hero not already probed (per the ``spectral_probed`` marker carried
    in cached hero data), probe every candidate suffix and add any that exist to
    the hero's ``alticons``. Heroes are marked ``spectral_probed`` so subsequent
    runs are effectively a single probe pass; brand-new heroes still get probed.
    Returns ``heroes`` mutated in place for convenience.
    """
    probed_ids = {
        hero.get("id")
        for hero in cached_hero_data or []
        if hero.get("spectral_probed")
    }

    to_probe = [hero for hero in heroes if hero.get("id") not in probed_ids]
    for hero in heroes:
        # Carry the cached marker forward for heroes we skip this run.
        if hero.get("id") in probed_ids:
            hero["spectral_probed"] = True

    if not to_probe:
        return heroes

    logger.info(f"Probing Spectral for alternate portraits across {len(to_probe)} heroes")

    # (hero, variant) work items across all heroes, probed concurrently.
    work = [
        (hero, variant)
        for hero in to_probe
        for variant in CANDIDATE_SPECTRAL_SUFFIXES
    ]

    discovered = 0
    with requests.Session() as session:
        # Size the connection pool to the worker count so keep-alive is reused
        # instead of churning ("Connection pool is full") under concurrency.
        adapter = requests.adapters.HTTPAdapter(
            pool_connections=SPECTRAL_PROBE_MAX_WORKERS,
            pool_maxsize=SPECTRAL_PROBE_MAX_WORKERS,
        )
        session.mount("https://", adapter)
        with ThreadPoolExecutor(max_workers=SPECTRAL_PROBE_MAX_WORKERS) as executor:
            future_to_item = {
                executor.submit(spectral_variant_exists, session, hero.get("tag"), variant): (hero, variant)
                for hero, variant in work
            }
            for future in as_completed(future_to_item):
                hero, variant = future_to_item[future]
                try:
                    exists = future.result()
                except Exception as e:
                    logger.debug(f"Probe future failed for {hero.get('tag')} {variant}: {e}")
                    continue

                if exists and variant not in hero.get("alticons", []):
                    merged = sorted({*hero.get("alticons", []), variant})
                    hero["alticons"] = merged
                    discovered += 1

    for hero in to_probe:
        hero["spectral_probed"] = True

    logger.info(f"Discovered {discovered} additional Spectral portrait variant(s)")
    return heroes


class PortraitConnection:
    """One download worker's keep-alive session (sessions are not shared by threads)."""

    def __init__(self):
        self.session = requests.Session()
        self.reused_hosts = set()

    def get(self, url, **kwargs):
        """GET ``url``, replacing a kept-alive connection the server has closed.

        A server may close an idle connection just as it is reused. A new
        connection per request never sees that, so ask once more on a new one.
        Hosts that have not answered this worker yet are never asked twice.
        """
        host = urlsplit(url).netloc
        try:
            response = self.session.get(url, **kwargs)
        except requests.ConnectionError as exc:
            closed_early = bool(exc.args) and isinstance(exc.args[0], ProtocolError)
            if host not in self.reused_hosts or not closed_early:
                raise
            self.reused_hosts.discard(host)
            response = requests.get(url, **kwargs)
        else:
            self.reused_hosts.add(host)
        return response

    def close(self):
        self.session.close()


def download_image(get, image_url, image_path, description):
    """Fetch a small portrait, checking status before writing any image bytes."""
    logger.debug(f"Downloading {description} from {image_url}")
    response = get(image_url, timeout=REQUEST_TIMEOUT_SECONDS)
    response.raise_for_status()
    # A portrait that exists is never downloaded again, so it must appear complete.
    # The temporary name must not end in .png: template loading globs for those.
    partial_path = image_path.with_name(f"{image_path.name}.part")
    partial_path.write_bytes(response.content)
    partial_path.replace(image_path)


def merge_hero_variants(hero, existing_hero):
    """Merge current hero metadata with cached base and alternate portrait variants."""
    hero_id = hero.get("id")
    tag = hero.get("tag")
    existing_variants = {
        variant.get("variant"): dict(variant)
        for variant in (existing_hero or {}).get("variants", [])
        if variant.get("variant")
    }

    base_variant = existing_variants.pop("base", {})
    base_variant.update({
        "variant": "base",
        "image_path": str(ASSETS_DIR / f"{hero_id}_base.png"),
        "image_url": steam_hero_image_url(tag),
    })

    variants = [base_variant]

    for alticon in hero.get("alticons", []):
        if alticon not in existing_variants:
            existing_variants[alticon] = {
                "variant": alticon,
                "image_path": str(ASSETS_DIR / f"{hero_id}_{alticon}.png"),
                "image_url": legacy_hero_image_url(tag, alticon),
            }

    variants.extend(existing_variants[variant] for variant in sorted(existing_variants))
    return variants


def refresh_hero_portraits(hero, existing_hero, get, throttled=None):
    """Download one hero's missing portraits, base first.

    Returns ``(record, downloaded, deferred)``. ``record`` is the hero_data entry,
    or None without any portrait. When a ``throttled`` event is given, a 429 sets
    it and heroes that still need a download are deferred instead of failed.
    """
    localized_name = hero.get("localized_name")
    tag = hero.get("tag")
    hero_variants = []
    retry_at = unavailable_alternates(existing_hero, tag)
    downloaded = 0

    for variant in merge_hero_variants(hero, existing_hero):
        variant_name = variant.get("variant")
        image_path = Path(variant["image_path"])
        description = f"{localized_name} {variant_name} portrait"

        if not image_path.exists():
            if variant_name in retry_at:
                continue
            if throttled is not None and throttled.is_set():
                return None, downloaded, True
            try:
                download_image(get, variant["image_url"], image_path, description)
                downloaded += 1
            except (requests.RequestException, OSError) as exc:
                status = None
                if isinstance(exc, requests.HTTPError) and exc.response is not None:
                    status = exc.response.status_code
                if throttled is not None and status == 429:
                    throttled.set()
                    return None, downloaded, True
                # Spectral lists some variants before the files exist. Its
                # 404 body is itself a PNG and must never become a template.
                if variant_name != "base" and status == 404:
                    retry_at[variant_name] = time.time() + ALTERNATE_RETRY_SECONDS
                    logger.debug(f"Unavailable alternate portrait: {description}")
                    continue
                logger.error(f"Error downloading {description}: {exc}")
                if variant_name == "base":
                    break
                continue

        retry_at.pop(variant_name, None)
        hero_variants.append(variant)

    if not hero_variants:
        return None, downloaded, False

    record = {
        "id": hero.get("id"),
        "name": hero.get("name"),
        "tag": tag,
        "localized_name": localized_name,
        "aliases": (existing_hero or {}).get("aliases", hero.get("aliases", "")),
        "alt_name": (existing_hero or {}).get("alt_name", hero.get("alt_name", "")),
        "spectral_probed": bool(
            hero.get("spectral_probed") or (existing_hero or {}).get("spectral_probed")
        ),
        "alternate_retry_at": retry_at,
        "variants": hero_variants
    }
    return record, downloaded, False


def download_hero_images(heroes, existing_hero_data=None):
    """Download hero images for all heroes in the list, including alt icons."""
    logger.info(f"Downloading hero images to {ASSETS_DIR}")

    existing_by_id = {
        hero.get("id"): hero
        for hero in existing_hero_data or []
    }
    worker = threading.local()
    connections = []
    throttled = threading.Event()

    def start_worker():
        worker.connection = PortraitConnection()
        connections.append(worker.connection)

    def refresh(hero):
        return refresh_hero_portraits(
            hero, existing_by_id.get(hero.get("id")), worker.connection.get, throttled
        )

    started_at = time.monotonic()
    try:
        with ThreadPoolExecutor(PORTRAIT_DOWNLOAD_MAX_WORKERS, initializer=start_worker) as executor:
            # map() yields in roster order, whichever hero finishes first.
            results = list(tqdm(
                executor.map(refresh, heroes), total=len(heroes), desc="Downloading hero images"
            ))
    finally:
        for connection in connections:
            connection.close()

    downloaded = sum(count for _, count, _ in results)
    hero_data = []
    if throttled.is_set():
        logger.warning("Portrait host is rate limiting, downloading the rest one at a time")
        time.sleep(PORTRAIT_THROTTLE_PAUSE_SECONDS)
    for hero, (record, _, deferred) in zip(heroes, results):
        if deferred:
            record, count, _ = refresh_hero_portraits(
                hero, existing_by_id.get(hero.get("id")), requests.get
            )
            downloaded += count
        if record:
            hero_data.append(record)

    logger.info(
        f"Fetched {downloaded} missing portraits in {time.monotonic() - started_at:.1f}s"
    )

    # Count total variants downloaded
    total_variants = sum(len(hero["variants"]) for hero in hero_data)
    logger.info(f"{total_variants} hero images available for {len(hero_data)} heroes")

    # Save hero data to a JSON file for later use
    hero_data_path = ASSETS_DIR / "hero_data.json"
    with open(hero_data_path, 'w') as f:
        json.dump(hero_data, f, indent=2)

    logger.info(f"Hero data saved to {hero_data_path}")

    if downloaded:
        invalidate_template_cache()

    return hero_data

def download_hero_abilities():
    """Download and store hero abilities data from OpenDota's dotaconstants repository."""
    logger.info(f"Downloading hero abilities data from {HERO_ABILITIES_URL}")

    try:
        response = requests.get(HERO_ABILITIES_URL, timeout=REQUEST_TIMEOUT_SECONDS)
        response.raise_for_status()

        abilities_data = response.json()

        # Save abilities data to a JSON file
        abilities_path = ASSETS_DIR / "hero_abilities.json"
        with open(abilities_path, 'w') as f:
            json.dump(abilities_data, f, indent=2)

        logger.info(f"Hero abilities data saved to {abilities_path}")

        return abilities_data
    except Exception as e:
        logger.error(f"Error downloading hero abilities data: {e}")
        return None


def add_abilities_to_hero_data(hero_data, abilities_data):
    """Attach ability metadata to each hero record when available."""
    if not abilities_data:
        return hero_data

    for hero in hero_data:
        hero_id = f"npc_dota_hero_{hero['tag']}"
        if hero_id in abilities_data:
            hero['abilities'] = abilities_data[hero_id]

    return hero_data


def get_hero_data(refresh=True):
    """Get hero data, downloading images if needed."""
    # Check if we already have the hero data cached
    hero_data_path = ASSETS_DIR / "hero_data.json"
    abilities_path = ASSETS_DIR / "hero_abilities.json"

    # Load abilities data first.
    abilities_data = None
    if abilities_path.exists():
        try:
            with open(abilities_path, 'r') as f:
                abilities_data = json.load(f)
            logger.info("Loaded cached hero abilities data")
        except Exception as e:
            logger.error(f"Error loading cached hero abilities data: {e}")

    if refresh or not abilities_data:
        refreshed_abilities = download_hero_abilities()
        if refreshed_abilities:
            abilities_data = refreshed_abilities

    cached_hero_data = load_cached_hero_data(hero_data_path)
    cached_signature = hero_roster_signature(cached_hero_data)

    if cached_hero_data:
        logger.info(f"Loaded cached hero data with {len(cached_hero_data)} heroes")

    heroes = get_hero_list() if refresh or not cached_hero_data else []

    # Probe the Spectral CDN for portrait variants missing from `alticons`
    # metadata so newly discovered variants flow through the normal download
    # path. Heroes already probed (per cached marker) are skipped.
    if heroes:
        discover_spectral_variants(heroes, cached_hero_data)

    if cached_hero_data and heroes:
        cached_ids = {hero.get("id") for hero in cached_hero_data}
        current_ids = {hero.get("id") for hero in heroes}
        missing_ids = sorted(current_ids - cached_ids)
        missing_variants = get_missing_expected_variants(cached_hero_data, heroes)
        cached_images_exist = all_variant_images_exist(cached_hero_data)
        # Newly probed heroes need their `spectral_probed` marker persisted so we
        # don't re-probe every run, even when no new variant was discovered.
        probed_ids = {h.get("id") for h in heroes if h.get("spectral_probed")}
        cached_probed_ids = {
            h.get("id") for h in cached_hero_data if h.get("spectral_probed")
        }
        newly_probed = bool(probed_ids - cached_probed_ids)

        if not missing_ids and not missing_variants and cached_images_exist and not newly_probed:
            logger.info("Cached hero data is current")
            return add_abilities_to_hero_data(cached_hero_data, abilities_data)

        if missing_ids:
            logger.info(f"Cached hero data is missing hero IDs: {missing_ids}")
        elif missing_variants:
            logger.info(f"Cached hero data is missing portrait variants: {missing_variants}")
        else:
            logger.info("Some hero images are missing, will re-download")

    elif cached_hero_data and not heroes:
        logger.warning("Using cached hero data because live hero list could not be fetched")
        if all_variant_images_exist(cached_hero_data):
            return add_abilities_to_hero_data(cached_hero_data, abilities_data)

        logger.info("Cached hero data has missing images and no live source is available")

    # If we reach here, we need to download the hero data
    if not heroes:
        logger.error("No hero list available and cached hero data is unusable")
        return []

    hero_data = download_hero_images(heroes, existing_hero_data=cached_hero_data)

    if hero_roster_signature(hero_data) != cached_signature:
        invalidate_template_cache()

    return add_abilities_to_hero_data(hero_data, abilities_data)


def main():
    """Download or refresh hero metadata and portrait assets."""
    hero_data = get_hero_data(refresh=True)

    # Count total variants
    total_variants = sum(len(hero["variants"]) for hero in hero_data)
    print(f"Downloaded {total_variants} hero images for {len(hero_data)} heroes to {ASSETS_DIR}")
    return 0 if hero_data else 1


if __name__ == "__main__":
    # When run directly, download all hero images
    raise SystemExit(main())
