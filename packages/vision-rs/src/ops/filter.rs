//! The two Gaussian blurs that recognition uses.

use super::reflect;
use crate::Image;

/// `cv2.GaussianBlur(image, (5, 5), 0)` of an 8-bit image.
pub fn gaussian5(src: &Image) -> Image {
    const KERNEL: [u32; 5] = [1, 4, 6, 4, 1];
    let (width, height, channels) = (src.width(), src.height(), src.channels());
    let row_len = width * channels;
    let columns: Vec<usize> = (-2..width as isize + 2).map(|x| reflect(x, width)).collect();
    // Sums over each source row, then over five of those rows.
    let mut lines = vec![0u32; row_len * height];
    for y in 0..height {
        let row = src.row(y);
        let line = &mut lines[y * row_len..(y + 1) * row_len];
        for (x, pixel) in line.chunks_exact_mut(channels).enumerate() {
            for (k, weight) in KERNEL.iter().enumerate() {
                let from = columns[x + k] * channels;
                for (c, sum) in pixel.iter_mut().enumerate() {
                    *sum += weight * u32::from(row[from + c]);
                }
            }
        }
    }
    let mut out = Image::new(width, height, channels);
    for y in 0..height {
        let rows: [&[u32]; 5] = std::array::from_fn(|k| {
            let from = reflect(y as isize + k as isize - 2, height);
            &lines[from * row_len..(from + 1) * row_len]
        });
        for (x, value) in out.row_mut(y).iter_mut().enumerate() {
            let sum: u32 = KERNEL.iter().zip(rows).map(|(weight, row)| weight * row[x]).sum();
            *value = ((sum + 128) >> 8) as u8;
        }
    }
    out
}

/// `cv2.GaussianBlur(values, (0, 0), sigma)` of a one-channel float image.
pub fn gaussian_float(values: &[f32], width: usize, height: usize, sigma: f64) -> Vec<f32> {
    let size = super::round(sigma * 8.0 + 1.0) as usize | 1;
    let radius = size / 2;
    let weights: Vec<f64> = (0..size)
        .map(|i| {
            let x = i as f64 - radius as f64;
            (-x * x / (2.0 * sigma * sigma)).exp()
        })
        .collect();
    let total: f64 = weights.iter().sum();
    let kernel: Vec<f32> = weights.iter().map(|weight| (weight / total) as f32).collect();

    let mut lines = vec![0f32; width * height];
    for (line, row) in lines.chunks_exact_mut(width).zip(values.chunks_exact(width)) {
        for (x, value) in line.iter_mut().enumerate() {
            *value = kernel
                .iter()
                .enumerate()
                .map(|(k, weight)| {
                    weight * row[reflect(x as isize + k as isize - radius as isize, width)]
                })
                .sum();
        }
    }
    let mut out = vec![0f32; width * height];
    for (y, target) in out.chunks_exact_mut(width).enumerate() {
        let row = |offset: isize| {
            let from = reflect(y as isize + offset, height);
            &lines[from * width..(from + 1) * width]
        };
        for (value, center) in target.iter_mut().zip(row(0)) {
            *value = kernel[radius] * center;
        }
        for k in 1..=radius {
            let pairs = row(-(k as isize)).iter().zip(row(k as isize));
            for (value, (above, below)) in target.iter_mut().zip(pairs) {
                *value += kernel[radius + k] * (above + below);
            }
        }
    }
    out
}
