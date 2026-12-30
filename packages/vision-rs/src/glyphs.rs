//! Reads the rank badges by drawing Valve's font and comparing pixels, which is
//! `glyph_matcher.py` and `_read_rank_font_exact`. Glyphs are placed as Pillow places them.

use freetype::face::LoadFlag;
use freetype::Library;

use crate::ops::{color, filter};
use crate::Image;

const FONT: &[u8] = include_bytes!("../../clip-processor-py/src/radiance-regular.otf");

const LABELS: [&str; 4] = ["Rank", "Rank:", "Ранг", "Ранг:"];
const MIN_ANCHOR: f64 = 0.62;
const MIN_GLYPH: f64 = 0.70;
const GROUPED_MIN_GLYPH: f64 = 0.80;
/// The rank boxes are inset to dodge the medal, which cuts the text at both ends.
const PAD_LEFT: usize = 14;
const PAD_RIGHT: usize = 22;
const PAD_VERTICAL: usize = 8;
const JITTER: i64 = 2;

/// A picture of one channel with values from 0 to 1.
pub struct Plane {
    pub width: usize,
    pub height: usize,
    pub values: Vec<f32>,
}

impl Plane {
    fn row(&self, y: usize) -> &[f32] {
        &self.values[y * self.width..(y + 1) * self.width]
    }

    fn crop(&self, x0: usize, y0: usize, x1: usize, y1: usize) -> Plane {
        let (width, height) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
        let mut values = Vec::with_capacity(width * height);
        for y in y0..y0 + height {
            values.extend_from_slice(&self.row(y)[x0..x0 + width]);
        }
        Plane { width, height, values }
    }
}

/// The ink of a text and where it starts, counted from the pen.
struct Glyph {
    patch: Plane,
    dx: i64,
    dy: i64,
}

/// Everything that is drawn from the font, so that the font is needed only once.
pub struct RankReader {
    labels: Vec<Glyph>,
    /// The advance of each label and the space after it.
    label_advances: Vec<f64>,
    digits: Vec<(Glyph, f64)>,
    space_advance: f64,
}

impl RankReader {
    pub fn new(size: i64) -> Result<Self, freetype::Error> {
        let library = Library::init()?;
        let face = library.new_memory_face(FONT.to_vec(), 0)?;
        let size = u32::try_from(size).unwrap_or(0);
        face.set_pixel_sizes(size, size)?;
        let ascender = face.size_metrics().map_or(0, |metrics| metrics.ascender);
        let ascender = pixels(ascender);

        // Advances are not hinted, as the shaping library reads them, in 64ths of a pixel.
        let advance = |text: &str| -> Result<i64, freetype::Error> {
            let mut sum = 0;
            for character in text.chars() {
                face.load_char(character as usize, LoadFlag::NO_HINTING)?;
                sum += (face.glyph().linear_hori_advance() + (1 << 9)) >> 10;
            }
            Ok(sum)
        };
        let draw = |text: &str| -> Result<Glyph, freetype::Error> {
            // Ink relative to the pen, as (x, y, value).
            let mut ink: Vec<(i64, i64, u8)> = Vec::new();
            let mut pen = 0;
            for character in text.chars() {
                face.load_char(character as usize, LoadFlag::RENDER)?;
                let slot = face.glyph();
                let bitmap = slot.bitmap();
                let left = pixels(pen) + i64::from(slot.bitmap_left());
                let top = ascender - i64::from(slot.bitmap_top());
                for y in 0..bitmap.rows() {
                    for x in 0..bitmap.width() {
                        let value = bitmap.buffer()[(y * bitmap.pitch() + x) as usize];
                        if value > 0 {
                            ink.push((left + i64::from(x), top + i64::from(y), value));
                        }
                    }
                }
                pen += advance(character.encode_utf8(&mut [0; 4]))?;
            }
            Ok(tight(&ink))
        };

        let labels = LABELS.iter().map(|label| draw(label)).collect::<Result<_, _>>()?;
        let label_advances = LABELS
            .iter()
            .map(|label| advance(&format!("{label} ")).map(|a| a as f64 / 64.0))
            .collect::<Result<_, _>>()?;
        let digits = "0123456789"
            .chars()
            .map(|digit| {
                let digit = digit.to_string();
                Ok((draw(&digit)?, advance(&digit)? as f64 / 64.0))
            })
            .collect::<Result<_, freetype::Error>>()?;
        let space_advance = advance(" ")? as f64 / 64.0;
        Ok(Self { labels, label_advances, digits, space_advance })
    }

    /// Every template with its offset and advance, for the tests.
    #[cfg(test)]
    pub fn glyphs(&self) -> Vec<(&Plane, i64, i64, f64)> {
        let labels = self.labels.iter().zip(self.label_advances.iter().copied());
        labels
            .chain(self.digits.iter().map(|(glyph, advance)| (glyph, *advance)))
            .map(|(glyph, advance)| (&glyph.patch, glyph.dx, glyph.dy, advance))
            .collect()
    }

