//! `cv2.resize` of 8-bit images.

use crate::Image;

#[derive(Clone, Copy, PartialEq)]
enum Filter {
    Linear,
    Cubic,
    Lanczos4,
}

/// Weights have 11 fraction bits.
const SCALE: f32 = 2048.0;

/// `INTER_LINEAR`, the default of `cv2.resize`.
pub fn linear(src: &Image, width: usize, height: usize) -> Image {
    let (scale_x, scale_y) = scales(src, width, height);
    // OpenCV averages the 2x2 blocks instead when both sides are exactly halved.
    if src.width() == 2 * width && src.height() == 2 * height {
        return halve(src);
    }
    resize(src, width, height, scale_x, scale_y, Filter::Linear)
}

/// `INTER_CUBIC` with `fx` and `fy` of `factor`.
pub fn cubic_scaled(src: &Image, factor: usize) -> Image {
    let scale = 1.0 / factor as f64;
    resize(src, src.width() * factor, src.height() * factor, scale, scale, Filter::Cubic)
}

/// `INTER_LANCZOS4`
pub fn lanczos4(src: &Image, width: usize, height: usize) -> Image {
    let (scale_x, scale_y) = scales(src, width, height);
    resize(src, width, height, scale_x, scale_y, Filter::Lanczos4)
}

/// Source pixels per destination pixel.
fn scales(src: &Image, width: usize, height: usize) -> (f64, f64) {
    let ratio = |to: usize, from: usize| 1.0 / (to as f64 / from as f64);
    (ratio(width, src.width()), ratio(height, src.height()))
}

fn halve(src: &Image) -> Image {
    let channels = src.channels();
    let mut out = Image::new(src.width() / 2, src.height() / 2, channels);
    for y in 0..out.height() {
        let (above, below) = (src.row(2 * y), src.row(2 * y + 1));
        for (x, pixel) in out.row_mut(y).chunks_exact_mut(channels).enumerate() {
            let left = 2 * x * channels;
            for (c, value) in pixel.iter_mut().enumerate() {
                let sum = u32::from(above[left + c])
                    + u32::from(above[left + c + channels])
                    + u32::from(below[left + c])
                    + u32::from(below[left + c + channels]);
                *value = ((sum + 2) >> 2) as u8;
            }
        }
    }
    out
}

/// Where each destination position reads from, and with which weights.
struct Axis {
    taps: usize,
    /// `taps` source positions for every destination position, clamped to the source.
    from: Vec<usize>,
    weights: Vec<i16>,
}

fn axis(len: usize, source: usize, scale: f64, filter: Filter, horizontal: bool) -> Axis {
    let taps = match filter {
        Filter::Linear => 2,
        Filter::Cubic => 4,
        Filter::Lanczos4 => 8,
    };
    let mut from = Vec::with_capacity(len * taps);
    let mut weights = Vec::with_capacity(len * taps);
    let mut coefficients = [0f32; 8];
    for i in 0..len {
        let mut f = ((i as f64 + 0.5) * scale - 0.5) as f32;
        let mut s = f.floor() as isize;
        f -= s as f32;
        // Only OpenCV's horizontal pass of the linear filter moves the outer samples.
        if horizontal && filter == Filter::Linear {
            if s < 0 {
                (f, s) = (0.0, 0);
            }
            if s >= source as isize - 1 {
                (f, s) = (0.0, source as isize - 1);
            }
        }
        match filter {
            Filter::Linear => coefficients[..2].copy_from_slice(&[1.0 - f, f]),
            Filter::Cubic => cubic_weights(f, &mut coefficients),
            Filter::Lanczos4 => lanczos_weights(f, &mut coefficients),
        }
        for (k, coefficient) in coefficients[..taps].iter().enumerate() {
            let at = s - (taps as isize / 2 - 1) + k as isize;
            from.push(at.clamp(0, source as isize - 1) as usize);
            weights.push((coefficient * SCALE).round_ties_even() as i16);
        }
    }
    Axis { taps, from, weights }
}

fn cubic_weights(x: f32, out: &mut [f32; 8]) {
    const A: f32 = -0.75;
    out[0] = ((A * (x + 1.0) - 5.0 * A) * (x + 1.0) + 8.0 * A) * (x + 1.0) - 4.0 * A;
    out[1] = ((A + 2.0) * x - (A + 3.0)) * x * x + 1.0;
    out[2] = ((A + 2.0) * (1.0 - x) - (A + 3.0)) * (1.0 - x) * (1.0 - x) + 1.0;
    out[3] = 1.0 - out[0] - out[1] - out[2];
}

