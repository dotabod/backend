//! Decodes video as `cv2.VideoCapture` of OpenCV 4.11 does: the same frames after a seek and
//! the same BGR pixels.

use std::sync::{Arc, Mutex, Once, PoisonError};
use std::time::{Duration, Instant};

use ffmpeg_next::format::{self, context, Pixel};
use ffmpeg_next::software::scaling;
use ffmpeg_next::util::error::EAGAIN;
use ffmpeg_next::util::frame;
use ffmpeg_next::util::log as ffmpeg_log;
use ffmpeg_next::{codec, decoder, media, Error, Packet};

use crate::Image;

/// How long opening a stream or waiting for its next frame may take.
const NETWORK_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_SKIPPED_PACKETS: u32 = 4096;
const MAX_DECODE_ERRORS: u32 = 64;
const EPSILON: f64 = 0.000025;

fn init() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        if let Err(error) = ffmpeg_next::init() {
            eprintln!("Could not initialize FFmpeg: {error}");
        }
        ffmpeg_log::set_level(ffmpeg_log::Level::Error);
    });
}

pub struct Video {
    input: context::Input,
    decoder: decoder::Video,
    /// Gives up on reads after this time.
    deadline: Arc<Mutex<Instant>>,
    stream: usize,
    time_base: f64,
    time_base_parts: (i32, i32),
    start_time: i64,
    fps: f64,
    total_frames: i64,
    width: u32,
    height: u32,
    picture: frame::Video,
    picture_pts: i64,
    first_frame_number: Option<i64>,
    frame_number: i64,
}

impl Video {
    /// `None` where `isOpened` would say no.
    pub fn open(path: &str) -> Option<Self> {
        init();
        let deadline = Arc::new(Mutex::new(Instant::now() + NETWORK_TIMEOUT));
        let watched = Arc::clone(&deadline);
        let expired =
            move || Instant::now() > *watched.lock().unwrap_or_else(PoisonError::into_inner);
        let input = format::input_with_interrupt(path, expired).ok()?;
        let stream = input.streams().find(|s| s.parameters().medium() == media::Type::Video)?;
        let index = stream.index();
        let context = codec::context::Context::from_parameters(stream.parameters()).ok()?;
        let decoder = context.decoder().video().ok()?;

        let time_base = stream.time_base();
        let seconds_per_tick = f64::from(time_base);
        let rate = |rate: ffmpeg_next::Rational| {
            let value = f64::from(rate);
            (value.is_finite() && value >= EPSILON).then_some(value)
        };
        let fps = rate(stream.avg_frame_rate())
            .or_else(|| rate(stream.rate()))
            .unwrap_or(1.0 / seconds_per_tick);
        let mut duration = input.duration() as f64 / 1_000_000.0;
        if duration < EPSILON {
            duration = stream.duration() as f64 * seconds_per_tick;
        }
        let total_frames = match stream.frames() {
            0 => (duration * fps + 0.5).floor() as i64,
            frames => frames,
        };
        let start_time = stream.start_time();
        Some(Self {
            width: decoder.width(),
            height: decoder.height(),
            input,
            decoder,
            deadline,
            stream: index,
            time_base: seconds_per_tick,
            time_base_parts: (time_base.numerator(), time_base.denominator()),
            start_time,
            fps,
            total_frames,
            picture: frame::Video::empty(),
            picture_pts: 0,
            first_frame_number: None,
            frame_number: 0,
        })
    }

    pub fn fps(&self) -> f64 {
        self.fps
    }

    pub fn frame_count(&self) -> i64 {
        self.total_frames
    }

    /// The next frame as BGR pixels.
    pub fn read(&mut self) -> Option<Image> {
        if !self.grab() {
            return None;
        }
        self.retrieve()
    }

