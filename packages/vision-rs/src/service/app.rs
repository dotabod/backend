//! What the service holds while it runs: its settings, the queue workers and the upkeep that
//! `api_server.py` does in threads.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use jiff::SignedDuration;
use reqwest::Client;
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tokio::time::sleep;

use super::db::{self, Database};
use super::frames::Workshop;
use super::heroes::{self, Sources};
use super::log::Logger;
use super::pipeline::Pipeline;
use super::stream::Twitch;
use super::worker;
use crate::{Recognizer, Settings, Templates};

pub const LOG: Logger = Logger("src.api_server");
const ASSETS: &str = "assets/dota_heroes";
const TEMP: &str = "temp";
/// How long a server may keep us waiting for a connection or for more data. Without it, a download
/// that stalls would hold its worker for good.
const NETWORK_TIMEOUT: Duration = Duration::from_secs(30);
const MONITOR_INTERVAL: Duration = Duration::from_secs(300);
const STUCK_AFTER: SignedDuration = SignedDuration::from_mins(2);

/// The environment variables.
pub struct Config {
    pub port: u16,
    /// Required unless `run_locally`.
    pub api_key: Option<String>,
    /// `RUN_LOCALLY`: no key, no queue and no background work.
    pub run_locally: bool,
    pub workers: usize,
    pub sweep_interval: Duration,
    pub temp_ttl: Duration,
    pub cleanup_interval: Duration,
    pub canary: Option<String>,
    pub database_url: String,
    pub gql_url: String,
    pub usher_url: String,
    pub sources: Sources,
    pub settings: Settings,
}

impl Config {
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let or = |name: &str, default: &str| var(name).unwrap_or_else(|| default.to_owned());
        let number = |name: &str, default: &str| {
            or(name, default).trim().parse::<i64>().map_err(|_| format!("{name} is not a number"))
        };
        let seconds = |name, default| {
            let seconds = number(name, default)?;
            u64::try_from(seconds)
                .map(Duration::from_secs)
                .map_err(|_| format!("{name} is negative"))
        };
        let run_locally = var("RUN_LOCALLY").as_deref() == Some("true");
        let api_key = var("VISION_API_KEY").filter(|key| !key.is_empty());
        if api_key.is_none() && !run_locally {
            return Err("VISION_API_KEY environment variable must be set".to_owned());
        }
        let port = number("PORT", "5000")?;
        Ok(Self {
            port: u16::try_from(port).map_err(|_| "PORT is out of range".to_owned())?,
            api_key,
            run_locally,
            workers: usize::try_from(number("NUM_WORKER_THREADS", "5")?).unwrap_or(0),
            sweep_interval: seconds("VISION_REPLAY_SWEEP_INTERVAL_S", "300")?,
            temp_ttl: seconds("VISION_TEMP_FILE_TTL_S", "7200")?,
            cleanup_interval: seconds("VISION_TEMP_CLEANUP_INTERVAL_S", "300")?,
            canary: var("VISION_CANARY_CLIP_SLUG").filter(|slug| !slug.is_empty()),
            database_url: or("DATABASE_URL", db::DEFAULT_URL),
            gql_url: or("TWITCH_GQL_URL", "https://gql.twitch.tv/gql"),
            usher_url: or("TWITCH_USHER_URL", "https://usher.ttvnw.net"),
            sources: Sources {
                valve: or(
                    "HERO_LIST_URL",
                    "https://www.dota2.com/datafeed/herolist?language=english",
                ),
                odota: or(
                    "HERO_LIST_FALLBACK_URL",
                    "https://raw.githubusercontent.com/odota/dotaconstants/master/build/heroes.json",
                ),
                spectral: or(
                    "HERO_LIST_LEGACY_URL",
                    "https://stats.spectral.gg/lrg2/api/?mod=metadata&gets=heroes&legacyh",
                ),
                abilities: or(
                    "HERO_ABILITIES_URL",
                    "https://raw.githubusercontent.com/odota/dotaconstants/refs/heads/master/build/hero_abilities.json",
                ),
                images: or(
                    "HERO_IMAGE_URL",
                    "https://cdn.cloudflare.steamstatic.com/apps/dota2/images/dota_react/heroes/",
                ),
                portraits: or(
                    "HERO_PORTRAIT_URL",
                    "https://courier.spectral.gg/images/dota/portraits_lg/",
                ),
            },
            settings: Settings::from_vars(&var)?,
        })
    }
}

