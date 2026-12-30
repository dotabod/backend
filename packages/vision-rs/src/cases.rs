//! Compares recognition with what Python did with the same made-up screens. `data` is
//! written by `packages/clip-processor-py/tests/port_cases/record.py`.

use std::fs::File;
use std::io::BufReader;
use std::path::PathBuf;

use serde::Serialize;
use serde_json::{json, Value};

use crate::glyphs::RankReader;
use crate::ops::correlate::{Correlator, Method, Portrait};
use crate::ops::{color, filter, resize, warp};
use crate::{screens, text};
use crate::{HeroInfo, Image, Recognizer, Settings, Templates};

fn path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data").join(name)
}

fn cases(name: &str) -> Value {
    let file = File::open(path(name)).expect("the case file");
    serde_json::from_reader(BufReader::new(file)).expect("JSON")
}

/// A PNG as `cv2.imread` returns it: BGR, or one channel.
fn image(name: &str) -> Image {
    let file = BufReader::new(File::open(path(name)).expect("the image"));
    let mut reader = png::Decoder::new(file).read_info().expect("a PNG");
    let mut data = vec![0; reader.output_buffer_size().expect("a size")];
    let info = reader.next_frame(&mut data).expect("pixels");
    let channels = match info.color_type {
        png::ColorType::Grayscale => 1,
        png::ColorType::Rgb => 3,
        other => panic!("{name}: {other:?}"),
    };
    if channels == 3 {
        data.as_chunks_mut::<3>().0.iter_mut().for_each(|pixel| pixel.swap(0, 2));
    }
    Image::from_raw(info.width as usize, info.height as usize, channels, data).expect("a size")
}

fn list(value: &Value) -> &[Value] {
    value.as_array().expect("a list")
}

fn str(value: &Value) -> &str {
    value.as_str().expect("a string")
}

fn int(value: &Value) -> i64 {
    value.as_i64().expect("a number")
}

fn float(value: &Value) -> f64 {
    value.as_f64().expect("a number")
}

