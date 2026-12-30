//! `cv2.matchTemplate` with `TM_CCORR_NORMED` and `TM_CCOEFF_NORMED` for the one shape that
//! hero portraits have: a 128x72 picture moved over another one that has a black border of
//! 20 pixels. Only the best score is wanted.
//!
//! The correlation goes through the frequency domain. The spectrum of a portrait is computed
//! once per frame and used for all its slots, and the three colour channels are added up
//! there, so each pair needs a single transform back. Keeping the spectra between frames would
//! save a fifth of the matching but hold 190 KB for each of some 350 portraits.

use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use rustfft::{Fft, FftPlanner};

use crate::Image;

pub const WIDTH: usize = 128;
pub const HEIGHT: usize = 72;
const BORDER: usize = 20;
/// Positions in each direction.
const STEPS: usize = 2 * BORDER + 1;
const AREA: usize = WIDTH * HEIGHT;

// Large enough that no shift of up to the border wraps around onto the picture.
const FFT_WIDTH: usize = 160;
const FFT_HEIGHT: usize = 96;
const BINS: usize = FFT_WIDTH / 2 + 1;
/// Complex values of one channel, stored column after column.
const PLANE: usize = BINS * FFT_HEIGHT;

/// How the scores are normalised.
#[derive(Clone, Copy, PartialEq)]
pub enum Method {
    Correlation,
    Coefficient,
}

/// A portrait to search in.
pub struct Portrait {
    pixels: Image,
    /// The norm of the part that the other picture covers, for every position.
    norms: Vec<f32>,
}

/// A slot of the frame to search for.
pub struct Slot {
    spectrum: Vec<Complex<f32>>,
    norm: f64,
    /// Every channel has a single value, for which OpenCV scores 1 everywhere.
    flat: bool,
}

pub struct Correlator {
    row_forward: Arc<dyn RealToComplex<f32>>,
    row_inverse: Arc<dyn ComplexToReal<f32>>,
    column_forward: Arc<dyn Fft<f32>>,
    column_inverse: Arc<dyn Fft<f32>>,
}

/// Buffers that the transforms of one thread work in.
pub struct Scratch {
    row: Vec<f32>,
    bins: Vec<Complex<f32>>,
    plane: Vec<Complex<f32>>,
    spectrum: Vec<Complex<f32>>,
    row_scratch: Vec<Complex<f32>>,
    column_scratch: Vec<Complex<f32>>,
    result: Vec<f32>,
}

impl Correlator {
    pub fn new() -> Self {
        let mut real = RealFftPlanner::new();
        let mut complex = FftPlanner::new();
        Self {
            row_forward: real.plan_fft_forward(FFT_WIDTH),
            row_inverse: real.plan_fft_inverse(FFT_WIDTH),
            column_forward: complex.plan_fft_forward(FFT_HEIGHT),
            column_inverse: complex.plan_fft_inverse(FFT_HEIGHT),
        }
    }

    pub fn scratch(&self) -> Scratch {
        let zero = Complex::default();
        let row_scratch =
            self.row_forward.get_scratch_len().max(self.row_inverse.get_scratch_len());
        let column_scratch = self
            .column_forward
            .get_inplace_scratch_len()
            .max(self.column_inverse.get_inplace_scratch_len());
        Scratch {
            row: vec![0.0; FFT_WIDTH],
            bins: vec![zero; BINS],
            plane: vec![zero; PLANE],
            spectrum: vec![zero; 3 * PLANE],
            row_scratch: vec![zero; row_scratch],
            column_scratch: vec![zero; column_scratch],
            result: vec![0.0; STEPS * STEPS],
        }
    }

