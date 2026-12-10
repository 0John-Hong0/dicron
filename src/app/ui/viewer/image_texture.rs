//! Conversion of neutral display pixels to egui textures and viewer image sizing.

use std::sync::Arc;

use eframe::egui;

use crate::dicom::DisplayPixels;

/// The fewest pixels worth handing to a thread of their own when new pixels
/// are copied into a texture image: a 512 x 512 CT slice takes one thread.
const PIXELS_PER_THREAD: usize = 1 << 18;

/// An image shown in the 2D viewer. Its texture is smaller than the source
/// image when the source does not fit the GPU; layout and the pixel probe use
/// the source size.
pub(in crate::app) struct ViewerImage {
    pub(in crate::app) texture: egui::TextureHandle,
    /// The pixels last handed to the texture. egui lets go of them once it
    /// has sent them to the GPU, and the next window/level change then writes
    /// over them instead of filling a newly allocated image.
    image: Arc<egui::ColorImage>,
    /// Columns and rows of the source image.
    pub(in crate::app) source_size: [usize; 2],
}

impl ViewerImage {
    /// Upload the image the viewer shows, keeping the size of its source.
    pub(in crate::app) fn upload(
        context: &egui::Context,
        texture_name: &str,
        pixels: DisplayPixels,
    ) -> Self {
        let source_size = [pixels.width, pixels.height];
        let image = Arc::new(texture_image(context, pixels));

        Self {
            texture: context.load_texture(
                texture_name,
                Arc::clone(&image),
                egui::TextureOptions::LINEAR,
            ),
            image,
            source_size,
        }
    }

    /// Show `pixels`, the source on screen drawn again, as after a
    /// window/level change, in the same texture.
    pub(in crate::app) fn replace(&mut self, context: &egui::Context, pixels: DisplayPixels) {
        self.source_size = [pixels.width, pixels.height];
        let pixels = fitted_to_texture(context, pixels);
        let size = [pixels.width, pixels.height];

        match Arc::get_mut(&mut self.image) {
            Some(image) if image.size == size => copy_into_image(&pixels.rgba, image),
            _ => {
                self.image = Arc::new(egui::ColorImage::from_rgba_unmultiplied(size, &pixels.rgba));
            }
        }
        self.texture
            .set(Arc::clone(&self.image), egui::TextureOptions::LINEAR);
    }
}

/// Upload a prepared `ColorImage` to the GPU, shrunk to fit the largest
/// texture it allows. Must run on the UI thread.
pub(in crate::app) fn upload_display_pixels(
    context: &egui::Context,
    texture_name: &str,
    pixels: DisplayPixels,
) -> egui::TextureHandle {
    context.load_texture(
        texture_name,
        texture_image(context, pixels),
        egui::TextureOptions::LINEAR,
    )
}

/// The texture image of `pixels`, shrunk to fit the largest texture the GPU
/// allows.
fn texture_image(context: &egui::Context, pixels: DisplayPixels) -> egui::ColorImage {
    let pixels = fitted_to_texture(context, pixels);
    egui::ColorImage::from_rgba_unmultiplied([pixels.width, pixels.height], &pixels.rgba)
}

fn fitted_to_texture(context: &egui::Context, pixels: DisplayPixels) -> DisplayPixels {
    let max_texture_side = context.input(|input| input.max_texture_side);
    shrunk_to_texture_side(pixels, max_texture_side)
}

/// Write unmultiplied RGBA `rgba` over `image`'s pixels of the same size, as
/// [`egui::ColorImage::from_rgba_unmultiplied`] converts them, splitting a
/// large image across threads.
fn copy_into_image(rgba: &[u8], image: &mut egui::ColorImage) {
    let pixel_count = image.pixels.len();
    let threads = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(pixel_count / PIXELS_PER_THREAD)
        .max(1);
    let pixels_per_thread = pixel_count.div_ceil(threads).max(1);

    let copy = |pixels: &mut [egui::Color32], rgba: &[u8]| {
        for (pixel, rgba) in pixels.iter_mut().zip(rgba.chunks_exact(4)) {
            *pixel = egui::Color32::from_rgba_unmultiplied(rgba[0], rgba[1], rgba[2], rgba[3]);
        }
    };

    std::thread::scope(|scope| {
        let mut parts = image
            .pixels
            .chunks_mut(pixels_per_thread)
            .zip(rgba.chunks(pixels_per_thread * 4));
        let own_part = parts.next();
        for (pixels, rgba) in parts {
            scope.spawn(move || copy(pixels, rgba));
        }
        if let Some((pixels, rgba)) = own_part {
            copy(pixels, rgba);
        }
    });
}