/// Adds to `found` where `actual` differs from `expected`. Scores may differ a little.
fn differences(expected: &Value, actual: &Value, at: &str, found: &mut Vec<String>) {
    match (expected, actual) {
        (Value::Object(a), Value::Object(b)) if a.len() == b.len() => {
            for (key, value) in a {
                let other = b.get(key).unwrap_or(&Value::Null);
                differences(value, other, &format!("{at}.{key}"), found);
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (i, (a, b)) in a.iter().zip(b).enumerate() {
                differences(a, b, &format!("{at}[{i}]"), found);
            }
        }
        (Value::Number(a), Value::Number(b)) if a.is_f64() || b.is_f64() => {
            if (a.as_f64().unwrap_or(f64::NAN) - b.as_f64().unwrap_or(f64::NAN)).abs() > 0.0005 {
                found.push(format!("{at}: {a} != {b}"));
            }
        }
        _ if expected != actual => found.push(format!("{at}: {expected} != {actual}")),
        _ => {}
    }
}

#[track_caller]
fn assert_none(found: Vec<String>) {
    let shown = found.iter().take(30).cloned().collect::<Vec<_>>().join("\n");
    assert!(found.is_empty(), "{} differences:\n{shown}", found.len());
}

fn check(expected: &Value, actual: &impl Serialize, at: &str, found: &mut Vec<String>) {
    let actual = serde_json::to_value(actual).expect("JSON");
    differences(expected, &actual, at, found);
}

#[test]
fn image_operations_give_the_pixels_of_opencv() {
    let cases = cases("ops.json");
    let mut found = Vec::new();
    for case in list(&cases["images"]) {
        let op = str(&case["op"]);
        let source = image(str(&case["input"]));
        let expected = image(str(&case["output"]));
        let (width, height) = (expected.width(), expected.height());
        let actual = match op {
            "resize_linear" => resize::linear(&source, width, height),
            "resize_cubic" => resize::cubic_scaled(&source, int(&case["factor"]) as usize),
            "resize_lanczos4" => resize::lanczos4(&source, width, height),
            "gaussian5" => filter::gaussian5(&source),
            "gray" => color::gray(&source),
            "adjust_levels" => color::adjust_levels(&source),
            "threshold" => color::threshold(&source, 150, false),
            "threshold_inverted" => color::threshold(&source, 150, true),
            "invert" => color::invert(&source),
            "brighten" => color::brighten(&source),
            "hsv" => {
                let data = source.data().as_chunks::<3>().0.iter();
                let data = data.flat_map(|p| color::hsv(p[0], p[1], p[2])).collect();
                Image::from_raw(width, height, 3, data).expect("a size")
            }
            "lab_round_trip" => color::lab_round_trip(&source),
            "warp_perspective" => {
                let points = |value: &Value| -> [[f32; 2]; 4] {
                    std::array::from_fn(|i| {
                        [float(&value[i][0]) as f32, float(&value[i][1]) as f32]
                    })
                };
                let matrix =
                    warp::perspective_transform(points(&case["quad"]), points(&case["corners"]));
                for (a, b) in matrix.iter().zip(list(&case["matrix"])) {
                    assert!((a - float(b)).abs() < 1e-9, "matrix {a} != {b}");
                }
                warp::warp_perspective(&source, &matrix, width, height)
            }
            other => panic!("unknown operation {other}"),
        };
        let wrong: Vec<i32> = actual
            .data()
            .iter()
            .zip(expected.data())
            .filter(|(a, b)| a != b)
            .map(|(&a, &b)| i32::from(a) - i32::from(b))
            .collect();
        if actual.data().len() != expected.data().len() || !wrong.is_empty() {
            let most = wrong.iter().map(|d| d.abs()).max().unwrap_or(0);
            // The data was recorded on x86. On ARM, OpenCV fuses the multiplications of
            // the cubic resize, which rounds a few values the other way.
            if cfg!(target_arch = "aarch64")
                && op == "resize_cubic"
                && most == 1
                && wrong.len() <= 4
            {
                continue;
            }
            found.push(format!(
                "{op} {}: {} of {} values differ by up to {most}",
                str(&case["input"]),
                wrong.len(),
                expected.data().len(),
            ));
        }
    }

    for case in list(&cases["gaussian_float"]) {
        let source = image(str(&case["input"]));
        let values: Vec<f32> = source.data().iter().map(|&v| f32::from(v)).collect();
        let sigma = float(&case["sigma"]);
        let actual = filter::gaussian_float(&values, source.width(), source.height(), sigma);
        let worst = actual
            .iter()
            .zip(list(&case["output"]))
            .map(|(&a, b)| (f64::from(a) - float(b)).abs())
            .fold(0.0, f64::max);
        if worst > 1e-3 {
            found.push(format!("gaussian_float {}: off by {worst}", str(&case["input"])));
        }
    }
    assert_none(found);
}

#[test]
fn portrait_scores_are_those_of_match_template() {
    let cases = cases("ops.json");
    let correlator = Correlator::new();
    let mut scratch = correlator.scratch();
    let mut found = Vec::new();
    for case in list(&cases["match"]) {
        let icon = image(str(&case["icon"]));
        let portrait = image(str(&case["portrait"]));
        for (method, name) in
            [(Method::Correlation, "correlation"), (Method::Coefficient, "coefficient")]
        {
            let slot = correlator.slot(&icon, method, &mut scratch);
            let portrait = Portrait::new(portrait.clone(), method);
            let mut actual = 0.0;
            correlator.scores(&portrait, &[&slot], &mut scratch, |_, score| actual = score);
            let expected = float(&case[name]);
            if (actual - expected).abs() > 1e-4 {
                found.push(format!(
                    "{name} of {} in {}: {expected} != {actual}",
                    str(&case["icon"]),
                    str(&case["portrait"]),
                ));
            }
        }
    }
    assert_none(found);
}

#[test]
fn rank_glyphs_are_drawn_as_pillow_draws_them() {
    let cases = cases("glyphs.json");
    let reader = RankReader::new(Settings::default().rank_font_size).expect("the font");
    let mut found = Vec::new();
    let glyphs = reader.glyphs();
    assert_eq!(glyphs.len(), list(&cases["templates"]).len());
    for ((patch, dx, dy, advance), case) in glyphs.into_iter().zip(list(&cases["templates"])) {
        let text = str(&case["text"]);
        let expected = image(str(&case["patch"]));
        let actual: Vec<u8> = patch.values.iter().map(|&v| (v * 255.0).round() as u8).collect();
        let shape = (patch.width, patch.height, dx, dy, advance);
        let wanted = (
            expected.width(),
            expected.height(),
            int(&case["dx"]),
            int(&case["dy"]),
            float(&case["advance"]),
        );
        if shape != wanted {
            found.push(format!("{text}: {wanted:?} != {shape:?}"));
        } else if actual != expected.data() {
            let pairs = actual.iter().zip(expected.data());
            let wrong: Vec<i32> = pairs
                .filter(|(a, b)| a != b)
                .map(|(&a, &b)| (i32::from(a) - i32::from(b)).abs())
                .collect();
            let most = wrong.iter().max().copied().unwrap_or(0);
            found.push(format!("{text}: {} pixels differ by up to {most}", wrong.len()));
        }
    }
    assert_eq!(reader.space_advance(), float(&cases["space"]));

    for case in list(&cases["reads"]) {
        let frame = image(str(&case["image"]));
        let b = &case["box"];
        let area = (int(&b[0]), int(&b[1]), int(&b[2]), int(&b[3]));
        let at = format!("{} {}", str(&case["image"]), str(&case["label"]));
        check(&case["rank"], &reader.read(&frame, area), &at, &mut found);
    }
    assert_none(found);
}

#[test]
fn texts_are_understood_as_python_does() {
    let cases = cases("text.json");
    let mut found = Vec::new();
    let minimum = Settings::default().rank_min_confidence;
    for case in list(&cases["top_bar_ranks"]) {
        let read = str(&case["text"]);
        let confidence = float(&case["confidence"]);
        let at = format!("{read:?} at {confidence}");
        check(&case["rank"], &text::top_bar_rank(read, confidence, minimum), &at, &mut found);
    }
    for case in list(&cases["banner_ranks"]) {
        let first = str(&case["first"]);
        let second = case["second"].as_str().unwrap_or(first);
        let read = text::read_banner(first, || Some(second.to_owned()));
        let at = format!("{first:?} {second:?}");
        check(&case["rank"], &read.as_ref().map(|r| r.0), &at, &mut found);
        if let Some((_, shown)) = read {
            check(&case["text"], &shown, &at, &mut found);
        }
    }
    for case in list(&cases["names"]) {
        let name = str(&case["text"]);
        let at = format!("{name:?}");
        check(&case["cleaned"], &text::clean_name(name), &at, &mut found);
        check(&case["plausible"], &text::is_plausible_name(name), &at, &mut found);
        check(&case["noise"], &text::is_noise(name), &at, &mut found);
    }
    let settings = Settings::default();
    for case in list(&cases["boxes"]) {
        let (width, height) = (int(&case["width"]) as usize, int(&case["height"]) as usize);
        let at = format!("boxes of {width}x{height}");
        check(&case["cards"], &screens::card_boxes(&settings, width, height), &at, &mut found);
        let names = screens::name_boxes(&settings, width, height);
        check(&case["top_bar_names"], &names, &at, &mut found);
        let ranks = screens::rank_boxes(&settings, width, height);
        check(&case["top_bar_ranks"], &ranks, &at, &mut found);
    }
    assert_none(found);
}

fn recognizer(heroes: &Value) -> Recognizer {
    let settings = Settings::default();
    let mut templates = Templates::new(&settings);
    for hero in list(heroes) {
        let key = templates.add_hero(HeroInfo {
            id: int(&hero["id"]),
            name: Some(str(&hero["name"]).to_owned()),
            localized_name: Some(str(&hero["localized_name"]).to_owned()),
        });
        let variants = list(&hero["variants"]);
        for variant in variants {
            templates.add_variant(key, str(&variant["variant"]), &image(str(&variant["file"])));
        }
        let mut files: Vec<&str> = variants.iter().map(|v| str(&v["file"])).collect();
        files.sort_unstable();
        for file in files {
            templates.add_portrait(key, &image(file));
        }
    }
    Recognizer::new(settings, templates)
}

/// The screens of `screens.json` by name, resized like the service does.
fn screen(cases: &Value, name: &str) -> Image {
    let case = list(&cases["screens"]).iter().find(|s| s["name"] == name).expect("a screen");
    let frame = image(str(&case["image"]));
    if case["resize"] == true {
        frame.resize_lanczos4(1920, 1080)
    } else {
        frame
    }
}

#[test]
fn screens_are_read_as_python_reads_them() {
    let cases = cases("screens.json");
    let recognizer = recognizer(&cases["heroes"]);
    let mut found = Vec::new();
    for case in list(&cases["screens"]) {
        let name = str(&case["name"]);
        let frame = screen(&cases, name);
        let heroes = recognizer.heroes(&frame, false);
        check(&case["color_bars"], &bars(&recognizer, &frame), name, &mut found);
        check(&case["heroes"], &heroes, &format!("{name} heroes"), &mut found);
        check(&case["players"], &crate::players(&heroes), &format!("{name} players"), &mut found);
        let valid = crate::is_valid_hud(&heroes, 0.75, 8);
        check(&case["valid_hud"], &valid, &format!("{name} valid_hud"), &mut found);
        let captains = match recognizer.captains(&frame) {
            Some(captains) => serde_json::to_value(captains).expect("JSON"),
            None => json!({}),
        };
        check(&case["captains"], &captains, &format!("{name} captains"), &mut found);
        let (names, layout) = recognizer.draft_names(&frame);
        let names = json!({ "names": names, "layout": layout });
        check(&case["draft_names"], &names, &format!("{name} draft_names"), &mut found);
        let draft = recognizer.draft(&frame, false);
        check(&case["draft"], &draft, &format!("{name} draft"), &mut found);
        let pick = recognizer.pick_screen(&frame);
        check(&case["pick_screen"], &pick, &format!("{name} pick_screen"), &mut found);
        let in_game = recognizer.in_game(&frame);
        check(&case["in_game"], &in_game, &format!("{name} in_game"), &mut found);
        let preparing = recognizer.is_preparing_screen(&frame);
        check(&case["preparing"], &preparing, &format!("{name} preparing"), &mut found);
    }
    assert_none(found);
}

fn bars(recognizer: &Recognizer, frame: &Image) -> Value {
    let bars = recognizer.color_bars(frame);
    json!({ "match_score": bars.match_score, "colors": bars.colors })
}

#[test]
fn frames_are_chosen_and_rescanned_as_in_python() {
    let cases = cases("screens.json");
    let recognizer = recognizer(&cases["heroes"]);
    let mut found = Vec::new();
    for case in list(&cases["debug"]) {
        let name = str(&case["screen"]);
        let heroes = recognizer.heroes(&screen(&cases, name), true);
        check(&case["heroes"], &heroes, &format!("{name} debug"), &mut found);
    }
    for case in list(&cases["best_frame"]) {
        let names = list(&case["screens"]);
        let best = recognizer.best_frame(names.len(), |i| Some(screen(&cases, str(&names[i]))));
        let at = format!("best of {}", case["screens"]);
        let index = best.index.map_or(-1, |i| i as i64);
        check(&case["frame_index"], &index, &at, &mut found);
        check(&case["match_score"], &best.match_score, &at, &mut found);
        check(&case["colors"], &best.colors, &at, &mut found);
    }
    for case in list(&cases["rescan"]) {
        let debug = case["debug"] == true;
        let first = recognizer.heroes(&screen(&cases, str(&case["screen"])), debug);
        let extra = list(&case["extra"]).iter().map(|name| screen(&cases, str(name)));
        let heroes = recognizer.rescan(first, extra, debug);
        let at = format!("rescan of {} with {} {debug}", case["screen"], case["extra"]);
        check(&case["heroes"], &heroes, &at, &mut found);
    }
    assert_none(found);
}
