//! The few image operations that recognition needs, with the pixels of OpenCV 4.11 for 8-bit
//! images. The arithmetic follows its source, not the textbook formulas.

pub mod color;
pub mod correlate;
pub mod filter;
pub mod resize;
pub mod warp;

/// Rounds halfway cases to the even number, like `cvRound`.
pub fn round(value: f64) -> i32 {
    value.round_ties_even() as i32
}

/// The index of `BORDER_REFLECT_101`, which mirrors around the edge pixels.
pub fn reflect(mut index: isize, len: usize) -> usize {
    let len = len as isize;
    if len == 1 {
        return 0;
    }
    while index < 0 || index >= len {
        index = if index < 0 { -index } else { 2 * len - 2 - index };
    }
    index as usize
}
