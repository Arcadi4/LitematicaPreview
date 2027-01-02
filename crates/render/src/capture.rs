//! Map the current preview stage from the GPU into a CPU image.
//!
//! Encoding and copying a frame is a one-shot command, not a presentation
//! path. A worker waits for the copy on desktop. WebGPU notifies the browser
//! task when the mapped rows are ready.

use crate::context::RenderError;
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder};
use rune::wgpu;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

#[cfg(not(target_arch = "wasm32"))]
const WAIT_SLICE: Duration = Duration::from_millis(50);
#[cfg(not(target_arch = "wasm32"))]
const WAIT_LIMIT: Duration = Duration::from_secs(10);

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
            return Err(t!("capture.invalid_dimensions").into());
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
            .map_err(|error| t!("capture.clipboard_png", error = error))?;
        Ok(bytes)
    }
}

/// Quality used for JPEG exports.
pub const JPEG_QUALITY: u8 = 90;

/// JPEG has no alpha channel; transparent pixels flatten to this backdrop.
pub const JPEG_BACKDROP: [u8; 3] = [11, 16, 22];

#[derive(Clone, Copy)]
pub enum ImageFormat {
    Png,
    Jpeg,
}

#[cfg(target_arch = "wasm32")]
impl ImageFormat {
    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
        }
    }
}

/// A submitted texture-to-buffer copy whose pixels have not been mapped yet.
pub struct CaptureJob {
    #[cfg(not(target_arch = "wasm32"))]
    device: wgpu::Device,
    buffer: wgpu::Buffer,
    width: u32,
    height: u32,
    stride: u32,
    format: wgpu::TextureFormat,
}

#[cfg(target_arch = "wasm32")]
impl Drop for CaptureJob {
    fn drop(&mut self) {
        self.buffer.destroy();
    }
}