    /// The spectrum of a 128x72 BGR image with `offsets` taken off its channels.
    fn transform(
        &self,
        image: &Image,
        offsets: [f32; 3],
        scratch: &mut Scratch,
        spectrum: &mut [Complex<f32>],
    ) {
        spectrum.fill(Complex::default());
        for (channel, plane) in spectrum.as_chunks_mut::<PLANE>().0.iter_mut().enumerate() {
            for y in 0..HEIGHT {
                let pixels = image.row(y).as_chunks::<3>().0;
                for (value, pixel) in scratch.row.iter_mut().zip(pixels) {
                    *value = f32::from(pixel[channel]) - offsets[channel];
                }
                scratch.row[WIDTH..].fill(0.0);
                // The buffers have the planned lengths, which is all that can fail.
                let _ = self.row_forward.process_with_scratch(
                    &mut scratch.row,
                    &mut scratch.bins,
                    &mut scratch.row_scratch,
                );
                for (x, &bin) in scratch.bins.iter().enumerate() {
                    plane[x * FFT_HEIGHT + y] = bin;
                }
            }
            self.column_forward.process_with_scratch(plane, &mut scratch.column_scratch);
        }
    }

    /// `image` is 128x72 BGR.
    pub fn slot(&self, image: &Image, method: Method, scratch: &mut Scratch) -> Slot {
        let mut sums = [0u64; 3];
        let mut squares = [0u64; 3];
        for pixel in image.data().as_chunks::<3>().0 {
            for c in 0..3 {
                sums[c] += u64::from(pixel[c]);
                squares[c] += u64::from(pixel[c]) * u64::from(pixel[c]);
            }
        }
        // `AREA` times the variance, exact in integers.
        let spread: [u64; 3] =
            std::array::from_fn(|c| squares[c] * AREA as u64 - sums[c] * sums[c]);
        let (norm, offsets) = match method {
            Method::Correlation => ((squares.iter().sum::<u64>() as f64).sqrt(), [0.0; 3]),
            Method::Coefficient => (
                (spread.iter().sum::<u64>() as f64 / AREA as f64).sqrt(),
                sums.map(|sum| (sum as f64 / AREA as f64) as f32),
            ),
        };
        let mut spectrum = vec![Complex::default(); 3 * PLANE];
        self.transform(image, offsets, scratch, &mut spectrum);
        let flat = method == Method::Coefficient && spread == [0; 3];
        Slot { spectrum, norm, flat }
    }

    /// Scores `portrait` against every slot and hands each score to `found`.
    pub fn scores(
        &self,
        portrait: &Portrait,
        slots: &[&Slot],
        scratch: &mut Scratch,
        mut found: impl FnMut(usize, f64),
    ) {
        let mut spectrum = std::mem::take(&mut scratch.spectrum);
        self.transform(&portrait.pixels, [0.0; 3], scratch, &mut spectrum);
        for (index, slot) in slots.iter().enumerate() {
            let score = if slot.flat {
                1.0
            } else {
                self.correlate(&slot.spectrum, &spectrum, scratch);
                best(&scratch.result, &portrait.norms, slot.norm)
            };
            found(index, score);
        }
        scratch.spectrum = spectrum;
    }

    /// Fills `scratch.result` with the sum of products for every position.
    fn correlate(&self, slot: &[Complex<f32>], portrait: &[Complex<f32>], scratch: &mut Scratch) {
        let (blue, rest) = slot.split_at(PLANE);
        let (green, red) = rest.split_at(PLANE);
        let (portrait_blue, portrait_rest) = portrait.split_at(PLANE);
        let (portrait_green, portrait_red) = portrait_rest.split_at(PLANE);
        let product = |a: Complex<f32>, b: Complex<f32>| {
            Complex::new(a.re * b.re + a.im * b.im, a.re * b.im - a.im * b.re)
        };
        for (i, out) in scratch.plane.iter_mut().enumerate() {
            *out = product(blue[i], portrait_blue[i])
                + product(green[i], portrait_green[i])
                + product(red[i], portrait_red[i]);
        }
        self.column_inverse.process_with_scratch(&mut scratch.plane, &mut scratch.column_scratch);
        let scale = 1.0 / (FFT_WIDTH * FFT_HEIGHT) as f32;
        for (dy, out) in scratch.result.as_chunks_mut::<STEPS>().0.iter_mut().enumerate() {
            // Negative shifts are at the end of a transform.
            let y = (dy + FFT_HEIGHT - BORDER) % FFT_HEIGHT;
            for (x, bin) in scratch.bins.iter_mut().enumerate() {
                *bin = scratch.plane[x * FFT_HEIGHT + y];
            }
            // Real by symmetry, apart from rounding.
            scratch.bins[0].im = 0.0;
            scratch.bins[BINS - 1].im = 0.0;
            let _ = self.row_inverse.process_with_scratch(
                &mut scratch.bins,
                &mut scratch.row,
                &mut scratch.row_scratch,
            );
            let (negative, positive) = out.split_at_mut(BORDER);
            for (value, sum) in negative.iter_mut().zip(&scratch.row[FFT_WIDTH - BORDER..]) {
                *value = sum * scale;
            }
            for (value, sum) in positive.iter_mut().zip(&scratch.row) {
                *value = sum * scale;
            }
        }
    }
}