    /// Decodes the next frame without converting it.
    pub fn grab(&mut self) -> bool {
        *self.deadline.lock().unwrap_or_else(PoisonError::into_inner) =
            Instant::now() + NETWORK_TIMEOUT;
        // FFmpeg's "no timestamp", which a failed grab leaves behind.
        self.picture_pts = i64::MIN;
        let mut valid = self.decoder.receive_frame(&mut self.picture).is_ok();
        let (mut skipped, mut errors) = (0, 0);
        while !valid {
            let mut packet = Packet::empty();
            match packet.read(&mut self.input) {
                Ok(()) if packet.stream() != self.stream => {
                    skipped += 1;
                    if skipped > MAX_SKIPPED_PACKETS {
                        break;
                    }
                    continue;
                }
                Ok(()) => {
                    if self.decoder.send_packet(&packet).is_err() {
                        break;
                    }
                }
                Err(Error::Other { errno: EAGAIN }) => continue,
                // The end of the file, or of what was downloaded of it.
                Err(_) => {
                    if self.decoder.send_eof().is_err() {
                        break;
                    }
                }
            }
            match self.decoder.receive_frame(&mut self.picture) {
                Ok(()) => valid = true,
                Err(Error::Other { errno: EAGAIN }) => {}
                Err(_) => {
                    errors += 1;
                    if errors > MAX_DECODE_ERRORS {
                        break;
                    }
                }
            }
        }
        if valid {
            self.picture_pts = match self.picture.pts() {
                Some(pts) if pts != 0 => pts,
                _ => self.picture.packet().dts,
            };
            self.frame_number += 1;
            if self.first_frame_number.is_none() {
                self.first_frame_number = Some(self.number_of(self.picture_pts));
            }
        }
        valid
    }

    fn number_of(&self, pts: i64) -> i64 {
        let seconds = pts.saturating_sub(self.start_time) as f64 * self.time_base;
        (self.fps * seconds + 0.5) as i64
    }

    /// `set(CAP_PROP_POS_FRAMES, n)`: seeks to an earlier key frame and reads forward.
    pub fn seek(&mut self, n: i64) {
        let n = n.min(self.total_frames);
        let mut delta = 16;
        if self.first_frame_number.is_none() && self.total_frames > 1 {
            self.grab();
        }
        loop {
            let from = (n - delta).max(0);
            let seconds = from as f64 / self.fps;
            let timestamp = self.start_time + (seconds / self.time_base + 0.5) as i64;
            if self.total_frames > 1 {
                self.seek_back_to(timestamp);
            }
            self.decoder.flush();
            if n <= 0 {
                self.frame_number = 0;
                break;
            }
            self.grab();
            if n == 1 {
                self.frame_number = 1;
                break;
            }
            let first = self.first_frame_number.unwrap_or(0);
            self.frame_number = self.number_of(self.picture_pts) - first;
            if self.frame_number < 0 || self.frame_number > n - 1 {
                if from == 0 || delta >= i64::from(i32::MAX / 4) {
                    break;
                }
                delta = if delta < 16 { delta * 2 } else { delta * 3 / 2 };
                continue;
            }
            while self.frame_number < n - 1 {
                if !self.grab() {
                    break;
                }
            }
            self.frame_number += 1;
            break;
        }
    }

    /// Seeks to the key frame at or before a time of the video stream.
    fn seek_back_to(&mut self, timestamp: i64) {
        let (numerator, denominator) = self.time_base_parts;
        // The seek takes microseconds and turns them back into ticks, rounding to the nearest.
        let ticks_per_second = i128::from(denominator.max(1));
        let scaled = i128::from(timestamp) * i128::from(numerator) * 1_000_000;
        let half = ticks_per_second / 2 * scaled.signum();
        let microseconds = i64::try_from((scaled + half) / ticks_per_second).unwrap_or(0);
        // A failed seek leaves the position, as it does in OpenCV.
        let _ = self.input.seek(microseconds, ..microseconds);
    }

    /// The frame that was decoded last, as BGR pixels.
    pub fn retrieve(&mut self) -> Option<Image> {
        let (width, height) = (self.picture.width(), self.picture.height());
        if width == 0 || height == 0 {
            return None;
        }
        // Made anew for each frame, because FFmpeg does not let a scaler change threads.
        let mut scaler = scaling::Context::get(
            self.picture.format(),
            width,
            height,
            Pixel::BGR24,
            width,
            height,
            scaling::Flags::BICUBIC,
        )
        .ok()?;
        let mut bgr = frame::Video::empty();
        scaler.run(&self.picture, &mut bgr).ok()?;
        let (out_width, out_height) =
            (self.width.min(width) as usize, self.height.min(height) as usize);
        let stride = bgr.stride(0);
        let data = bgr.data(0);
        let mut pixels = Vec::with_capacity(out_width * out_height * 3);
        for row in 0..out_height {
            pixels.extend_from_slice(&data[row * stride..row * stride + out_width * 3]);
        }
        Image::from_raw(out_width, out_height, 3, pixels)
    }
}
