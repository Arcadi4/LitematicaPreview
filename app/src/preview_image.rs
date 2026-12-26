//! CPU preview snapshots, encoded as PNG or baseline JPEG.
//!
//! Pixels are tightly packed straight-alpha RGBA8 in sRGB. Snapshots are
//! produced by [`crate::render::capture`]; this module owns file encoding and
//! the clipboard-format bytes.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder};

/// Quality used for JPEG exports.
const JPEG_QUALITY: u8 = 90;

/// JPEG has no alpha channel; transparent pixels flatten to this backdrop.
const JPEG_BACKDROP: [u8; 3] = [11, 16, 22];

/// One preview stage image with four bytes per pixel of straight sRGBA.
pub struct PreviewImage {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl PreviewImage {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, String> {
        let expected = usize::try_from(width)
            .ok()
            .zip(usize::try_from(height).ok())
            .and_then(|(width, height)| width.checked_mul(height))
            .and_then(|pixels| pixels.checked_mul(4));
        if width == 0 || height == 0 || expected != Some(rgba.len()) {
            return Err(String::from(
                "The captured preview image has inconsistent dimensions.",
            ));
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    pub fn into_rgba(self) -> Vec<u8> {
        self.rgba
    }

    /// PNG bytes for clipboards that accept an `image/png`-style format.
    pub fn png_bytes(&self) -> Result<Vec<u8>, String> {
        let mut bytes = Vec::new();
        PngEncoder::new(&mut bytes)
            .write_image(
                &self.rgba,
                self.width,
                self.height,
                ExtendedColorType::Rgba8,
            )
            .map_err(|error| format!("The preview image could not be encoded as PNG: {error}"))?;
        Ok(bytes)
    }
}

/// A missing extension selects PNG but never authorizes replacing the inferred file.
/// An explicitly chosen file is replaced only after the image has been encoded.
pub fn save(image: &PreviewImage, path: PathBuf) -> Result<(), String> {
    let (path, format, inferred) = image_format(path)?;
    let temp = (!inferred).then(|| {
        static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let mut name = path.as_os_str().to_owned();
        name.push(format!(".{}-{sequence}.tmp", std::process::id()));
        PathBuf::from(name)
    });
    let output = temp.as_ref().unwrap_or(&path);
    let file = File::create_new(output).map_err(|error| {
        if inferred && error.kind() == std::io::ErrorKind::AlreadyExists {
            format!(
                "{} already exists. Choose the full file name including .png to replace it.",
                path.display()
            )
        } else {
            format!("Unable to create {}: {error}", output.display())
        }
    })?;
    let result = write_file(image, file, output, format).and_then(|()| {
        if let Some(temp) = &temp {
            std::fs::rename(temp, &path)
                .map_err(|error| format!("Unable to replace {}: {error}", path.display()))?;
        }
        Ok(())
    });
    if result.is_err() {
        let _ = std::fs::remove_file(output);
    }
    result
}

fn write_file(
    image: &PreviewImage,
    file: File,
    path: &std::path::Path,
    format: ImageFormat,
) -> Result<(), String> {
    let mut writer = BufWriter::new(file);
    match format {
        ImageFormat::Png => PngEncoder::new(&mut writer)
            .write_image(
                &image.rgba,
                image.width,
                image.height,
                ExtendedColorType::Rgba8,
            )
            .map_err(|error| format!("Unable to encode the preview image as PNG: {error}"))?,
        ImageFormat::Jpeg => {
            let rgb: Vec<u8> = image
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|pixel| {
                    let alpha = u16::from(pixel[3]);
                    let flattened: [u8; 3] = std::array::from_fn(|channel| {
                        let backdrop = u16::from(JPEG_BACKDROP[channel]) * (255 - alpha);
                        let value = u16::from(pixel[channel]) * alpha + backdrop + 127;
                        (value / 255).min(255) as u8
                    });
                    flattened
                })
                .collect();
            JpegEncoder::new_with_quality(&mut writer, JPEG_QUALITY)
                .write_image(&rgb, image.width, image.height, ExtendedColorType::Rgb8)
                .map_err(|error| format!("Unable to encode the preview image as JPEG: {error}"))?;
        }
    }
    writer
        .flush()
        .map_err(|error| format!("Unable to finish writing {}: {error}", path.display()))
}

#[derive(Clone, Copy)]
enum ImageFormat {
    Png,
    Jpeg,
}

fn image_format(mut path: PathBuf) -> Result<(PathBuf, ImageFormat, bool), String> {
    let extension = path
        .extension()
        .and_then(OsStr::to_str)
        .filter(|extension| !extension.is_empty());
    let inferred = extension.is_none();
    let format = match extension {
        None => {
            path.set_extension("png");
            ImageFormat::Png
        }
        Some(extension) if extension.eq_ignore_ascii_case("png") => ImageFormat::Png,
        Some(extension)
            if extension.eq_ignore_ascii_case("jpg") || extension.eq_ignore_ascii_case("jpeg") =>
        {
            ImageFormat::Jpeg
        }
        Some(extension) => {
            return Err(format!(
                "Choose a .png, .jpg, or .jpeg file name, not .{extension}."
            ));
        }
    };
    Ok((path, format, inferred))
}

#[cfg(test)]
mod tests {
    use super::{JPEG_BACKDROP, PreviewImage, save};
    use std::path::PathBuf;

