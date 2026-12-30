//! The hero list, portraits and abilities with their files in `assets/dota_heroes`, as
//! `dota_heroes.py` keeps them. The folder is a volume, so both services must be able to use
//! what the other left there.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{stream, StreamExt};
use reqwest::header::CONTENT_TYPE;
use reqwest::{Client, StatusCode};
use serde_json::{json, Map, Value};

use super::json::truthy;
use super::log::Logger;
use super::picture;
use crate::{HeroInfo, Settings, Templates};

const LOG: Logger = Logger("dota_heroes");
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const PROBES_AT_ONCE: usize = 16;
const ALTERNATE_RETRY_SECONDS: f64 = 24.0 * 60.0 * 60.0;
/// Portraits that the CDN has for some heroes without listing them.
const CANDIDATE_SUFFIXES: [&str; 5] = ["alt", "alt1", "alt2", "alt3", "persona1"];

/// Where the lists and portraits come from.
pub struct Sources {
    pub valve: String,
    pub odota: String,
    pub spectral: String,
    pub abilities: String,
    /// Base portraits.
    pub images: String,
    /// Alternate portraits.
    pub portraits: String,
}

struct Hero {
    id: i64,
    name: String,
    tag: String,
    localized_name: String,
    aliases: Value,
    alt_name: Value,
    alticons: Vec<String>,
    probed: bool,
}

fn text(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
}

/// `str.title`
fn title(text: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for character in text.chars() {
        if inside {
            out.extend(character.to_lowercase());
        } else {
            out.extend(character.to_uppercase());
        }
        inside = character.is_alphabetic();
    }
    out
}

fn normalize(hero: &Value) -> Option<Hero> {
    let internal = text(hero, "name");
    let tag = Some(text(hero, "tag"))
        .filter(|tag| !tag.is_empty())
        .unwrap_or_else(|| internal.replacen("npc_dota_hero_", "", 1));
    let localized_name = ["localized_name", "name_english_loc", "name_loc"]
        .iter()
        .map(|key| text(hero, key))
        .find(|name| !name.is_empty())
        .unwrap_or_else(|| title(&tag.replace('_', " ")));
    let alticons = hero.get("alticons").and_then(Value::as_array);
    Some(Hero {
        id: hero.get("id")?.as_i64()?,
        name: if internal.is_empty() { format!("npc_dota_hero_{tag}") } else { internal },
        aliases: hero.get("aliases").cloned().unwrap_or_else(|| "".into()),
        alt_name: hero.get("alt_name").cloned().unwrap_or_else(|| "".into()),
        alticons: alticons
            .into_iter()
            .flatten()
            .filter_map(|icon| Some(icon.as_str()?.to_owned()))
            .collect(),
        tag,
        localized_name,
        probed: false,
    })
}

async fn get_json(client: &Client, url: &str) -> Result<Value, String> {
    let failed = |error: reqwest::Error| error.without_url().to_string();
    let response = client.get(url).timeout(REQUEST_TIMEOUT).send().await.map_err(failed)?;
    response.error_for_status().map_err(failed)?.json().await.map_err(failed)
}

/// The hero list of the first source that answers, with the portrait variants that Spectral
/// knows.
async fn hero_list(client: &Client, sources: &Sources) -> Vec<Hero> {
    let mut lists = Vec::new();
    for (source, url) in
        [("Valve", &sources.valve), ("OpenDota", &sources.odota), ("Spectral", &sources.spectral)]
    {
        LOG.info(format!("Fetching hero list from {source}"));
        match get_json(client, url).await {
            Ok(data) => {
                let entries: Vec<&Value> = match source {
                    "Valve" => {
                        data["result"]["data"]["heroes"].as_array().into_iter().flatten().collect()
                    }
                    "OpenDota" => match &data {
                        Value::Object(map) => map.values().collect(),
                        other => other.as_array().into_iter().flatten().collect(),
                    },
                    _ => data["result"]["heroes"].as_array().into_iter().flatten().collect(),
                };
                let heroes: Vec<Hero> = entries.into_iter().filter_map(normalize).collect();
                if heroes.is_empty() {
                    LOG.warning(format!("No heroes found in {source} response"));
                } else {
                    LOG.info(format!("Successfully fetched {} heroes from {source}", heroes.len()));
                    lists.push((source, heroes));
                }
            }
            Err(error) => {
                LOG.warning(format!("Error fetching hero list from {source}: {error}"));
            }
        }
    }
    if lists.is_empty() {
        LOG.error("Unable to fetch hero list from any source");
        return Vec::new();
    }
    let spectral = match lists.iter().position(|(source, _)| *source == "Spectral") {
        // The list in use keeps its own data.
        Some(index) if index > 0 => Some(lists.remove(index).1),
        _ => None,
    };
    let mut heroes = lists.swap_remove(0).1;
    if let Some(spectral) = spectral {
        let mut richer: HashMap<i64, Hero> =
            spectral.into_iter().map(|hero| (hero.id, hero)).collect();
        for hero in &mut heroes {
            let Some(other) = richer.remove(&hero.id) else { continue };
            if !truthy(&hero.aliases) && truthy(&other.aliases) {
                hero.aliases = other.aliases;
            }
            if !truthy(&hero.alt_name) && truthy(&other.alt_name) {
                hero.alt_name = other.alt_name;
            }
            let icons: BTreeSet<String> = hero.alticons.drain(..).chain(other.alticons).collect();
            hero.alticons = icons.into_iter().collect();
        }
        LOG.info("Augmented hero list with Spectral portrait variant metadata");
    }
    heroes
}

