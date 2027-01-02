//! Reads and writes picture files as `cv2.imread` and `cv2.imwrite` of OpenCV 4.11 do.

use std::io::{self, Cursor, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;

use mozjpeg::{ColorSpace, Compress, Decompress};

use crate::Image;

const JPEG_QUALITY: f32 = 95.0;

/// The bytes that `cv2.imwrite` puts in a `.jpg` file.
pub fn encode_jpeg(image: &Image) -> io::Result<Vec<u8>> {
    // libjpeg reports errors by unwinding, without the panic hook.
    catch_unwind(AssertUnwindSafe(|| {
        let mut compress = Compress::new(ColorSpace::JCS_EXT_BGR);
        // The settings of libjpeg, not the smaller and slower ones of mozjpeg.
        compress.set_fastest_defaults();
        compress.set_size(image.width(), image.height());
        compress.set_quality(JPEG_QUALITY);
        let mut started = compress.start_compress(Vec::new())?;
        started.write_scanlines(image.data())?;
        started.finish()
    }))
    .map_err(|_| io::Error::other("could not encode the picture"))?
}

/// Writes a file under another name first, so that nobody reads half of it.
pub fn write_jpeg(path: &Path, image: &Image) -> io::Result<()> {
    let bytes = encode_jpeg(image)?;
    write_atomically(path, &bytes)
}

pub fn write_atomically(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let folder = path.parent().filter(|folder| !folder.as_os_str().is_empty());
    let mut file =
        tempfile::Builder::new().suffix(".part").tempfile_in(folder.unwrap_or(Path::new(".")))?;
    file.write_all(bytes)?;
    file.persist(path)?;
    Ok(())
}

/// A JPEG or PNG file as BGR pixels, or `None` if it cannot be read.
pub fn read(path: &Path) -> Option<Image> {
    decode(&std::fs::read(path).ok()?)
}

pub fn decode(bytes: &[u8]) -> Option<Image> {
    if bytes.starts_with(&[0xff, 0xd8]) {
        decode_jpeg(bytes)
    } else {
        decode_png(bytes)
    }
}

fn decode_jpeg(bytes: &[u8]) -> Option<Image> {
    let decoded = catch_unwind(AssertUnwindSafe(|| {
        let mut started =
            Decompress::new_mem(bytes).ok()?.to_colorspace(ColorSpace::JCS_EXT_BGR).ok()?;
        let (width, height) = (started.width(), started.height());
        let pixels: Vec<u8> = started.read_scanlines().ok()?;
        started.finish().ok()?;
        Image::from_raw(width, height, 3, pixels)
    }));
    decoded.ok().flatten()
}

/// Drops transparency and repeats gray, as `IMREAD_COLOR` does.
fn decode_png(bytes: &[u8]) -> Option<Image> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buffer = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buffer).ok()?;
    let samples = info.color_type.samples();
    let (width, height) = (info.width as usize, info.height as usize);
    let mut pixels = Vec::with_capacity(width * height * 3);
    for pixel in buffer.get(..width * height * samples)?.chunks_exact(samples) {
        match pixel {
            [red, green, blue, ..] => pixels.extend_from_slice(&[*blue, *green, *red]),
            [gray, ..] => pixels.extend_from_slice(&[*gray; 3]),
            [] => return None,
        }
    }
    Image::from_raw(width, height, 3, pixels)
}
