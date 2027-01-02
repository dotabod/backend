//! `cv2.getPerspectiveTransform` and `cv2.warpPerspective` with linear interpolation and a
//! black border.

use super::round;
use crate::Image;

/// A 3x3 matrix, row by row.
pub type Matrix = [f64; 9];

/// The transform that takes the four corners `from` to `to`.
pub fn perspective_transform(from: [[f32; 2]; 4], to: [[f32; 2]; 4]) -> Matrix {
    let mut a = [[0f64; 8]; 8];
    let mut b = [0f64; 8];
    for i in 0..4 {
        let [x, y] = from[i];
        let [u, v] = to[i];
        a[i] = [x, y, 1.0, 0.0, 0.0, 0.0, -x * u, -y * u].map(f64::from);
        a[i + 4] = [0.0, 0.0, 0.0, x, y, 1.0, -x * v, -y * v].map(f64::from);
        b[i] = f64::from(u);
        b[i + 4] = f64::from(v);
    }
    solve(&mut a, &mut b);
    let mut matrix = [1.0; 9];
    matrix[..8].copy_from_slice(&b);
    matrix
}

/// Gaussian elimination with partial pivoting, in the order OpenCV does it.
fn solve(a: &mut [[f64; 8]; 8], b: &mut [f64; 8]) {
    for i in 0..8 {
        let mut pivot = i;
        for j in i + 1..8 {
            if a[j][i].abs() > a[pivot][i].abs() {
                pivot = j;
            }
        }
        a.swap(i, pivot);
        b.swap(i, pivot);
        let factor = -1.0 / a[i][i];
        for j in i + 1..8 {
            let alpha = a[j][i] * factor;
            for k in i + 1..8 {
                a[j][k] += alpha * a[i][k];
            }
            b[j] += alpha * b[i];
        }
    }
    for i in (0..8).rev() {
        let mut sum = b[i];
        for k in i + 1..8 {
            sum -= a[i][k] * b[k];
        }
        b[i] = sum / a[i][i];
    }
}

fn invert(m: &Matrix) -> Matrix {
    let det = m[0] * (m[4] * m[8] - m[5] * m[7]) - m[1] * (m[3] * m[8] - m[5] * m[6])
        + m[2] * (m[3] * m[7] - m[4] * m[6]);
    let d = if det == 0.0 { 0.0 } else { 1.0 / det };
    [
        (m[4] * m[8] - m[5] * m[7]) * d,
        (m[2] * m[7] - m[1] * m[8]) * d,
        (m[1] * m[5] - m[2] * m[4]) * d,
        (m[5] * m[6] - m[3] * m[8]) * d,
        (m[0] * m[8] - m[2] * m[6]) * d,
        (m[2] * m[3] - m[0] * m[5]) * d,
        (m[3] * m[7] - m[4] * m[6]) * d,
        (m[1] * m[6] - m[0] * m[7]) * d,
        (m[0] * m[4] - m[1] * m[3]) * d,
    ]
}

/// `matrix` takes source positions to destination positions.
pub fn warp_perspective(src: &Image, matrix: &Matrix, width: usize, height: usize) -> Image {
    let m = invert(matrix);
    let channels = src.channels();
    let mut out = Image::new(width, height, channels);
    // OpenCV works in blocks and restarts its sums in each, which changes the last bits.
    let block_height = 16.min(height);
    let block_width = (1024 / block_height).min(width);
    for y in 0..height {
        let row = out.row_mut(y);
        for start in (0..width).step_by(block_width) {
            let x0 = m[0] * start as f64 + m[1] * y as f64 + m[2];
            let y0 = m[3] * start as f64 + m[4] * y as f64 + m[5];
            let w0 = m[6] * start as f64 + m[7] * y as f64 + m[8];
            for i in 0..block_width.min(width - start) {
                let w = w0 + m[6] * i as f64;
                let w = if w != 0.0 { 32.0 / w } else { 0.0 };
                let limit = |v: f64| v.clamp(f64::from(i32::MIN), f64::from(i32::MAX));
                let fx = round(limit((x0 + m[0] * i as f64) * w));
                let fy = round(limit((y0 + m[3] * i as f64) * w));
                let pixel = &mut row[(start + i) * channels..(start + i + 1) * channels];
                sample(src, fx, fy, pixel);
            }
        }
    }
    out
}

/// Blends the four pixels around a position given in 32nds of a pixel.
fn sample(src: &Image, x: i32, y: i32, out: &mut [u8]) {
    let saturate = |v: i32| v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as isize;
    let (left, top) = (saturate(x >> 5), saturate(y >> 5));
    let (ax, ay) = (x & 31, y & 31);
    let channels = src.channels();
    let at = |x: isize, y: isize, c: usize| {
        if x < 0 || y < 0 || x >= src.width() as isize || y >= src.height() as isize {
            0
        } else {
            i32::from(src.row(y as usize)[x as usize * channels + c])
        }
    };
    for (c, value) in out.iter_mut().enumerate() {
        let above = at(left, top, c) * (32 - ax) + at(left + 1, top, c) * ax;
        let below = at(left, top + 1, c) * (32 - ax) + at(left + 1, top + 1, c) * ax;
        *value = ((above * (32 - ay) + below * ay + 512) >> 10) as u8;
    }
}