impl CaptureJob {
    pub fn new(
        #[cfg(not(target_arch = "wasm32"))] device: wgpu::Device,
        buffer: wgpu::Buffer,
        width: u32,
        height: u32,
        stride: u32,
        format: wgpu::TextureFormat,
    ) -> Self {
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            device,
            buffer,
            width,
            height,
            stride,
            format,
        }
    }

    /// Waits for and reads back the copied rows, returning tightly packed RGBA.
    /// The wait is bounded so a stalled device cannot hang the command.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn finish(self) -> Result<PreviewImage, RenderError> {
        let map_result: Arc<Mutex<Option<Result<(), wgpu::BufferAsyncError>>>> =
            Arc::new(Mutex::new(None));
        {
            let slot = Arc::clone(&map_result);
            self.buffer
                .slice(..)
                .map_async(wgpu::MapMode::Read, move |result| {
                    *slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
                });
        }
        let deadline = Instant::now() + WAIT_LIMIT;
        loop {
            let mapped = map_result
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            if let Some(result) = mapped {
                result.map_err(|error| RenderError::Device(t!("capture.map", error = error)))?;
                break;
            }
            if Instant::now() >= deadline {
                self.buffer.unmap();
                return Err(RenderError::Capture(t!("capture.readback_timeout").into()));
            }
            // Rune's Vulkan backend maps after the newest submission, which can be later than the
            // one that wrote this buffer.
            match self.device.poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(WAIT_SLICE),
            }) {
                Ok(_) | Err(wgpu::PollError::Timeout) => {}
                Err(error) => {
                    self.buffer.unmap();
                    return Err(RenderError::Device(t!("capture.readback", error = error)));
                }
            }
        }
        self.read_image()
    }

    /// Let the browser handle both the WebGPU readback and asynchronous image encoding.
    #[cfg(target_arch = "wasm32")]
    pub async fn encode(self, format: ImageFormat) -> Result<web_sys::Blob, String> {
        use wasm_bindgen::{Clamped, JsCast};
        use wasm_bindgen_futures::JsFuture;
        use web_sys::{
            ImageData, ImageEncodeOptions, OffscreenCanvas, OffscreenCanvasRenderingContext2d,
        };

        let (sender, mapped) = futures_channel::oneshot::channel();
        self.buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _ = sender.send(result);
            });
        mapped
            .await
            .map_err(|_| t!("capture.cancelled"))?
            .map_err(|error| t!("capture.map", error = error))?;

        let encode_error = || match format {
            ImageFormat::Png => t!("capture.png"),
            ImageFormat::Jpeg => t!("web_export.jpeg_failed"),
        };
        let encoding = {
            let image = self.read_image().map_err(|error| error.to_string())?;
            let canvas = OffscreenCanvas::new(image.width(), image.height())
                .map_err(|_| t!("capture.canvas"))?;
            let context: OffscreenCanvasRenderingContext2d = canvas
                .get_context("2d")
                .ok()
                .flatten()
                .ok_or_else(|| t!("capture.canvas"))?
                .unchecked_into();
            let pixels = ImageData::new_with_u8_clamped_array_and_sh(
                Clamped(image.rgba()),
                image.width(),
                image.height(),
            )
            .map_err(|_| t!("capture.pixels"))?;
            context
                .put_image_data(&pixels, 0.0, 0.0)
                .map_err(|_| t!("capture.pixels"))?;
            match format {
                ImageFormat::Png => canvas.convert_to_blob(),
                ImageFormat::Jpeg => {
                    // Composite behind the pixels; a browser would otherwise flatten to black.
                    let [r, g, b] = JPEG_BACKDROP;
                    context
                        .set_global_composite_operation("destination-over")
                        .map_err(|_| t!("capture.pixels"))?;
                    context.set_fill_style_str(&format!("rgb({r}, {g}, {b})"));
                    context.fill_rect(0.0, 0.0, image.width().into(), image.height().into());
                    let options = ImageEncodeOptions::new();
                    options.set_type(format.mime_type());
                    options.set_quality(f64::from(JPEG_QUALITY) / 100.0);
                    canvas.convert_to_blob_with_options(&options)
                }
            }
            .map_err(|_| encode_error())?
        };
        let blob: web_sys::Blob = JsFuture::from(encoding)
            .await
            .map_err(|_| encode_error())?
            .unchecked_into();
        // Canvas silently falls back to PNG if the requested encoder is missing.
        if blob.type_() != format.mime_type() {
            return Err(encode_error().into());
        }
        Ok(blob)
    }

    fn read_image(self) -> Result<PreviewImage, RenderError> {
        let row_bytes = usize::try_from(self.width)
            .ok()
            .and_then(|width| width.checked_mul(4))
            .ok_or_else(|| RenderError::Capture(t!("capture.dimensions_overflow").into()))?;
        let stride = usize::try_from(self.stride)
            .map_err(|_| RenderError::Capture(t!("capture.row_too_wide").into()))?;
        let height = usize::try_from(self.height)
            .map_err(|_| RenderError::Capture(t!("capture.too_tall").into()))?;
        let allocation = row_bytes
            .checked_mul(height)
            .ok_or_else(|| RenderError::Capture(t!("capture.too_large").into()))?;
        let expected = stride
            .checked_mul(height)
            .ok_or_else(|| RenderError::Capture(t!("capture.too_large").into()))?;
        let mut rgba = Vec::with_capacity(allocation);
        let mut unsupported = false;
        {
            let mapped = self.buffer.slice(..).get_mapped_range().map_err(|error| {
                RenderError::Device(t!("capture.mapped_data_unavailable", error = error))
            })?;
            if mapped.len() < expected {
                drop(mapped);
                self.buffer.unmap();
                return Err(RenderError::Capture(t!("capture.mapped_data_short").into()));
            }
            for row in mapped.chunks(stride).take(height) {
                let row = &row[..row_bytes];
                match self.format {
                    wgpu::TextureFormat::Rgba8UnormSrgb => rgba.extend_from_slice(row),
                    wgpu::TextureFormat::Bgra8UnormSrgb => {
                        for pixel in row.as_chunks::<4>().0 {
                            rgba.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
                        }
                    }
                    _ => {
                        unsupported = true;
                        break;
                    }
                }
            }
        }
        self.buffer.unmap();
        if unsupported {
            return Err(RenderError::Capture(
                t!("capture.unsupported_target").into(),
            ));
        }
        unpremultiply(&mut rgba);
        PreviewImage::new(self.width, self.height, rgba).map_err(RenderError::Capture)
    }
}

/// Converts premultiplied stage pixels to the straight alpha PNG expects.
/// Opaque thumbnails pass through unchanged.
fn unpremultiply(rgba: &mut [u8]) {
    for pixel in rgba.as_chunks_mut::<4>().0 {
        let alpha = u16::from(pixel[3]);
        if alpha == 0 {
            pixel[..3].fill(0);
        } else if alpha < 255 {
            for channel in &mut pixel[..3] {
                let value = u16::from(*channel) * 255 + alpha / 2;
                *channel = (value / alpha).min(255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::unpremultiply;

    #[test]
    fn readback_recovers_straight_alpha_and_keeps_opaque_pixels() {
        let mut pixels = vec![
            64, 0, 0, 128, // half-covered red
            0, 0, 0, 0, // uncovered
            200, 40, 40, 255, // opaque
        ];
        unpremultiply(&mut pixels);
        assert_eq!(pixels, [128, 0, 0, 128, 0, 0, 0, 0, 200, 40, 40, 255]);
    }
}