/// The highest normalised score, with OpenCV's treatment of rounding errors.
fn best(sums: &[f32], norms: &[f32], norm: f64) -> f64 {
    let mut best = f32::MIN;
    for (&sum, &window) in sums.iter().zip(norms) {
        let sum = f64::from(sum);
        let limit = f64::from(window) * norm;
        let score = if sum.abs() < limit {
            sum / limit
        } else if sum.abs() < limit * 1.125 {
            sum.signum()
        } else {
            0.0
        };
        best = best.max(score as f32);
    }
    f64::from(best)
}

impl Portrait {
    /// `image` is 128x72 BGR.
    pub fn new(image: Image, method: Method) -> Self {
        let norms = norms(&image, method);
        Self { pixels: image, norms }
    }
}

fn norms(image: &Image, method: Method) -> Vec<f32> {
    // Sums of values and of squares above and left of each pixel, per channel.
    let stride = (WIDTH + 1) * 3;
    let mut sums = vec![0u64; stride * (HEIGHT + 1)];
    let mut squares = vec![0u64; stride * (HEIGHT + 1)];
    for y in 0..HEIGHT {
        let mut row = [0u64; 3];
        let mut row_squares = [0u64; 3];
        for (x, pixel) in image.row(y).as_chunks::<3>().0.iter().enumerate() {
            for c in 0..3 {
                row[c] += u64::from(pixel[c]);
                row_squares[c] += u64::from(pixel[c]) * u64::from(pixel[c]);
                let at = (y + 1) * stride + (x + 1) * 3 + c;
                sums[at] = sums[at - stride] + row[c];
                squares[at] = squares[at - stride] + row_squares[c];
            }
        }
    }
    // The part of the picture in a window that starts `d - BORDER` pixels into it.
    let span = |d: usize, len: usize| (d.saturating_sub(BORDER), len.min(len + d - BORDER));
    let total = |table: &[u64], (x0, x1): (usize, usize), (y0, y1): (usize, usize), c: usize| {
        let at = |x: usize, y: usize| table[y * stride + x * 3 + c];
        at(x1, y1) + at(x0, y0) - at(x0, y1) - at(x1, y0)
    };
    let mut norms = Vec::with_capacity(STEPS * STEPS);
    for dy in 0..STEPS {
        let rows = span(dy, HEIGHT);
        for dx in 0..STEPS {
            let columns = span(dx, WIDTH);
            let square: u64 = (0..3).map(|c| total(&squares, columns, rows, c)).sum();
            let square = square as f64;
            let mean_square = match method {
                Method::Correlation => 0.0,
                Method::Coefficient => {
                    let sum: f64 = (0..3)
                        .map(|c| total(&sums, columns, rows, c) as f64)
                        .map(|sum| sum * sum)
                        .sum();
                    sum * (1.0 / AREA as f64)
                }
            };
            let spread = (square - mean_square).max(0.0);
            let negligible = 0.5f64.min(10.0 * f64::from(f32::EPSILON) * square);
            norms.push(if spread <= negligible { 0.0 } else { spread.sqrt() as f32 });
        }
    }
    norms
}
