//! Checks a range of dates against Valve and optionally writes the results. Runs inside the dota
//! container, which has the addresses and the database secret:
//!
//! ```text
//! verify-matches --since 2026-09-02 --until 2026-10-21              # only report
//! verify-matches --since 2026-09-02 --until 2026-10-21 --apply --log /tmp/v.jsonl
//! ```
//!
//! Only matches that were not checked yet are read, so a run that stopped can be repeated.

use std::error::Error;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::process::ExitCode;
use std::time::Duration;

use dotabod_common::database::Database;
use dotabod_common::socket_client::SocketClient;
use dotabod_common::{log, time};
use dotabod_dota::verification::Backfill;
use serde_json::json;

struct Options {
    since: String,
    until: String,
    apply: bool,
    unresolved_only: bool,
    spacing: Duration,
    log: Option<File>,
}

fn read_options(mut args: impl Iterator<Item = String>) -> Result<Options, Box<dyn Error>> {
    let (mut since, mut until) = (None, None);
    let mut options = Options {
        since: String::new(),
        until: String::new(),
        apply: false,
        unresolved_only: false,
        spacing: Duration::from_millis(500),
        log: None,
    };
    while let Some(arg) = args.next() {
        // Both `--since x` and `--since=x`.
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name.to_owned(), Some(value.to_owned())),
            None => (arg, None),
        };
        let mut value =
            || inline.clone().or_else(|| args.next()).ok_or(format!("{name} needs a value"));
        match name.as_str() {
            "--apply" => options.apply = true,
            "--unresolved-only" => options.unresolved_only = true,
            "--since" => since = Some(value()?),
            "--until" => until = Some(value()?),
            "--spacing-ms" => options.spacing = Duration::from_millis(value()?.parse()?),
            "--log" => {
                options.log = Some(OpenOptions::new().create(true).append(true).open(value()?)?);
            }
            _ => return Err(format!("Unknown option {name}").into()),
        }
    }
    let (Some(since), Some(until)) = (since, until) else {
        return Err("Pass --since and --until (ISO dates)".into());
    };
    let day = |text: &str| time::parse(text).map(time::iso).ok_or(format!("Invalid date {text}"));
    options.since = day(&since)?;
    options.until = day(&until)?;
    Ok(options)
}

async fn run() -> Result<(), Box<dyn Error>> {
    let mut options = read_options(std::env::args().skip(1))?;
    let env = |name: &str| std::env::var(name).map_err(|_| format!("{name} is not set"));
    let database = Database::new(&env("DB_URL")?, &env("DB_SECRET")?)?;
    let (steam, _events) = SocketClient::connect(&format!("ws://{}:5035", env("HOST_STEAM")?));
    let backfill = Backfill {
        database: &database,
        steam: &steam,
        since: options.since,
        until: options.until,
        unresolved_only: options.unresolved_only,
        apply: options.apply,
        spacing: options.spacing,
        retry_after: Duration::from_secs(30),
    };
    let mut failed = None;
    let counts = backfill
        .run(|decision| {
            if let Some(file) = &mut options.log {
                failed = writeln!(file, "{decision}").err().or(failed.take());
            }
        })
        .await?;
    if let Some(error) = failed {
        return Err(error.into());
    }
    let message = if options.apply {
        "[VERIFY] Backfill applied"
    } else {
        "[VERIFY] Backfill dry run (pass --apply to write)"
    };
    log::info(message, json!(counts));
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            log::error("[VERIFY] Backfill failed", json!({ "error": error.to_string() }));
            ExitCode::FAILURE
        }
    }
}