pub struct App {
    pub config: Config,
    pub db: Database,
    pub client: Client,
    pub workshop: Workshop,
    recognizer: OnceLock<Arc<Recognizer>>,
    initialized: AtomicBool,
    initializing: tokio::sync::Mutex<()>,
    /// Held while a worker takes a request and while it files the outcome.
    pub queue_lock: tokio::sync::Mutex<()>,
    /// One permit per new queue entry, so that an idle worker takes it at once.
    pub wakeups: Semaphore,
    workers: Mutex<Vec<JoinHandle<()>>>,
}

impl App {
    pub fn new(config: Config) -> Result<Arc<Self>, String> {
        let client = Client::builder()
            .user_agent("dotabod-vision")
            .connect_timeout(NETWORK_TIMEOUT)
            .read_timeout(NETWORK_TIMEOUT)
            .build();
        let cpus = std::thread::available_parallelism().map_or(1, usize::from);
        let workshop =
            Workshop { folder: PathBuf::from(TEMP), cpu: Arc::new(Semaphore::new(cpus)) };
        std::fs::create_dir_all(workshop.frames())
            .map_err(|error| format!("Could not create the temp folder: {error}"))?;
        Ok(Arc::new(Self {
            db: Database::new(&config.database_url),
            client: client.map_err(|error| error.to_string())?,
            workshop,
            recognizer: OnceLock::new(),
            initialized: AtomicBool::new(false),
            initializing: tokio::sync::Mutex::new(()),
            queue_lock: tokio::sync::Mutex::new(()),
            wakeups: Semaphore::new(0),
            workers: Mutex::default(),
            config,
        }))
    }

    pub fn initialized(&self) -> bool {
        self.initialized.load(Ordering::Acquire)
    }

    /// The recognizer, and whether it has hero portraits. One without them is not kept, so
    /// that a later call finds portraits that have arrived since.
    async fn recognizer(&self) -> Result<(Arc<Recognizer>, bool), String> {
        if let Some(recognizer) = self.recognizer.get() {
            return Ok((Arc::clone(recognizer), true));
        }
        let settings = self.config.settings.clone();
        let (recognizer, complete) = self
            .workshop
            .run(move || {
                let templates = heroes::load(Path::new(ASSETS), &settings);
                let complete = templates.is_some();
                let templates = templates.unwrap_or_else(|| Templates::new(&settings));
                (Arc::new(Recognizer::new(settings, templates)), complete)
            })
            .await?;
        if complete {
            return Ok((Arc::clone(self.recognizer.get_or_init(|| recognizer)), true));
        }
        Ok((recognizer, false))
    }