    #[cfg(test)]
    pub fn space_advance(&self) -> f64 {
        self.space_advance
    }

    /// The rank in the box of `frame`, or `None`. A missing rank is better than a wrong one,
    /// because it reaches chat unchecked.
    pub fn read(&self, frame: &Image, (x1, y1, x2, y2): (i64, i64, i64, i64)) -> Option<u32> {
        let (width, height) = (frame.width() as i64, frame.height() as i64);
        let left = (x1 - PAD_LEFT as i64).max(0);
        let top = (y1 - PAD_VERTICAL as i64).max(0);
        let right = (x2 + PAD_RIGHT as i64).min(width);
        let bottom = (y2 + PAD_VERTICAL as i64).min(height);
        if right <= left || bottom <= top {
            return None;
        }
        let area = frame.crop(
            left as usize,
            top as usize,
            (right - left) as usize,
            (bottom - top) as usize,
        );
        let band = text_signal(&area);
        // A blank badge has no rank, and trailing padding is not worth searching. The margin
        // of four pixels helps to line the glyphs up.
        let mut last = None;
        for y in 0..band.height {
            for (x, &value) in band.row(y).iter().enumerate() {
                if value != 0.0 {
                    let (column, _) = last.unwrap_or((0, 0));
                    last = Some((x.max(column), y));
                }
            }
        }
        let (column, row) = last?;
        let band = band.crop(0, 0, (column + 5).min(band.width), (row + 5).min(band.height));

        let mut best: Option<(u32, f64)> = None;
        for (label, advance) in self.labels.iter().zip(&self.label_advances) {
            // A label that does not fit in the band ends the reading, as it does in Python.
            let (anchor, x, y) = best_match(&band, &label.patch)?;
            if anchor < MIN_ANCHOR {
                continue;
            }
            let pen = (x as i64 - label.dx) as f64 + advance;
            let baseline = y as i64 - label.dy;

            // Four digits are drawn as "3 761". Such a run is only there for a four-digit
            // rank, and preferring it avoids reading 2726 as 2.
            let (grouped, lowest) =
                self.read_digits(&band, pen, baseline, 4, Some((1, self.space_advance)));
            let grouped_value = grouped.iter().fold(0, |value, &d| value * 10 + d);
            let (candidate, score) = if grouped.len() == 4
                && grouped[0] != 0
                && lowest >= GROUPED_MIN_GLYPH
                && (1000..=5000).contains(&grouped_value)
            {
                (grouped_value, lowest + anchor)
            } else {
                let (plain, lowest) = self.read_digits(&band, pen, baseline, 3, None);
                if plain.iter().all(|&d| d == 0) {
                    continue;
                }
                (plain.iter().fold(0, |value, &d| value * 10 + d), lowest + anchor)
            };
            if (1..=5000).contains(&candidate) && best.is_none_or(|(_, held)| score > held) {
                best = Some((candidate, score));
            }
        }
        best.map(|(rank, _)| rank)
    }

    /// Up to `count` digits from the pen on, and the lowest of their scores. `gap` is extra
    /// advance before one of them.
    fn read_digits(
        &self,
        band: &Plane,
        mut pen: f64,
        baseline: i64,
        count: usize,
        gap: Option<(usize, f64)>,
    ) -> (Vec<u32>, f64) {
        let mut digits = Vec::new();
        let mut lowest = f64::INFINITY;
        for index in 0..count {
            if let Some((_, extra)) = gap.filter(|&(at, _)| at == index) {
                pen += extra;
            }
            let Some((score, digit, dx)) = self.match_digit(band, pen, baseline) else {
                break;
            };
            // A glyph found far from the pen usually belongs to something beside the text.
            if score < MIN_GLYPH || dx.abs() > JITTER {
                break;
            }
            digits.push(digit);
            lowest = lowest.min(score);
            pen += dx as f64 + self.digits[digit as usize].1;
        }
        (digits, lowest)
    }

    /// The digit that fits best at the pen: score, digit and how far it is off.
    fn match_digit(&self, band: &Plane, pen: f64, baseline: i64) -> Option<(f64, u32, i64)> {
        let mut best: Option<(f64, u32, i64)> = None;
        for (digit, (glyph, _)) in (0..).zip(&self.digits) {
            let x = (pen + glyph.dx as f64).round_ties_even() as i64;
            let y = baseline + glyph.dy;
            let x0 = (x - JITTER).max(0) as usize;
            let y0 = (y - JITTER).max(0) as usize;
            let x1 = (x + glyph.patch.width as i64 + JITTER).clamp(0, band.width as i64) as usize;
            let y1 = (y + glyph.patch.height as i64 + JITTER).clamp(0, band.height as i64) as usize;
            let window = band.crop(x0.min(x1), y0.min(y1), x1, y1);
            let Some((score, at, _)) = best_match(&window, &glyph.patch) else {
                continue;
            };
            if best.is_none_or(|(held, _, _)| score > held) {
                best = Some((score, digit, (at + x0) as i64 - x));
            }
        }
        best
    }
}