/// Fit oversized pixels to the texture limit, rounding the shorter side to
/// preserve their proportions. Average each source pixel's area of overlap
/// with the output texel, including fractional edge pixels.
fn shrunk_to_texture_side(pixels: DisplayPixels, max_texture_side: usize) -> DisplayPixels {
    let longest_side = pixels.width.max(pixels.height);
    let limit = max_texture_side.max(1);
    if longest_side <= limit {
        return pixels;
    }

    let scaled_side = |side: usize| {
        ((side as u128 * limit as u128 + longest_side as u128 / 2) / longest_side as u128).max(1)
            as usize
    };
    let width = scaled_side(pixels.width);
    let height = scaled_side(pixels.height);
    let mut rgba = Vec::with_capacity(width * height * 4);

    for row in 0..height {
        let top = row as f64 * pixels.height as f64 / height as f64;
        let bottom = (row + 1) as f64 * pixels.height as f64 / height as f64;
        let block_rows = top.floor() as usize..(bottom.ceil() as usize).min(pixels.height);

        for column in 0..width {
            let left = column as f64 * pixels.width as f64 / width as f64;
            let right = (column + 1) as f64 * pixels.width as f64 / width as f64;
            let block_columns = left.floor() as usize..(right.ceil() as usize).min(pixels.width);
            let mut channel_sums = [0.0_f64; 4];

            for block_row in block_rows.clone() {
                let row_weight = bottom.min((block_row + 1) as f64) - top.max(block_row as f64);
                let row_start = block_row * pixels.width;
                for block_column in block_columns.clone() {
                    let column_weight =
                        right.min((block_column + 1) as f64) - left.max(block_column as f64);
                    let weight = row_weight * column_weight;
                    let offset = (row_start + block_column) * 4;
                    for (sum, &channel) in channel_sums
                        .iter_mut()
                        .zip(&pixels.rgba[offset..offset + 4])
                    {
                        *sum += f64::from(channel) * weight;
                    }
                }
            }

            let area = (bottom - top) * (right - left);
            rgba.extend(channel_sums.map(|sum| (sum / area).round() as u8));
        }
    }

    DisplayPixels {
        width,
        height,
        rgba,
    }
}

pub(super) fn fit_image_to_available_space(
    image_size: [usize; 2],
    pixel_aspect_ratio: Option<f64>,
    available_size: egui::Vec2,
) -> egui::Vec2 {
    let safe_available_size = egui::vec2(available_size.x.max(1.0), available_size.y.max(1.0));
    let proportions = egui::vec2(
        image_size[0] as f32,
        image_size[1] as f32 * pixel_aspect_ratio.unwrap_or(1.0) as f32,
    );
    if proportions.x <= 0.0 || proportions.y <= 0.0 {
        return safe_available_size;
    }
    let width_scale = safe_available_size.x / proportions.x;
    let height_scale = safe_available_size.y / proportions.y;
    let scale = width_scale.min(height_scale).max(0.0);
    proportions * scale
}

#[cfg(test)]
mod tests {
    use eframe::egui;

    use super::{ViewerImage, shrunk_to_texture_side};
    use crate::dicom::DisplayPixels;

    #[test]
    fn oversized_pixels_average_fractional_source_areas() {
        // Five gray pixels span three output texels, each covering 5/3 source pixels.
        let greys = [10_u8, 20, 30, 41, 50];
        let pixels = DisplayPixels {
            width: 5,
            height: 1,
            rgba: greys
                .iter()
                .flat_map(|&grey| [grey, grey, grey, 255])
                .collect(),
        };

        let shrunk = shrunk_to_texture_side(pixels, 3);

        assert_eq!([shrunk.width, shrunk.height], [3, 1]);
        assert_eq!(
            shrunk.rgba,
            [14, 14, 14, 255, 30, 30, 30, 255, 46, 46, 46, 255]
        );
    }

    fn pixels(
        width: usize,
        height: usize,
        pixel: impl Fn(usize, usize) -> [u8; 4],
    ) -> DisplayPixels {
        DisplayPixels {
            width,
            height,
            rgba: (0..height)
                .flat_map(|row| (0..width).map(move |column| (column, row)))
                .flat_map(|(column, row)| pixel(column, row))
                .collect(),
        }
    }

    /// A tall image averages all channels over the source areas it covers,
    /// with fractional rows contributing to both output rows.
    #[test]
    fn tall_pixels_average_each_channel_over_fractional_rows() {
        let tall = pixels(3, 5, |column, row| {
            let value = (10 * row + column) as u8;
            [value, 100 - value, column as u8 * 50, 200 + row as u8]
        });

        let shrunk = shrunk_to_texture_side(tall, 2);

        assert_eq!([shrunk.width, shrunk.height], [1, 2]);
        assert_eq!(shrunk.rgba, [9, 91, 50, 201, 33, 67, 50, 203]);
    }