    fn test_image() -> PreviewImage {
        PreviewImage::new(
            2,
            2,
            vec![
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
            ],
        )
        .unwrap()
    }

    fn scratch_dir() -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("litematica-preview-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn saves_png_and_jpeg_and_defaults_a_missing_extension_to_png() {
        let directory = scratch_dir();
        let image = test_image();

        let png = directory.join("shot.png");
        save(&image, png.clone()).unwrap();
        let decoded = image::open(&png).unwrap().to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 2));
        assert_eq!(decoded.as_raw(), image.rgba());

        let jpeg = directory.join("shot.jpeg");
        let solid = PreviewImage::new(8, 8, [200, 40, 40, 255].repeat(64)).unwrap();
        save(&solid, jpeg.clone()).unwrap();
        let decoded = image::open(&jpeg).unwrap().to_rgb8();
        assert_eq!(decoded.dimensions(), (8, 8));
        for pixel in decoded.pixels() {
            for (actual, expected) in pixel.0.into_iter().zip([200u8, 40, 40]) {
                assert!(actual.abs_diff(expected) <= 10);
            }
        }

        save(&image, directory.join("untitled")).unwrap();
        assert_eq!(
            image::open(directory.join("untitled.png"))
                .unwrap()
                .to_rgba8()
                .as_raw(),
            image.rgba()
        );

        let inferred = directory.join("untitled.png");
        assert!(save(&solid, directory.join("untitled")).is_err());
        assert_eq!(
            image::open(&inferred).unwrap().to_rgba8().as_raw(),
            image.rgba()
        );
        save(&solid, inferred.clone()).unwrap();
        assert_eq!(
            image::open(inferred).unwrap().to_rgba8().as_raw(),
            solid.rgba()
        );

        let unsupported = directory.join("existing.bmp");
        std::fs::write(&unsupported, b"original").unwrap();
        assert!(save(&image, unsupported.clone()).is_err());
        assert_eq!(std::fs::read(unsupported).unwrap(), b"original");

        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn jpeg_flattens_transparent_pixels_over_the_backdrop() {
        let directory = scratch_dir();
        let image = PreviewImage::new(8, 8, [0, 0, 0, 0].repeat(64)).unwrap();
        let path = directory.join("transparent.jpg");
        save(&image, path.clone()).unwrap();

        let decoded = image::open(path).unwrap().to_rgb8();
        let pixel = decoded.get_pixel(4, 4).0;
        for (actual, expected) in pixel.into_iter().zip(JPEG_BACKDROP) {
            assert!(actual.abs_diff(expected) <= 8, "flattened pixel: {pixel:?}");
        }
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