fn lanczos_weights(x: f32, out: &mut [f32; 8]) {
    const S45: f64 = std::f64::consts::FRAC_1_SQRT_2;
    const TURNS: [[f64; 2]; 8] = [
        [1.0, 0.0],
        [-S45, -S45],
        [0.0, 1.0],
        [S45, -S45],
        [-1.0, 0.0],
        [S45, S45],
        [0.0, -1.0],
        [-S45, S45],
    ];
    let start = -f64::from(x + 3.0) * std::f64::consts::PI * 0.25;
    let (sin, cos) = (start.sin(), start.cos());
    let mut sum = 0f32;
    for (i, (value, turn)) in out.iter_mut().zip(TURNS).enumerate() {
        let distance = x + 3.0 - i as f32;
        *value = if distance.abs() >= 1e-6 {
            let y = -f64::from(distance) * std::f64::consts::PI * 0.25;
            ((turn[0] * sin + turn[1] * cos) / (y * y)) as f32
        } else {
            // Makes this the only weight that counts.
            1e30
        };
        sum += *value;
    }
    let sum = 1.0 / sum;
    for value in out {
        *value *= sum;
    }
}

fn resize(
    src: &Image,
    width: usize,
    height: usize,
    scale_x: f64,
    scale_y: f64,
    filter: Filter,
) -> Image {
    if (width, height) == (src.width(), src.height()) {
        return src.clone();
    }
    let channels = src.channels();
    let columns = axis(width, src.width(), scale_x, filter, true);
    let rows = axis(height, src.height(), scale_y, filter, false);
    let row_len = width * channels;
    let taps = rows.taps;
    // The horizontally filtered source rows that the current destination row uses.
    let mut lines = vec![0i32; row_len * taps];
    let mut held = [usize::MAX; 8];
    let mut out = Image::new(width, height, channels);
    for y in 0..height {
        let wanted = &rows.from[y * taps..(y + 1) * taps];
        let weights = &rows.weights[y * taps..(y + 1) * taps];
        for (k, &source_row) in wanted.iter().enumerate() {
            if held[k] == source_row {
                continue;
            }
            if let Some(other) = (k + 1..taps).find(|&other| held[other] == source_row) {
                lines.copy_within(other * row_len..(other + 1) * row_len, k * row_len);
            } else {
                let line = &mut lines[k * row_len..(k + 1) * row_len];
                match channels {
                    1 => horizontal::<1>(src.row(source_row), &columns, line),
                    _ => horizontal::<3>(src.row(source_row), &columns, line),
                }
            }
            held[k] = source_row;
        }
        vertical(&lines, weights, filter, out.row_mut(y));
    }
    out
}

fn horizontal<const C: usize>(row: &[u8], columns: &Axis, out: &mut [i32]) {
    let taps = columns.taps;
    let pixels = out.as_chunks_mut::<C>().0.iter_mut();
    for ((pixel, from), weights) in
        pixels.zip(columns.from.chunks_exact(taps)).zip(columns.weights.chunks_exact(taps))
    {
        let mut sums = [0i32; C];
        for (&x, &weight) in from.iter().zip(weights) {
            let source = &row[x * C..x * C + C];
            for c in 0..C {
                sums[c] += i32::from(source[c]) * i32::from(weight);
            }
        }
        pixel.copy_from_slice(&sums);
    }
}

fn vertical(lines: &[i32], weights: &[i16], filter: Filter, out: &mut [u8]) {
    let len = out.len();
    let line = |k: usize| &lines[k * len..(k + 1) * len];
    let fixed = |sum: i32| ((sum + (1 << 21)) >> 22).clamp(0, 255) as u8;
    match filter {
        Filter::Linear => {
            let (b0, b1) = (i32::from(weights[0]), i32::from(weights[1]));
            for ((value, &s0), &s1) in out.iter_mut().zip(line(0)).zip(line(1)) {
                let sum = ((b0 * (s0 >> 4)) >> 16) + ((b1 * (s1 >> 4)) >> 16) + 2;
                *value = (sum >> 2).clamp(0, 255) as u8;
            }
        }
        Filter::Cubic => {
            // OpenCV rounds in floating point eight values at a time, and in integers for
            // what is left of a row.
            let vectorized = len - len % 8;
            let b: [f32; 4] =
                std::array::from_fn(|k| f32::from(weights[k]) * (1.0 / (SCALE * SCALE)));
            let (l0, l1, l2, l3) = (line(0), line(1), line(2), line(3));
            // ARM fuses each multiplication with its addition, x86 rounds in between.
            let add = |a: i32, b: f32, sum: f32| {
                if cfg!(target_arch = "aarch64") {
                    (a as f32).mul_add(b, sum)
                } else {
                    a as f32 * b + sum
                }
            };
            for (x, value) in out[..vectorized].iter_mut().enumerate() {
                let sum = add(l0[x], b[0], add(l1[x], b[1], add(l2[x], b[2], l3[x] as f32 * b[3])));
                *value = sum.round_ties_even().clamp(0.0, 255.0) as u8;
            }
            for (x, value) in out.iter_mut().enumerate().skip(vectorized) {
                *value = fixed((0..4).map(|k| line(k)[x] * i32::from(weights[k])).sum());
            }
        }
        Filter::Lanczos4 => {
            let lines: [&[i32]; 8] = std::array::from_fn(line);
            let b: [i32; 8] = std::array::from_fn(|k| i32::from(weights[k]));
            for (x, value) in out.iter_mut().enumerate() {
                *value = fixed((0..8).map(|k| lines[k][x] * b[k]).sum());
            }
        }
    }
}