    pub async fn pipeline(&self) -> Result<Pipeline<'_>, String> {
        let (recognizer, _) = self.recognizer().await?;
        Ok(Pipeline {
            twitch: Twitch {
                client: &self.client,
                gql_url: &self.config.gql_url,
                usher_url: &self.config.usher_url,
            },
            client: &self.client,
            workshop: &self.workshop,
            recognizer,
        })
    }

    /// What the first request waits for. A failure is tried again by the next one.
    pub async fn initialize(self: &Arc<Self>) -> bool {
        let _guard = self.initializing.lock().await;
        if self.initialized() {
            return true;
        }
        LOG.info("Refreshing hero data and abilities...");
        if !heroes::refresh(&self.client, Path::new(ASSETS), &self.config.sources).await {
            LOG.error("Failed to load hero abilities");
            return false;
        }
        LOG.info("Loading hero templates...");
        match self.recognizer().await {
            Ok((_, true)) => {}
            Ok((_, false)) => {
                LOG.error("Failed to load hero templates");
                return false;
            }
            Err(error) => {
                LOG.error(format!("Error during app initialization: {error}"));
                return false;
            }
        }
        LOG.info("Running database migrations...");
        if self.db.migrate().await {
            LOG.info("Database migrations completed successfully");
        } else {
            LOG.warning("Database migrations failed, some features may not work correctly");
        }
        if !self.db.initialize().await {
            LOG.error("Failed to initialize PostgreSQL client, caching will be disabled");
        }
        self.start_workers();
        if !self.config.run_locally {
            self.start_upkeep();
        }
        self.initialized.store(true, Ordering::Release);
        LOG.info("Application initialization complete");
        true
    }

    /// A new request is in the queue.
    pub fn wake_worker(self: &Arc<Self>) {
        self.wakeups.add_permits(1);
        self.start_workers();
    }

    /// Fills the empty worker slots and leaves the running ones to their requests.
    pub fn start_workers(self: &Arc<Self>) {
        if self.config.run_locally {
            LOG.info("Running locally, not starting worker thread");
            return;
        }
        let mut workers = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
        for slot in 0..self.config.workers {
            if workers.get(slot).is_some_and(|worker| !worker.is_finished()) {
                continue;
            }
            let name = format!("Worker-{}", slot + 1);
            let worker = tokio::spawn(worker::run(Arc::clone(self), name.clone()));
            if slot < workers.len() {
                workers[slot] = worker;
                LOG.warning(format!("Replaced stopped queue worker {name}"));
            } else {
                workers.push(worker);
                LOG.info(format!("Started queue worker {name}"));
            }
        }
    }

    /// Whether workers were started, and the names of those that run.
    pub fn workers(&self) -> (bool, Vec<String>) {
        let workers = self.workers.lock().unwrap_or_else(PoisonError::into_inner);
        let alive = workers
            .iter()
            .enumerate()
            .filter(|(_, worker)| !worker.is_finished())
            .map(|(slot, _)| format!("Worker-{}", slot + 1))
            .collect();
        (!workers.is_empty(), alive)
    }

    fn start_upkeep(self: &Arc<Self>) {
        let app = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                sleep(MONITOR_INTERVAL).await;
                app.start_workers();
                app.reset_stuck().await;
            }
        });
        LOG.info("Started worker monitoring thread");

        // Sweeps first, so that a new process takes up what the last one left.
        let app = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                app.replay_failed_clips().await;
                sleep(app.config.sweep_interval).await;
            }
        });
        let every = self.config.sweep_interval.as_secs();
        LOG.info(format!("Started failed-clip sweeper (every {every}s)"));

        let app = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                let removed = remove_old_files(&app.workshop, app.config.temp_ttl);
                if removed > 0 {
                    LOG.info(format!("[TempCleanup] removed {removed} stale clip/frame file(s)"));
                }
                sleep(app.config.cleanup_interval).await;
            }
        });
        LOG.info(format!(
            "Started temp file cleanup sweeper (every {}s, TTL {}s)",
            self.config.cleanup_interval.as_secs(),
            self.config.temp_ttl.as_secs()
        ));
    }

    /// Twitch breakages usually end on their side, so failed clips are tried again.
    async fn replay_failed_clips(&self) {
        let mut requeued = 0;
        for request_id in self.db.recent_failed_clips().await {
            if self.db.requeue_for_retry(&request_id, 0.0).await {
                requeued += 1;
            }
        }
        if requeued > 0 {
            LOG.info(format!("[ReplaySweep] re-queued {requeued} failed clip(s)"));
        }
    }

    /// Fails the requests that have been in work too long, and returns how many.
    pub async fn reset_stuck(self: &Arc<Self>) -> usize {
        let now = db::now();
        let threshold = now.checked_sub(STUCK_AFTER).unwrap_or(now);
        match self.db.reset_stuck(threshold).await {
            Ok(ids) => {
                if !ids.is_empty() {
                    LOG.info(format!("Reset {} stuck processing requests: {ids:?}", ids.len()));
                    if !self.workers().0 {
                        self.start_workers();
                        LOG.info("Restarted worker thread after resetting stuck requests");
                    }
                }
                ids.len()
            }
            Err(error) => {
                LOG.error(format!("Error resetting stuck processing requests: {error}"));
                0
            }
        }
    }
}

/// Clips and frames are kept for retries. Nothing else ever removes them.
fn remove_old_files(workshop: &Workshop, ttl: Duration) -> usize {
    let mut removed = 0;
    for (folder, extension) in [(workshop.folder.clone(), "mp4"), (workshop.frames(), "jpg")] {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            let stale = path.extension().is_some_and(|found| found == extension)
                && entry
                    .metadata()
                    .and_then(|metadata| metadata.modified())
                    .ok()
                    .and_then(|modified| modified.elapsed().ok())
                    .is_some_and(|age| age > ttl);
            if !stale {
                continue;
            }
            match std::fs::remove_file(&path) {
                Ok(()) => removed += 1,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => LOG
                    .warning(format!("[TempCleanup] failed to remove {}: {error}", path.display())),
            }
        }
    }
    removed
}