/// Rounds 64ths of a pixel to pixels, like Pillow's `PIXEL`.
fn pixels(value: i64) -> i64 {
    (value + 32) >> 6
}

/// Crops the ink that is more than faint, as `GlyphMatcher.template` does.
fn tight(ink: &[(i64, i64, u8)]) -> Glyph {
    // Overlapping glyphs add up as in Pillow.
    let x_min = ink.iter().map(|p| p.0).min().unwrap_or(0);
    let y_min = ink.iter().map(|p| p.1).min().unwrap_or(0);
    let width = (ink.iter().map(|p| p.0).max().unwrap_or(0) - x_min + 1) as usize;
    let height = (ink.iter().map(|p| p.1).max().unwrap_or(0) - y_min + 1) as usize;
    let mut canvas = vec![0u8; width * height];
    for &(x, y, value) in ink {
        let target = &mut canvas[(y - y_min) as usize * width + (x - x_min) as usize];
        *target = if *target > 0 {
            let product = u32::from(*target) * u32::from(255 - value) + 128;
            (u32::from(value) + (((product >> 8) + product) >> 8)).min(255) as u8
        } else {
            value
        };
    }
    // 11 of 255 is the first value above 0.04.
    let (mut left, mut top, mut right, mut bottom) = (width, height, 0, 0);
    for y in 0..height {
        for x in 0..width {
            if canvas[y * width + x] > 10 {
                (left, top) = (left.min(x), top.min(y));
                (right, bottom) = (right.max(x + 1), bottom.max(y + 1));
            }
        }
    }
    let mut values = Vec::new();
    for y in top..bottom {
        let row = &canvas[y * width + left.min(right)..y * width + right];
        values.extend(row.iter().map(|&v| f32::from(v) / 255.0));
    }
    let patch =
        Plane { width: right.saturating_sub(left), height: bottom.saturating_sub(top), values };
    Glyph { patch, dx: x_min + left as i64, dy: y_min + top as i64 }
}

/// Takes slowly changing background away from text, so that a gradient plate does not
/// matter. `area` is BGR.
pub fn text_signal(area: &Image) -> Plane {
    let gray = color::gray(area);
    let (width, height) = (gray.width(), gray.height());
    let mut values: Vec<f32> = gray.data().iter().map(|&v| f32::from(v)).collect();
    let background = filter::gaussian_float(&values, width, height, 4.0);
    for (value, background) in values.iter_mut().zip(&background) {
        *value = (*value - background).max(0.0);
        // Rounding leaves tiny rests on a flat plate, which would look like a perfect label.
        if *value < 1e-4 {
            *value = 0.0;
        }
    }
    let scale = values.iter().fold(0.0f32, |max, &v| max.max(v)) + 1e-6;
    for value in &mut values {
        *value /= scale;
    }
    Plane { width, height, values }
}

/// `TM_CCOEFF_NORMED`: the best score and where it is, or `None` when the patch is larger
/// than the image.
pub fn best_match(image: &Plane, patch: &Plane) -> Option<(f64, usize, usize)> {
    if patch.width > image.width || patch.height > image.height || patch.values.is_empty() {
        return None;
    }
    let area = patch.values.len() as f64;
    let mean = patch.values.iter().map(|&v| f64::from(v)).sum::<f64>() / area;
    let centered: Vec<f64> = patch.values.iter().map(|&v| f64::from(v) - mean).collect();
    let norm = centered.iter().map(|v| v * v).sum::<f64>().sqrt();

    let mut best = (f32::MIN, 0, 0);
    for y in 0..=image.height - patch.height {
        for x in 0..=image.width - patch.width {
            let mut product = 0.0;
            let mut sum = 0.0;
            let mut square = 0.0;
            for (row, weights) in centered.chunks_exact(patch.width).enumerate() {
                let pixels = &image.row(y + row)[x..x + patch.width];
                for (&pixel, &weight) in pixels.iter().zip(weights) {
                    let pixel = f64::from(pixel);
                    product += pixel * weight;
                    sum += pixel;
                    square += pixel * pixel;
                }
            }
            let score = if norm == 0.0 {
                1.0
            } else {
                let spread = (square - sum * sum / area).max(0.0);
                let negligible = 0.5f64.min(10.0 * f64::from(f32::EPSILON) * square);
                let limit = if spread <= negligible { 0.0 } else { spread.sqrt() * norm };
                if product.abs() < limit {
                    product / limit
                } else if product.abs() < limit * 1.125 {
                    product.signum()
                } else {
                    0.0
                }
            };
            if score as f32 > best.0 {
                best = (score as f32, x, y);
            }
        }
    }
    Some((f64::from(best.0), best.1, best.2))
}