async fn is_image(client: &Client, url: String) -> bool {
    let response = client.get(url).timeout(PROBE_TIMEOUT).send().await;
    response.is_ok_and(|response| {
        let kind = response.headers().get(CONTENT_TYPE);
        let kind = kind.and_then(|value| value.to_str().ok()).unwrap_or_default();
        response.status() == StatusCode::OK && kind.starts_with("image/")
    })
}

/// Looks for portraits that no list mentions, once for each hero.
async fn discover_variants(
    client: &Client,
    sources: &Sources,
    heroes: &mut [Hero],
    cached: &[Value],
) {
    let probed: BTreeSet<i64> = cached
        .iter()
        .filter(|hero| truthy(&hero["spectral_probed"]))
        .filter_map(|hero| hero["id"].as_i64())
        .collect();
    let mut work = Vec::new();
    for (index, hero) in heroes.iter_mut().enumerate() {
        if probed.contains(&hero.id) {
            hero.probed = true;
            continue;
        }
        for suffix in CANDIDATE_SUFFIXES {
            let url = format!("{}{}_{suffix}.png", sources.portraits, hero.tag);
            work.push((index, suffix, url));
        }
    }
    if work.is_empty() {
        return;
    }
    // Built before they are streamed, or the compiler cannot tell that the whole is `Send`.
    let probes: Vec<_> = work
        .into_iter()
        .map(|(index, suffix, url)| async move {
            is_image(client, url).await.then_some((index, suffix))
        })
        .collect();
    let found: Vec<_> = stream::iter(probes).buffer_unordered(PROBES_AT_ONCE).collect().await;
    let mut discovered = 0;
    for (index, suffix) in found.into_iter().flatten() {
        let icons = &mut heroes[index].alticons;
        if !icons.iter().any(|icon| icon == suffix) {
            icons.push(suffix.to_owned());
            icons.sort_unstable();
            discovered += 1;
        }
    }
    for hero in heroes {
        hero.probed = true;
    }
    LOG.info(format!("Discovered {discovered} additional Spectral portrait variant(s)"));
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |time| time.as_secs_f64())
}

/// The alternate portraits that were missing recently and are not asked for again yet.
fn unavailable(cached: Option<&Value>, tag: &str) -> Map<String, Value> {
    let Some(cached) = cached.filter(|hero| hero["tag"] == tag) else { return Map::new() };
    let now = now();
    cached["alternate_retry_at"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(name, retry)| *name != "base" && retry.as_f64().is_some_and(|at| at > now))
        .map(|(name, retry)| (name.clone(), retry.clone()))
        .collect()
}

fn variants_of(hero: &Value) -> impl Iterator<Item = &Value> {
    hero["variants"].as_array().into_iter().flatten()
}

fn all_images_exist(heroes: &[Value]) -> bool {
    heroes.iter().flat_map(variants_of).all(|variant| {
        let exists = variant["image_path"].as_str().is_some_and(|path| Path::new(path).exists());
        if !exists {
            LOG.warning(format!("Image file missing: {}", variant["image_path"]));
        }
        exists
    })
}

fn misses_variants(cached: &[Value], heroes: &[Hero]) -> bool {
    heroes.iter().any(|hero| {
        let Some(entry) = cached.iter().find(|entry| entry["id"] == hero.id) else {
            return false;
        };
        let skipped = unavailable(Some(entry), &hero.tag);
        std::iter::once("base")
            .chain(hero.alticons.iter().map(String::as_str))
            .filter(|name| !skipped.contains_key(*name))
            .any(|name| !variants_of(entry).any(|variant| variant["variant"] == name))
    })
}

/// What decides whether the templates that Python saved are stale.
fn signature(heroes: &[Value]) -> Value {
    let entry = |hero: &Value| {
        let variants: Vec<Value> = variants_of(hero)
            .map(|variant| json!([variant["variant"], variant["image_path"]]))
            .collect();
        json!([hero["id"], hero["name"], hero["tag"], hero["localized_name"], variants])
    };
    heroes.iter().map(entry).collect()
}

