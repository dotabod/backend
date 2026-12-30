//! Times recognition with the portraits and screens that
//! `packages/clip-processor-py/tests/port_cases/bench.py` writes into a folder.
//!
//!     cargo run --release --example bench -- <folder>

use std::error::Error;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::time::Instant;

use dotabod_vision::{HeroInfo, Image, Recognizer, Settings, Templates};

const ROUNDS: u32 = 10;

fn image(path: &Path) -> Result<Image, Box<dyn Error>> {
    let mut reader = png::Decoder::new(BufReader::new(File::open(path)?)).read_info()?;
    let mut data = vec![0; reader.output_buffer_size().ok_or("too large")?];
    let info = reader.next_frame(&mut data)?;
    data.as_chunks_mut::<3>().0.iter_mut().for_each(|pixel| pixel.swap(0, 2));
    let image = Image::from_raw(info.width as usize, info.height as usize, 3, data);
    Ok(image.ok_or("not a colour image")?)
}

fn templates(folder: &Path, settings: &Settings) -> Result<Templates, Box<dyn Error>> {
    let file = File::open(folder.join("assets/dota_heroes/hero_data.json"))?;
    let heroes: serde_json::Value = serde_json::from_reader(BufReader::new(file))?;
    let mut templates = Templates::new(settings);
    for hero in heroes.as_array().ok_or("not a list")? {
        let key = templates.add_hero(HeroInfo {
            id: hero["id"].as_i64().ok_or("no id")?,
            name: hero["name"].as_str().map(str::to_owned),
            localized_name: hero["localized_name"].as_str().map(str::to_owned),
        });
        for variant in hero["variants"].as_array().ok_or("no variants")? {
            let path = folder.join(variant["image_path"].as_str().ok_or("no path")?);
            let portrait = image(&path)?;
            templates.add_variant(key, variant["variant"].as_str().ok_or("no name")?, &portrait);
            templates.add_portrait(key, &portrait);
        }
    }
    Ok(templates)
}

/// CPU time of this process, from the ticks of 10 ms in `/proc`.
fn cpu_seconds() -> f64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let fields = stat.rsplit(')').next().unwrap_or_default().split_whitespace();
    let ticks: u64 = fields.skip(11).take(2).filter_map(|f| f.parse::<u64>().ok()).sum();
    ticks as f64 / 100.0
}

fn measure<T>(name: &str, mut function: impl FnMut() -> T) {
    function();
    let before = cpu_seconds();
    let mut walls: Vec<f64> = (0..ROUNDS)
        .map(|_| {
            let start = Instant::now();
            std::hint::black_box(function());
            start.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    let cpu = (cpu_seconds() - before) / f64::from(ROUNDS) * 1000.0;
    walls.sort_by(f64::total_cmp);
    let median = walls[walls.len() / 2];
    println!("{name:24} median {median:8.1} ms   cpu {cpu:8.1} ms");
}

fn memory(label: &str) {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let value = |key: &str| {
        let line = status.lines().find(|line| line.starts_with(key));
        let value = line.and_then(|line| line.split_whitespace().nth(1));
        value.and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) / 1024
    };
    println!("memory {label}: {} MB now, {} MB at most", value("VmRSS"), value("VmHWM"));
}

fn main() -> Result<(), Box<dyn Error>> {
    let folder = std::env::args().nth(1).ok_or("usage: bench <folder>")?;
    let folder = Path::new(&folder);
    memory("after start");
    // Every slot counts as weak, so that a rescan matches all ten.
    let settings = Settings { hero_confidence_threshold: 2.0, ..Settings::default() };
    let start = cpu_seconds();
    let templates = templates(folder, &settings)?;
    println!("loading portraits: cpu {:.0} ms", (cpu_seconds() - start) * 1000.0);
    memory("with portraits");
    let recognizer = Recognizer::new(settings, templates);

    let strategy = image(&folder.join("strategy.png"))?;
    let in_game = image(&folder.join("in_game.png"))?;
    let all_pick = image(&folder.join("all_pick.png"))?;
    let draft = image(&folder.join("draft.png"))?;

    let mut unbeatable = recognizer.heroes(&strategy, false);
    assert_eq!(unbeatable.len(), 10);
    unbeatable.iter_mut().for_each(|hero| hero.match_score = 1.5);

    measure("colour bars", || recognizer.color_bars(&strategy));
    measure("matching, strategy", || {
        recognizer.rescan(unbeatable.clone(), [strategy.clone()], false)
    });
    measure("strategy panel", || recognizer.heroes(&strategy, false));
    measure("matching, in game", || recognizer.in_game(&in_game));
    measure("draft", || assert!(recognizer.draft(&draft, false).is_some()));
    measure("all pick screen", || assert!(recognizer.pick_screen(&all_pick).is_some()));
    measure("preparing check", || recognizer.is_preparing_screen(&in_game));
    memory("after reading");
    Ok(())
}