    /// Crossing the texture limit by one pixel keeps nearly full resolution
    /// and retains fine alternating lines near the edges in either orientation.
    #[test]
    fn images_just_over_the_limit_retain_resolution_and_detail() {
        for (width, height, expected_size) in [(8193, 512, [8192, 512]), (512, 8193, [512, 8192])] {
            let source = pixels(width, height, |column, row| {
                let index = if width > height { column } else { row };
                let value = if index % 2 == 0 { 0 } else { 255 };
                [value, value, value, 200]
            });
            let shrunk = shrunk_to_texture_side(source, 8192);
            assert_eq!([shrunk.width, shrunk.height], expected_size);
            let offset = if width > height { 4 } else { shrunk.width * 4 };
            assert_eq!(&shrunk.rgba[..4], &[0, 0, 0, 200]);
            assert_eq!(&shrunk.rgba[offset..offset + 4], &[255, 255, 255, 200]);
            assert_eq!(&shrunk.rgba[shrunk.rgba.len() - 4..], &[0, 0, 0, 200]);
        }
    }

    /// Images at the limit keep every pixel; oversized images use the limit.
    #[test]
    fn only_images_over_the_limit_shrink() {
        let row = |width| pixels(width, 1, |column, _| [column as u8; 4]);

        let at_limit = shrunk_to_texture_side(row(4), 4);
        assert_eq!([at_limit.width, at_limit.height], [4, 1]);
        assert_eq!(at_limit.rgba, row(4).rgba);

        let over_limit = shrunk_to_texture_side(row(5), 4);
        assert_eq!([over_limit.width, over_limit.height], [4, 1]);

        let single = shrunk_to_texture_side(row(1), 0);
        assert_eq!([single.width, single.height], [1, 1]);
    }

    /// The image egui sends `texture` to the GPU in the pass's output.
    fn sent_image(context: &egui::Context, texture: &egui::TextureHandle) -> egui::ColorImage {
        let delta = context.tex_manager().write().take_delta();
        let (_, image_delta) = delta
            .set
            .iter()
            .rfind(|(id, _)| *id == texture.id())
            .expect("the texture is sent");
        assert!(image_delta.is_whole());
        let egui::ImageData::Color(image) = &image_delta.image;
        egui::ColorImage::clone(image)
    }

    /// Pixels drawn again for the image on screen reach its texture exactly as
    /// a fresh upload of them would: while egui still holds the image sent
    /// before or after it has sent it, over the texture limit or within it,
    /// and at a new size. The 614,400 pixel image is split between two threads
    /// on a machine that has them. egui needs a limit of at least 1024 for its
    /// own font texture.
    #[test]
    fn replaced_pixels_reach_the_texture_as_a_fresh_upload_would() {
        let pattern = |seed: usize| {
            move |column: usize, row: usize| {
                let value = (column * 7 + row * 13 + seed) as u8;
                [
                    value,
                    value ^ 0x5A,
                    (row + seed) as u8,
                    (column * 3 + seed) as u8,
                ]
            }
        };
        for (size, next_size, limit) in [
            ([1024, 600], [1024, 600], 4096),
            ([2048, 600], [2048, 600], 1024),
            ([3, 2], [5, 4], 1024),
        ] {
            let context = egui::Context::default();
            let _ = context.run_ui(
                egui::RawInput {
                    max_texture_side: Some(limit),
                    ..Default::default()
                },
                |_| {},
            );
            let fresh = |[width, height]: [usize; 2], seed| {
                let pixels = shrunk_to_texture_side(pixels(width, height, pattern(seed)), limit);
                egui::ColorImage::from_rgba_unmultiplied(
                    [pixels.width, pixels.height],
                    &pixels.rgba,
                )
            };
            let mut image =
                ViewerImage::upload(&context, "replaced", pixels(size[0], size[1], pattern(0)));

            // egui still holds the uploaded image.
            image.replace(&context, pixels(size[0], size[1], pattern(1)));
            assert_eq!(sent_image(&context, &image.texture), fresh(size, 1));

            image.replace(&context, pixels(size[0], size[1], pattern(2)));
            assert_eq!(sent_image(&context, &image.texture), fresh(size, 2));

            image.replace(&context, pixels(next_size[0], next_size[1], pattern(3)));
            assert_eq!(sent_image(&context, &image.texture), fresh(next_size, 3));
            assert_eq!(image.source_size, next_size);
        }
    }
}