/// Removes the template cache of the Python service, which this one does not use. Python would
/// take stale pictures from it after a rollback.
fn invalidate_templates(folder: &Path) {
    let path = folder.join("templates_cache.npz");
    match std::fs::remove_file(&path) {
        Ok(()) => LOG.info("Removed stale template cache"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => LOG.warning(format!("Failed to remove stale template cache: {error}")),
    }
}

/// The cached portraits of a hero, with what the current list adds.
fn merge_variants(
    folder: &Path,
    sources: &Sources,
    hero: &Hero,
    cached: Option<&Value>,
) -> Vec<Map<String, Value>> {
    let mut existing: BTreeMap<String, Map<String, Value>> = cached
        .into_iter()
        .flat_map(variants_of)
        .filter_map(|variant| {
            let name = variant["variant"].as_str().filter(|name| !name.is_empty())?;
            Some((name.to_owned(), variant.as_object()?.clone()))
        })
        .collect();
    let image_path =
        |name: &str| folder.join(format!("{}_{name}.png", hero.id)).to_string_lossy().into_owned();
    let mut base = existing.remove("base").unwrap_or_default();
    base.insert("variant".to_owned(), "base".into());
    base.insert("image_path".to_owned(), image_path("base").into());
    base.insert("image_url".to_owned(), format!("{}{}.png", sources.images, hero.tag).into());
    for icon in &hero.alticons {
        existing.entry(icon.clone()).or_insert_with(|| {
            let suffix = if icon == "base" { String::new() } else { format!("_{icon}") };
            let url = format!("{}{}{suffix}.png", sources.portraits, hero.tag);
            Map::from_iter([
                ("variant".to_owned(), icon.as_str().into()),
                ("image_path".to_owned(), image_path(icon).into()),
                ("image_url".to_owned(), url.into()),
            ])
        });
    }
    std::iter::once(base).chain(existing.into_values()).collect()
}

/// Why a portrait did not arrive.
enum Download {
    Missing,
    Failed(String),
}

async fn download_image(client: &Client, url: &str, path: &Path) -> Result<(), Download> {
    let failed = |error: reqwest::Error| match error.status() {
        Some(StatusCode::NOT_FOUND) => Download::Missing,
        _ => Download::Failed(error.without_url().to_string()),
    };
    let response = client.get(url).timeout(REQUEST_TIMEOUT).send().await.map_err(failed)?;
    let bytes = response.error_for_status().map_err(failed)?.bytes().await.map_err(failed)?;
    picture::write_atomically(path, &bytes).map_err(|error| Download::Failed(error.to_string()))
}

/// Downloads the portraits that are not there yet and writes `hero_data.json`.
async fn download_images(
    client: &Client,
    folder: &Path,
    sources: &Sources,
    heroes: &[Hero],
    cached: &[Value],
) -> io::Result<Vec<Value>> {
    let mut data = Vec::new();
    let mut downloaded = false;
    for hero in heroes {
        let existing = cached.iter().find(|entry| entry["id"] == hero.id);
        let mut retry_at = unavailable(existing, &hero.tag);
        let mut variants = Vec::new();
        for variant in merge_variants(folder, sources, hero, existing) {
            let name = variant["variant"].as_str().unwrap_or_default().to_owned();
            let path = PathBuf::from(variant["image_path"].as_str().unwrap_or_default());
            if !path.exists() {
                if retry_at.contains_key(&name) {
                    continue;
                }
                let url = variant["image_url"].as_str().unwrap_or_default();
                match download_image(client, url, &path).await {
                    Ok(()) => downloaded = true,
                    // Some are listed before the file exists.
                    Err(Download::Missing) if name != "base" => {
                        retry_at.insert(name, json!(now() + ALTERNATE_RETRY_SECONDS));
                        continue;
                    }
                    Err(error) => {
                        let error = match error {
                            Download::Missing => "404 Not Found".to_owned(),
                            Download::Failed(error) => error,
                        };
                        LOG.error(format!(
                            "Error downloading {} {name} portrait: {error}",
                            hero.localized_name
                        ));
                        if name == "base" {
                            break;
                        }
                        continue;
                    }
                }
            }
            retry_at.remove(&name);
            variants.push(Value::Object(variant));
        }
        if variants.is_empty() {
            continue;
        }
        let kept = |key: &str, new: &Value| {
            existing.and_then(|entry| entry.get(key)).unwrap_or(new).clone()
        };
        let probed = hero.probed || existing.is_some_and(|entry| truthy(&entry["spectral_probed"]));
        data.push(json!({
            "id": hero.id,
            "name": hero.name,
            "tag": hero.tag,
            "localized_name": hero.localized_name,
            "aliases": kept("aliases", &hero.aliases),
            "alt_name": kept("alt_name", &hero.alt_name),
            "spectral_probed": probed,
            "alternate_retry_at": retry_at,
            "variants": variants,
        }));
    }
    LOG.info(format!("Successfully downloaded the hero images of {} heroes", data.len()));
    let text = serde_json::to_vec_pretty(&data)?;
    picture::write_atomically(&folder.join("hero_data.json"), &text)?;
    if downloaded {
        invalidate_templates(folder);
    }
    Ok(data)
}

fn read_list(path: &Path) -> Option<Vec<Value>> {
    let text = std::fs::read(path).ok()?;
    serde_json::from_slice(&text)
        .inspect_err(|error| LOG.error(format!("Error loading cached hero data: {error}")))
        .ok()
}

/// Nothing in this service reads the abilities, but Python expects the file.
async fn refresh_abilities(client: &Client, folder: &Path, sources: &Sources) {
    let saved = async {
        let abilities = get_json(client, &sources.abilities).await?;
        let text = serde_json::to_vec_pretty(&abilities).map_err(|error| error.to_string())?;
        picture::write_atomically(&folder.join("hero_abilities.json"), &text)
            .map_err(|error| error.to_string())
    };
    if let Err(error) = saved.await {
        LOG.error(format!("Error downloading hero abilities data: {error}"));
    }
}

/// `get_hero_data(refresh=True)`: brings the folder up to date. False when there are no heroes
/// to work with.
pub async fn refresh(client: &Client, folder: &Path, sources: &Sources) -> bool {
    if let Err(error) = std::fs::create_dir_all(folder) {
        LOG.error(format!("Could not create the assets folder: {error}"));
        return false;
    }
    refresh_abilities(client, folder, sources).await;
    let cached = read_list(&folder.join("hero_data.json")).unwrap_or_default();
    let mut heroes = hero_list(client, sources).await;
    if !heroes.is_empty() {
        discover_variants(client, sources, &mut heroes, &cached).await;
    }
    if !cached.is_empty() {
        if heroes.is_empty() {
            LOG.warning("Using cached hero data because live hero list could not be fetched");
            if all_images_exist(&cached) {
                return true;
            }
        } else {
            let known = |id: i64| cached.iter().find(|entry| entry["id"] == id);
            let new_heroes = heroes.iter().any(|hero| known(hero.id).is_none());
            // The mark that a hero was probed has to be saved, too.
            let newly_probed = heroes.iter().any(|hero| {
                hero.probed
                    && !known(hero.id).is_some_and(|entry| truthy(&entry["spectral_probed"]))
            });
            if !new_heroes
                && !newly_probed
                && !misses_variants(&cached, &heroes)
                && all_images_exist(&cached)
            {
                LOG.info("Cached hero data is current");
                return true;
            }
        }
    }
    if heroes.is_empty() {
        LOG.error("No hero list available and cached hero data is unusable");
        return false;
    }
    match download_images(client, folder, sources, &heroes, &cached).await {
        Ok(data) => {
            if signature(&data) != signature(&cached) {
                invalidate_templates(folder);
            }
            !data.is_empty()
        }
        Err(error) => {
            LOG.error(format!("Error saving hero data: {error}"));
            false
        }
    }
}

/// The portraits of the folder, prepared for recognition. Blocks while it reads them.
pub fn load(folder: &Path, settings: &Settings) -> Option<Templates> {
    let heroes = read_list(&folder.join("hero_data.json"))?;
    let mut files: Vec<String> = std::fs::read_dir(folder)
        .ok()?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.ends_with(".png"))
        .collect();
    files.sort_unstable();
    let mut templates = Templates::new(settings);
    for hero in &heroes {
        let Some(id) = hero["id"].as_i64() else { continue };
        let name = |key: &str| hero[key].as_str().map(str::to_owned);
        let key = templates.add_hero(HeroInfo {
            id,
            name: name("name"),
            localized_name: name("localized_name"),
        });
        for variant in variants_of(hero) {
            let portrait = variant["image_path"].as_str().and_then(|p| picture::read(p.as_ref()));
            if let Some(portrait) = portrait {
                let variant = variant["variant"].as_str().unwrap_or_default();
                templates.add_variant(key, variant, &portrait);
            }
        }
        // The in-game bar is compared with every portrait of the folder, listed or not.
        let prefix = format!("{id}_");
        for file in files.iter().filter(|file| file.starts_with(&prefix)) {
            if let Some(portrait) = picture::read(&folder.join(file)) {
                templates.add_portrait(key, &portrait);
            }
        }
    }
    (!templates.is_empty()).then_some(templates)
}
