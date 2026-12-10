//! Copying or saving the viewer exactly as it is shown on screen, or the 2D
//! image at its own pixel size.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};

use anyhow::{Context as _, bail};
use eframe::egui;
use rfd::FileDialog;

use crate::app::DicronApp;
use crate::app::state::{ViewMode, ViewportTransform};
use crate::dicom::DisplayPixels;

/// Detail kept for text overlays; the encoder's default of 75 smears them.
const JPEG_QUALITY: u8 = 90;
/// The suggested name when no file is selected.
const FALLBACK_FILE_NAME: &str = "dicron-view.png";
/// How long the confirmation of an export stays, in seconds.
const NOTICE_SECONDS: f64 = 4.0;
/// The most pixels an image stretched to its pixel proportions may have:
/// 512 MiB as RGBA. Pixels may be up to a thousand times taller than wide,
/// which would stretch even a small image past any memory.
const MAX_STRETCHED_PIXELS: usize = 1 << 27;

/// What an export holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::app) enum ExportContent {
    /// The viewer exactly as shown, with its corner text, zoom, pan and 3D views.
    View,
    /// The 2D frame at its own pixel size, with the window, overlay plane,
    /// flips and rotation it is shown with.
    Image,
}

impl ExportContent {
    fn noun(self) -> &'static str {
        match self {
            Self::View => "view",
            Self::Image => "image",
        }
    }
}

/// Where an export goes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::app) enum ExportTarget {
    Clipboard,
    File,
}

/// How far an export of the view has come.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ExportStage {
    /// Chosen from the menu on `frame`, which still painted the open menu.
    Chosen { target: ExportTarget, frame: u64 },
    /// A screenshot of a later frame was requested and has not arrived yet.
    Capturing(ExportTarget),
}

/// Marks the screenshots requested for an export.
struct ExportScreenshot;

/// The confirmation of a finished export, shown until it is dismissed or
/// egui's input time reaches `expires_at`.
struct Notice {
    text: String,
    expires_at: f64,
}

pub(in crate::app) struct ExportState {
    /// The part of the window the viewer showed on the last frame, in points:
    /// the 2D image viewport without the slice scrollbar, or the 3D body.
    pub(in crate::app) view_rect: egui::Rect,
    notice: Option<Notice>,
    stage: Option<ExportStage>,
    /// Saves are written on worker threads, which report their confirmation
    /// or error here.
    saved_sender: Sender<Result<String, String>>,
    saved_receiver: Receiver<Result<String, String>>,
}

impl Default for ExportState {
    fn default() -> Self {
        let (saved_sender, saved_receiver) = mpsc::channel();

        Self {
            view_rect: egui::Rect::NOTHING,
            notice: None,
            stage: None,
            saved_sender,
            saved_receiver,
        }
    }
}

impl ExportState {
    /// The confirmation of the last finished export, while it is shown.
    pub(in crate::app) fn notice(&self) -> Option<&str> {
        self.notice.as_ref().map(|notice| notice.text.as_str())
    }

    pub(in crate::app) fn dismiss_notice(&mut self) {
        self.notice = None;
    }
}

impl DicronApp {
    /// Whether the viewer shows an image to export: a loaded 2D image, or the
    /// 3D workspace of the selected series. A collapsed viewer shows nothing,
    /// even though the image it showed is kept for when it is restored.
    pub(in crate::app) fn can_export_view(&self) -> bool {
        if self.panel_layout.viewer_collapsed() {
            return false;
        }
        match self.three_d.view_mode {
            ViewMode::TwoD => self.loaded_image.is_some(),
            ViewMode::ThreeD(_) => self.workspace_shows_selection(),
        }
    }

    /// Whether the viewer shows a 2D image, which can be exported at its own
    /// size.
    pub(in crate::app) fn can_export_image(&self) -> bool {
        !self.panel_layout.viewer_collapsed()
            && self.three_d.view_mode == ViewMode::TwoD
            && self.loaded_image.is_some()
    }

    /// Export the view as the next frames show it. The frame that chose the
    /// export still paints the open menu, so it is not the one captured.
    pub(in crate::app) fn choose_view_export(
        &mut self,
        context: &egui::Context,
        target: ExportTarget,
    ) {
        self.export.stage = Some(ExportStage::Chosen {
            target,
            frame: context.cumulative_frame_nr(),
        });
        self.export.notice = None;
        context.request_repaint();
    }

    /// Copy or save the 2D frame on screen at its own pixel size.
    pub(in crate::app) fn export_image(&mut self, context: &egui::Context, target: ExportTarget) {
        self.export.notice = None;

        match self.shown_image_at_own_size() {
            Ok(image) => self.deliver_export(context, ExportContent::Image, target, image),
            Err(error) => {
                self.error_message = Some(format!("Failed to export the image: {error:#}"));
            }
        }
    }

    /// Move exports on by one step, before the frame paints anything.
    pub(in crate::app) fn advance_export(&mut self, context: &egui::Context) {
        self.receive_saved_exports(context);
        self.expire_notice(context);

        match self.export.stage {
            Some(ExportStage::Chosen { target, frame })
                if context.cumulative_frame_nr() > frame =>
            {
                context.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::new(
                    ExportScreenshot,
                )));
                self.export.stage = Some(ExportStage::Capturing(target));
            }
            Some(ExportStage::Capturing(target)) => {
                if let Some(screenshot) = export_screenshot(context) {
                    self.export.stage = None;
                    self.finish_view_export(context, target, &screenshot);
                }
            }
            Some(ExportStage::Chosen { .. }) | None => {}
        }
    }

    /// Crop the screenshot to the viewer, which the frame it shows recorded.
    fn finish_view_export(
        &mut self,
        context: &egui::Context,
        target: ExportTarget,
        screenshot: &egui::ColorImage,
    ) {
        let Some(view) = crop_to_view(
            screenshot,
            self.export.view_rect,
            context.pixels_per_point(),
        ) else {
            self.error_message = Some("The view could not be captured.".to_owned());
            return;
        };

        self.deliver_export(context, ExportContent::View, target, view);
    }

    /// Put an exported image on the clipboard, or save it where the user
    /// chooses.
    fn deliver_export(
        &mut self,
        context: &egui::Context,
        content: ExportContent,
        target: ExportTarget,
        image: egui::ColorImage,
    ) {
        match target {
            ExportTarget::Clipboard => {
                let notice = export_notice("Copied", content, "the clipboard", image.size);
                context.copy_image(image);
                self.show_export_notice(context, notice);
            }
            ExportTarget::File => {
                if let Some(path) = self.choose_save_path(content) {
                    self.write_export_in_background(context, content, path, image);
                }
            }
        }
    }

    /// Ask where to save, starting in the folder used last; `None` when the
    /// dialog is cancelled.
    fn choose_save_path(&mut self, content: ExportContent) -> Option<PathBuf> {
        let title = match content {
            ExportContent::View => "Save View",
            ExportContent::Image => "Save Image",
        };
        let mut file_dialog = FileDialog::new()
            .set_title(title)
            .add_filter("PNG image", &["png"])
            .add_filter("JPEG image", &["jpg", "jpeg"])
            .set_file_name(default_image_file_name(self.selected_dicom_path.as_deref()));

        if let Some(save_image_directory) = &self.settings.save_image_directory {
            file_dialog = file_dialog.set_directory(save_image_directory);
        }

        let path = file_dialog.save_file()?;
        self.settings.remember_save_image_path(&path);
        Some(path)
    }

    /// Encode and write the image off the UI thread; a large JPEG takes a
    /// noticeable moment.
    fn write_export_in_background(
        &self,
        context: &egui::Context,
        content: ExportContent,
        path: PathBuf,
        image: egui::ColorImage,
    ) {
        let sender = self.export.saved_sender.clone();
        let context = context.clone();

        std::thread::spawn(move || {
            let result = write_image(&path, &image)
                .map(|()| export_notice("Saved", content, &path.display().to_string(), image.size))
                .map_err(|error| format!("Failed to save the image: {error:#}"));
            let _ = sender.send(result);
            context.request_repaint();
        });
    }

    fn receive_saved_exports(&mut self, context: &egui::Context) {
        while let Ok(result) = self.export.saved_receiver.try_recv() {
            match result {
                Ok(notice) => self.show_export_notice(context, notice),
                Err(error) => self.error_message = Some(error),
            }
        }
    }

    /// Show `text` as the confirmation of an export, replacing any earlier
    /// one, for [`NOTICE_SECONDS`].
    fn show_export_notice(&mut self, context: &egui::Context, text: String) {
        let expires_at = context.input(|input| input.time) + NOTICE_SECONDS;
        self.export.notice = Some(Notice { text, expires_at });
        context.request_repaint_after_secs(NOTICE_SECONDS as f32);
    }

    /// Remove the confirmation once it has expired; until then, ask for a
    /// frame when it does, so it goes away without any input.
    fn expire_notice(&mut self, context: &egui::Context) {
        let Some(notice) = &self.export.notice else {
            return;
        };

        let remaining = notice.expires_at - context.input(|input| input.time);
        if remaining > 0.0 {
            context.request_repaint_after_secs(remaining as f32);
        } else {
            self.export.notice = None;
        }
    }

    /// The frame on screen at its own pixel size, rendered on the CPU even
    /// when its texture was reduced to fit the GPU: with the window and
    /// overlay plane it is shown with, stretched to the proportions of its
    /// pixels, then turned and mirrored as the viewer shows it. Zoom, pan and
    /// the viewer's size play no part.
    fn shown_image_at_own_size(&mut self) -> anyhow::Result<egui::ColorImage> {
        let Some(rendered) = self.render_shown_frame() else {
            bail!("the image on screen is no longer loaded");
        };
        let pixel_aspect_ratio = self
            .metadata
            .overlay
            .as_ref()
            .and_then(|metadata| metadata.pixel_aspect_ratio);
        let pixels = stretched_to_pixel_proportions(rendered?, pixel_aspect_ratio)?;

        Ok(oriented(&pixels, self.viewport_transform))
    }
}

/// The confirmation of an export: what went where, and its size in pixels.
fn export_notice(
    verb: &str,
    content: ExportContent,
    destination: &str,
    [width, height]: [usize; 2],
) -> String {
    format!(
        "{verb} the {} to {destination} ({width} × {height} px).",
        content.noun()
    )
}

/// The size at which `[columns, rows]` pixels, `pixel_aspect_ratio` times as
/// tall as they are wide, keep the proportions the viewer shows them with.
/// The side across the pixels' short edge grows; neither side shrinks.
fn proportional_size([columns, rows]: [usize; 2], pixel_aspect_ratio: Option<f64>) -> [usize; 2] {
    match pixel_aspect_ratio {
        Some(ratio) if ratio > 1.0 => [columns, (rows as f64 * ratio).round() as usize],
        Some(ratio) if ratio < 1.0 => [(columns as f64 / ratio).round() as usize, rows],
        _ => [columns, rows],
    }
}

/// `pixels` stretched to the proportions of their pixels, or unchanged when
/// those are square.
fn stretched_to_pixel_proportions(
    pixels: DisplayPixels,
    pixel_aspect_ratio: Option<f64>,
) -> anyhow::Result<DisplayPixels> {
    let size @ [width, height] =
        proportional_size([pixels.width, pixels.height], pixel_aspect_ratio);
    if size == [pixels.width, pixels.height] {
        return Ok(pixels);
    }
    if width
        .checked_mul(height)
        .is_none_or(|count| count > MAX_STRETCHED_PIXELS)
    {
        bail!(
            "stretched to the proportions of its pixels it would be {width} × {height} px, \
             too large to export"
        );
    }

    Ok(linearly_resampled(&pixels, size))
}

/// `pixels` resampled to `[width, height]`, interpolating linearly between
/// the centres of neighbouring pixels as the viewer's texture sampling does.
fn linearly_resampled(pixels: &DisplayPixels, [width, height]: [usize; 2]) -> DisplayPixels {
    let channel = |column: usize, row: usize, channel: usize| {
        f32::from(pixels.rgba[(row * pixels.width + column) * 4 + channel])
    };
    let columns: Vec<_> = (0..width)
        .map(|column| source_span(column, width, pixels.width))
        .collect();
    let mut rgba = Vec::with_capacity(width * height * 4);

    for row in 0..height {
        let (top, bottom, down) = source_span(row, height, pixels.height);
        for &(left, right, across) in &columns {
            for index in 0..4 {
                let upper = lerp(
                    channel(left, top, index),
                    channel(right, top, index),
                    across,
                );
                let lower = lerp(
                    channel(left, bottom, index),
                    channel(right, bottom, index),
                    across,
                );
                rgba.push(lerp(upper, lower, down).round() as u8);
            }
        }
    }

    DisplayPixels {
        width,
        height,
        rgba,
    }
}

/// The two source pixels on either side of the centre of pixel `output` of
/// `output_len`, spread over `source_len`, and how far that centre lies
/// from the first towards the second. Past the outer centres both are the
/// edge pixel.
fn source_span(output: usize, output_len: usize, source_len: usize) -> (usize, usize, f32) {
    let centre = ((output as f64 + 0.5) * source_len as f64 / output_len as f64 - 0.5).max(0.0);
    let first = (centre.floor() as usize).min(source_len - 1);
    let second = (first + 1).min(source_len - 1);

    (first, second, (centre - first as f64) as f32)
}

fn lerp(from: f32, to: f32, fraction: f32) -> f32 {
    from + (to - from) * fraction
}

/// `pixels` turned clockwise by the transform's quarter turns, then mirrored
/// on screen by its flips, as the viewer paints them.
fn oriented(pixels: &DisplayPixels, transform: ViewportTransform) -> egui::ColorImage {
    let quarters = transform.rotation_quarters % 4;
    let [width, height] = if quarters.is_multiple_of(2) {
        [pixels.width, pixels.height]
    } else {
        [pixels.height, pixels.width]
    };
    let mut colours = Vec::with_capacity(width * height);

    for screen_y in 0..height {
        for screen_x in 0..width {
            let x = if transform.flip_horizontal {
                width - 1 - screen_x
            } else {
                screen_x
            };
            let y = if transform.flip_vertical {
                height - 1 - screen_y
            } else {
                screen_y
            };
            let (column, row) = match quarters {
                0 => (x, y),
                1 => (y, pixels.height - 1 - x),
                2 => (pixels.width - 1 - x, pixels.height - 1 - y),
                _ => (pixels.width - 1 - y, x),
            };
            let offset = (row * pixels.width + column) * 4;
            let [red, green, blue, alpha] = pixels.rgba[offset..offset + 4]
                .try_into()
                .expect("four channels a pixel");
            colours.push(egui::Color32::from_rgba_unmultiplied(
                red, green, blue, alpha,
            ));
        }
    }

    egui::ColorImage::new([width, height], colours)
}

/// The screenshot requested for an export, if this frame received it.
fn export_screenshot(context: &egui::Context) -> Option<Arc<egui::ColorImage>> {
    context.input(|input| {
        input.events.iter().find_map(|event| match event {
            egui::Event::Screenshot {
                user_data, image, ..
            } if user_data
                .data
                .as_ref()
                .is_some_and(|data| data.is::<ExportScreenshot>()) =>
            {
                Some(Arc::clone(image))
            }
            _ => None,
        })
    })
}

/// The part of the screenshot inside `view_rect`.
fn crop_to_view(
    screenshot: &egui::ColorImage,
    view_rect: egui::Rect,
    pixels_per_point: f32,
) -> Option<egui::ColorImage> {
    let (origin, size) = view_pixel_region(view_rect, pixels_per_point, screenshot.size)?;
    Some(screenshot.region_by_pixels(origin, size))
}

/// The origin and size, in physical pixels, of `view_rect` given in points.
/// Each edge rounds to the nearest pixel boundary and is clamped to the
/// screenshot; `None` when nothing of it is left.
fn view_pixel_region(
    view_rect: egui::Rect,
    pixels_per_point: f32,
    [width, height]: [usize; 2],
) -> Option<([usize; 2], [usize; 2])> {
    // A float to integer cast saturates: below zero becomes zero.
    let edge =
        |points: f32, limit: usize| ((points * pixels_per_point).round() as usize).min(limit);
    let left = edge(view_rect.min.x, width);
    let right = edge(view_rect.max.x, width);
    let top = edge(view_rect.min.y, height);
    let bottom = edge(view_rect.max.y, height);

    (left < right && top < bottom).then(|| ([left, top], [right - left, bottom - top]))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ImageFileFormat {
    Png,
    Jpeg,
}

impl ImageFileFormat {
    /// JPEG for a `.jpg` or `.jpeg` name, PNG for any other.
    fn for_path(path: &Path) -> Self {
        let is_jpeg = path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                extension.eq_ignore_ascii_case("jpg") || extension.eq_ignore_ascii_case("jpeg")
            });

        if is_jpeg { Self::Jpeg } else { Self::Png }
    }
}

/// The name the save dialog suggests: the selected file's name with its
/// `.dcm` or `.dicom` extension replaced by `.png`. Any other name keeps its
/// whole text, so files named by UID, whose last component looks like an
/// extension, do not collide.
fn default_image_file_name(selected_dicom_path: Option<&Path>) -> String {
    let Some(file_name) = selected_dicom_path.and_then(Path::file_name) else {
        return FALLBACK_FILE_NAME.to_owned();
    };
    let file_name = Path::new(file_name);

    let is_dicom_extension = file_name
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("dcm") || extension.eq_ignore_ascii_case("dicom")
        });
    let base_name = if is_dicom_extension {
        file_name.file_stem().unwrap_or_default()
    } else {
        file_name.as_os_str()
    };

    format!("{}.png", base_name.to_string_lossy())
}

/// Write the opaque pixels as shown, as PNG or JPEG by the file name.
fn write_image(path: &Path, view: &egui::ColorImage) -> anyhow::Result<()> {
    let image = image::RgbImage::from_fn(view.width() as u32, view.height() as u32, |x, y| {
        let pixel = view[(x as usize, y as usize)];
        image::Rgb([pixel.r(), pixel.g(), pixel.b()])
    });

    let file = std::fs::File::create(path)
        .with_context(|| format!("could not create {}", path.display()))?;
    let mut writer = std::io::BufWriter::new(file);

    match ImageFileFormat::for_path(path) {
        ImageFileFormat::Png => {
            image.write_with_encoder(image::codecs::png::PngEncoder::new(&mut writer))?;
        }
        ImageFileFormat::Jpeg => image.write_with_encoder(
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, JPEG_QUALITY),
        )?,
    }

    writer
        .flush()
        .with_context(|| format!("could not write {}", path.display()))
}

#[cfg(test)]
pub(in crate::app) mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
    use dicom_dictionary_std::{tags, uids};
    use dicom_object::{DefaultDicomObject, FileDicomObject, FileMetaTableBuilder};

    use super::*;
    use crate::app::state::{ThreeDMode, WindowPreset};
    use crate::dicom::{DecodedFrame, DicomWindow, load_dicom_frame, render_frame};

    fn rect(min: [f32; 2], max: [f32; 2]) -> egui::Rect {
        egui::Rect::from_min_max(min.into(), max.into())
    }

    #[test]
    fn the_view_maps_to_the_pixels_it_covers_at_whole_scales() {
        let view = rect([300.0, 80.0], [900.0, 680.0]);

        assert_eq!(
            view_pixel_region(view, 1.0, [1200, 700]),
            Some(([300, 80], [600, 600]))
        );
        assert_eq!(
            view_pixel_region(view, 2.0, [2400, 1400]),
            Some(([600, 160], [1200, 1200]))
        );
    }

    /// At a fractional scale each edge goes to the nearest pixel boundary, so
    /// the region neither drops a row the view mostly covers nor takes in
    /// one it barely touches.
    #[test]
    fn fractional_scales_round_each_edge_to_the_nearest_pixel() {
        // At 1.25: 100.6 -> 125.75 -> 126, 50.2 -> 62.75 -> 63,
        // 501.0 -> 626.25 -> 626 and 351.0 -> 438.75 -> 439.
        assert_eq!(
            view_pixel_region(rect([100.6, 50.2], [501.0, 351.0]), 1.25, [1500, 875]),
            Some(([126, 63], [500, 376]))
        );
        // At 1.5: 333.0 -> 499.5 -> 500 and 10.4 -> 15.6 -> 16.
        assert_eq!(
            view_pixel_region(rect([0.0, 10.4], [333.0, 20.0]), 1.5, [1800, 1050]),
            Some(([0, 16], [500, 14]))
        );
    }

    #[test]
    fn the_region_is_clamped_to_the_screenshot() {
        assert_eq!(
            view_pixel_region(rect([-20.0, -5.0], [700.0, 500.0]), 1.0, [600, 400]),
            Some(([0, 0], [600, 400]))
        );
        assert_eq!(
            view_pixel_region(rect([590.0, 390.0], [700.0, 500.0]), 1.0, [600, 400]),
            Some(([590, 390], [10, 10]))
        );
    }

    #[test]
    fn a_view_outside_the_screenshot_or_without_area_has_no_region() {
        assert_eq!(
            view_pixel_region(rect([700.0, 0.0], [800.0, 100.0]), 1.0, [600, 400]),
            None
        );
        assert_eq!(
            view_pixel_region(rect([100.0, 100.0], [100.2, 300.0]), 1.0, [600, 400]),
            None
        );
        assert_eq!(
            view_pixel_region(egui::Rect::NOTHING, 1.0, [600, 400]),
            None
        );
    }

    /// Each pixel's colour names its own column and row.
    fn coordinate_image([width, height]: [usize; 2]) -> egui::ColorImage {
        let pixels = (0..height)
            .flat_map(|row| (0..width).map(move |column| (column, row)))
            .map(|(column, row)| egui::Color32::from_rgb(column as u8, row as u8, 255))
            .collect();
        egui::ColorImage::new([width, height], pixels)
    }

    #[test]
    fn the_crop_keeps_the_pixels_inside_the_view() {
        let screenshot = coordinate_image([8, 6]);

        let view = crop_to_view(&screenshot, rect([1.0, 1.0], [2.5, 2.0]), 2.0).unwrap();

        assert_eq!(view.size, [3, 2]);
        let columns_and_rows: Vec<_> = view.pixels.iter().map(|p| (p.r(), p.g())).collect();
        assert_eq!(
            columns_and_rows,
            [(2, 2), (3, 2), (4, 2), (2, 3), (3, 3), (4, 3)]
        );
    }

    #[test]
    fn only_jpg_and_jpeg_names_are_saved_as_jpeg() {
        for (name, format) in [
            ("view.jpg", ImageFileFormat::Jpeg),
            ("view.JPG", ImageFileFormat::Jpeg),
            ("view.jpeg", ImageFileFormat::Jpeg),
            ("view.Jpeg", ImageFileFormat::Jpeg),
            ("view.png", ImageFileFormat::Png),
            ("view.PNG", ImageFileFormat::Png),
            ("view", ImageFileFormat::Png),
            ("view.bmp", ImageFileFormat::Png),
            ("view.jpg.png", ImageFileFormat::Png),
            ("jpg", ImageFileFormat::Png),
        ] {
            assert_eq!(ImageFileFormat::for_path(Path::new(name)), format, "{name}");
        }
    }

    #[test]
    fn the_suggested_name_follows_the_selected_file() {
        let name = |path: &str| default_image_file_name(Some(Path::new(path)));

        assert_eq!(
            name("/data/Head-Neck-CTA/IM-0602-0266.dcm"),
            "IM-0602-0266.png"
        );
        assert_eq!(name("/data/CT/SLICE_001.DCM"), "SLICE_001.png");
        assert_eq!(name("/data/CT/slice.dicom"), "slice.png");
        assert_eq!(name("/data/DICOM/IM000001"), "IM000001.png");
        assert_eq!(
            name("/data/1.2.840.113619.2.55.3.604688119.969.320"),
            "1.2.840.113619.2.55.3.604688119.969.320.png"
        );
        assert_eq!(default_image_file_name(None), "dicron-view.png");
    }

    fn temporary_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("dicron-export-{}-{name}", std::process::id()))
    }

    /// A PNG keeps every pixel; a JPEG of flat colours stays close to them.
    #[test]
    fn saved_files_hold_the_view_in_the_format_their_name_asks_for() {
        let red = egui::Color32::from_rgb(200, 30, 40);
        let blue = egui::Color32::from_rgb(20, 60, 220);
        let pixels = (0..24 * 16)
            .map(|index| if index % 24 < 12 { red } else { blue })
            .collect();
        let view = egui::ColorImage::new([24, 16], pixels);

        for (name, format) in [
            ("view.png", image::ImageFormat::Png),
            ("view.jpeg", image::ImageFormat::Jpeg),
            ("view-without-extension", image::ImageFormat::Png),
        ] {
            let path = temporary_path(name);
            write_image(&path, &view).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            std::fs::remove_file(&path).unwrap();

            assert_eq!(image::guess_format(&bytes).unwrap(), format, "{name}");
            let saved = image::load_from_memory(&bytes).unwrap().to_rgb8();
            assert_eq!(saved.dimensions(), (24, 16), "{name}");

            let tolerance = if format == image::ImageFormat::Png {
                0
            } else {
                12
            };
            for (x, y, expected) in [(2, 3, red), (21, 12, blue)] {
                let image::Rgb(actual) = *saved.get_pixel(x, y);
                let expected = [expected.r(), expected.g(), expected.b()];
                for (actual, expected) in actual.into_iter().zip(expected) {
                    assert!(
                        actual.abs_diff(expected) <= tolerance,
                        "{name} at ({x}, {y}): {actual} vs {expected}"
                    );
                }
            }
        }
    }

    fn run_frame(context: &egui::Context, app: &mut DicronApp) {
        let _ = context.run_ui(egui::RawInput::default(), |ui| {
            app.advance_export(ui.ctx());
        });
    }

    /// Writing runs off the UI thread; a later frame reports where it went
    /// and how large it is.
    #[test]
    fn a_finished_save_is_confirmed_and_a_failed_one_is_reported() {
        let context = egui::Context::default();
        let mut app = DicronApp::default();
        let image = egui::ColorImage::filled([4, 3], egui::Color32::WHITE);

        for (content, noun) in [
            (ExportContent::View, "view"),
            (ExportContent::Image, "image"),
        ] {
            let path = temporary_path(&format!("confirmed-{noun}.png"));
            app.write_export_in_background(&context, content, path.clone(), image.clone());
            while app.export.notice().is_none() && app.error_message.is_none() {
                run_frame(&context, &mut app);
            }
            assert!(path.is_file());
            std::fs::remove_file(&path).unwrap();
            assert_eq!(
                app.export.notice(),
                Some(format!("Saved the {noun} to {} (4 × 3 px).", path.display()).as_str())
            );
            assert_eq!(app.error_message, None);
            app.export.dismiss_notice();
        }

        let unwritable = temporary_path("missing-folder").join("view.png");
        app.write_export_in_background(&context, ExportContent::Image, unwritable, image);
        while app.export.notice().is_none() && app.error_message.is_none() {
            run_frame(&context, &mut app);
        }
        assert_eq!(app.export.notice(), None);
        assert!(
            app.error_message.as_deref().is_some_and(
                |error| error.starts_with("Failed to save the image: could not create")
            ),
            "{:?}",
            app.error_message
        );
    }

    fn app_showing_an_image(context: &egui::Context) -> DicronApp {
        let mut app = DicronApp::default();
        app.loaded_image = Some(crate::app::ui::ViewerImage::upload(
            context,
            "export-test",
            crate::dicom::DisplayPixels {
                width: 2,
                height: 2,
                rgba: vec![255; 16],
            },
        ));
        app
    }

    #[test]
    fn the_view_and_the_image_can_be_exported_while_a_2d_image_is_shown() {
        let context = egui::Context::default();
        let nothing_shown = DicronApp::default();
        assert!(!nothing_shown.can_export_view());
        assert!(!nothing_shown.can_export_image());

        let mut app = app_showing_an_image(&context);
        assert!(app.can_export_view());
        assert!(app.can_export_image());

        // The collapsed viewer keeps the image for later but shows nothing.
        app.panel_layout.viewer_covered_by = Some(crate::app::state::ResizeSide::Left);
        assert!(!app.can_export_view());
        assert!(!app.can_export_image());
        app.panel_layout.viewer_covered_by = None;
        assert!(app.can_export_view());
        assert!(app.can_export_image());

        // 3D replaces the 2D image, which stays loaded behind it; this
        // workspace has not been prepared.
        app.three_d.view_mode = ViewMode::ThreeD(ThreeDMode::Mpr);
        assert!(!app.can_export_view());
        assert!(!app.can_export_image());
    }

    fn copied_images(output: &egui::FullOutput) -> Vec<egui::ColorImage> {
        output
            .platform_output
            .commands
            .iter()
            .filter_map(|command| match command {
                egui::OutputCommand::CopyImage(image) => Some(image.clone()),
                _ => None,
            })
            .collect()
    }

    /// The screenshot is asked for on the frame after the one that chose the
    /// export, and a screenshot someone else asked for is not taken for it.
    #[test]
    fn only_the_requested_screenshot_finishes_an_export() {
        fn frame(
            context: &egui::Context,
            app: &mut DicronApp,
            events: Vec<egui::Event>,
        ) -> egui::FullOutput {
            let input = egui::RawInput {
                screen_rect: Some(rect([0.0, 0.0], [40.0, 30.0])),
                events,
                ..Default::default()
            };
            context.run_ui(input, |ui| {
                app.advance_export(ui.ctx());
                // What the viewer records as it paints.
                app.export.view_rect = rect([10.0, 5.0], [30.0, 25.0]);
            })
        }

        let context = egui::Context::default();
        let mut app = app_showing_an_image(&context);
        let screenshot = Arc::new(coordinate_image([40, 30]));
        let screenshot_event = |user_data| egui::Event::Screenshot {
            viewport_id: egui::ViewportId::ROOT,
            user_data,
            image: Arc::clone(&screenshot),
        };

        let chosen = context.run_ui(egui::RawInput::default(), |ui| {
            app.choose_view_export(ui.ctx(), ExportTarget::Clipboard);
            // A second pass of the same frame must not request it either.
            app.advance_export(ui.ctx());
        });
        assert!(
            !chosen.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .iter()
                .any(|command| matches!(command, egui::ViewportCommand::Screenshot(_))),
            "the frame that chose the export painted the menu"
        );
        let requested = frame(&context, &mut app, Vec::new());
        let user_data = requested.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .iter()
            .find_map(|command| match command {
                egui::ViewportCommand::Screenshot(user_data) => Some(user_data.clone()),
                _ => None,
            })
            .expect("a screenshot is requested");

        let foreign = frame(
            &context,
            &mut app,
            vec![screenshot_event(egui::UserData::new("another"))],
        );
        assert!(copied_images(&foreign).is_empty());
        assert_eq!(app.export.notice(), None);

        let answered = frame(&context, &mut app, vec![screenshot_event(user_data)]);
        let copied = copied_images(&answered);
        assert_eq!(copied.len(), 1);
        assert_eq!(copied[0].size, [20, 20]);
        assert_eq!((copied[0].pixels[0].r(), copied[0].pixels[0].g()), (10, 5));
        assert_eq!(
            app.export.notice(),
            Some("Copied the view to the clipboard (20 × 20 px).")
        );

        let later = frame(
            &context,
            &mut app,
            vec![screenshot_event(egui::UserData::default())],
        );
        assert!(copied_images(&later).is_empty(), "one export copies once");
    }

    static NEXT_TEST_IMAGE: AtomicUsize = AtomicUsize::new(0);

    /// An 8-bit MONOCHROME2 image of `values`, a row at a time.
    fn grayscale_image(columns: u16, rows: u16, values: Vec<u8>) -> DefaultDicomObject {
        let meta = FileMetaTableBuilder::new()
            .transfer_syntax(uids::EXPLICIT_VR_LITTLE_ENDIAN)
            .media_storage_sop_class_uid(uids::SECONDARY_CAPTURE_IMAGE_STORAGE)
            .media_storage_sop_instance_uid("2.25.700")
            .build()
            .unwrap();
        let mut object = FileDicomObject::new_empty_with_meta(meta);
        for (tag, value) in [
            (tags::ROWS, rows),
            (tags::COLUMNS, columns),
            (tags::SAMPLES_PER_PIXEL, 1),
            (tags::BITS_ALLOCATED, 8),
            (tags::BITS_STORED, 8),
            (tags::HIGH_BIT, 7),
            (tags::PIXEL_REPRESENTATION, 0),
        ] {
            object.put_element(DataElement::new(tag, VR::US, PrimitiveValue::from(value)));
        }
        object.put_element(DataElement::new(
            tags::PHOTOMETRIC_INTERPRETATION,
            VR::CS,
            PrimitiveValue::from("MONOCHROME2"),
        ));
        object.put_element(DataElement::new(
            tags::PIXEL_DATA,
            VR::OB,
            PrimitiveValue::from(values),
        ));
        object
    }

    /// Load `object` into `app` from a file, as the viewer does, and return
    /// its frame decoded apart from the app.
    fn load_image(
        context: &egui::Context,
        app: &mut DicronApp,
        object: &DefaultDicomObject,
    ) -> DecodedFrame {
        let sequence = NEXT_TEST_IMAGE.fetch_add(1, Ordering::Relaxed);
        let path = temporary_path(&format!("image-{sequence}.dcm"));
        object.write_to_file(&path).unwrap();
        let shown = app.load_dicom_path(context, path.clone(), 0, None);
        let loaded = load_dicom_frame(&path, 0);
        std::fs::remove_file(&path).unwrap();
        assert!(shown, "{:?}", app.error_message);
        loaded.unwrap().frame
    }

    /// Load into `app` a 3 x 2 image of distinct values, 0 50 100 over 150
    /// 200 250, whose overlay plane marks the 50, with `pixel_spacing` when
    /// given. Returns its frame decoded apart from the app.
    pub(in crate::app) fn load_test_image(
        context: &egui::Context,
        app: &mut DicronApp,
        pixel_spacing: Option<&str>,
    ) -> DecodedFrame {
        let mut object = grayscale_image(3, 2, vec![0, 50, 100, 150, 200, 250]);
        for (element, value) in [(0x0010, 2_u16), (0x0011, 3)] {
            object.put_element(DataElement::new(
                Tag(0x6000, element),
                VR::US,
                PrimitiveValue::from(value),
            ));
        }
        // The second bit: row 0, column 1.
        object.put_element(DataElement::new(
            Tag(0x6000, 0x3000),
            VR::OB,
            PrimitiveValue::from(vec![0b0000_0010_u8]),
        ));
        if let Some(pixel_spacing) = pixel_spacing {
            object.put_element(DataElement::new(
                tags::PIXEL_SPACING,
                VR::DS,
                PrimitiveValue::from(pixel_spacing),
            ));
        }

        load_image(context, app, &object)
    }

    pub(in crate::app) fn colours(pixels: &DisplayPixels) -> Vec<egui::Color32> {
        pixels
            .rgba
            .chunks_exact(4)
            .map(|pixel| {
                egui::Color32::from_rgba_unmultiplied(pixel[0], pixel[1], pixel[2], pixel[3])
            })
            .collect()
    }

    /// Copy the image on a frame of its own, returning what reached the
    /// clipboard.
    fn copy_image(context: &egui::Context, app: &mut DicronApp) -> Vec<egui::ColorImage> {
        let output = context.run_ui(egui::RawInput::default(), |ui| {
            app.export_image(ui.ctx(), ExportTarget::Clipboard);
        });
        copied_images(&output)
    }

    /// The image is the frame rendered at Columns x Rows with the window and
    /// overlay plane it is shown with, whatever the zoom and pan.
    #[test]
    fn the_image_is_copied_at_its_own_size_with_its_window_and_overlay() {
        let context = egui::Context::default();
        let mut app = DicronApp::default();
        let frame = load_test_image(&context, &mut app, None);
        app.viewport_transform.zoom = 3.5;
        app.viewport_transform.pan = egui::vec2(-40.0, 25.0);

        let copied = copy_image(&context, &mut app);
        let rendered = render_frame(&frame, None).unwrap();
        assert_eq!(copied.len(), 1);
        assert_eq!(copied[0].size, [3, 2]);
        assert_eq!(copied[0].pixels, colours(&rendered));
        // The overlay plane marks the 50, which the frame's window draws dark.
        assert_eq!(copied[0].pixels[1], egui::Color32::WHITE);
        assert!(copied[0].pixels[0].r() < 128 && copied[0].pixels[2].r() < 128);
        assert_eq!(
            app.export.notice(),
            Some("Copied the image to the clipboard (3 × 2 px).")
        );

        app.apply_window_preset(&context, WindowPreset::Skull);
        let copied = copy_image(&context, &mut app);
        let skull = render_frame(
            &frame,
            Some(DicomWindow {
                center: 25.0,
                width: 95.0,
            }),
        )
        .unwrap();
        assert_ne!(colours(&skull), colours(&rendered));
        assert_eq!(copied[0].pixels, colours(&skull));
    }

    /// An image wider than the GPU takes is shown reduced, yet copied whole.
    #[test]
    fn an_image_reduced_for_the_gpu_is_copied_at_full_size() {
        let context = egui::Context::default();
        // A GPU that takes textures of 1024 texels a side.
        let _ = context.run_ui(
            egui::RawInput {
                max_texture_side: Some(1024),
                ..Default::default()
            },
            |_| {},
        );
        let mut app = DicronApp::default();
        let values = (0..1030_u32).map(|column| (column % 256) as u8).collect();
        let frame = load_image(&context, &mut app, &grayscale_image(1030, 1, values));
        assert_eq!(app.loaded_image.as_ref().unwrap().texture.size(), [1024, 1]);

        let copied = copy_image(&context, &mut app);

        assert_eq!(copied[0].size, [1030, 1]);
        assert_eq!(
            copied[0].pixels,
            colours(&render_frame(&frame, None).unwrap())
        );
    }

    /// A clockwise quarter turn brings the bottom-left pixel to the top left,
    /// and the flips mirror what is on screen after the turn, as the viewer
    /// paints them.
    #[test]
    fn the_image_is_turned_and_mirrored_as_the_viewer_shows_it() {
        // Each pixel's red value is its index: 0 1 2 over 3 4 5.
        let pixels = DisplayPixels {
            width: 3,
            height: 2,
            rgba: (0..6).flat_map(|index| [index, 0, 0, 255]).collect(),
        };
        let view = |flip_horizontal, flip_vertical, rotation_quarters| ViewportTransform {
            flip_horizontal,
            flip_vertical,
            rotation_quarters,
            ..Default::default()
        };

        for (transform, rows) in [
            (view(false, false, 0), vec![vec![0, 1, 2], vec![3, 4, 5]]),
            (
                view(false, false, 1),
                vec![vec![3, 0], vec![4, 1], vec![5, 2]],
            ),
            (view(false, false, 2), vec![vec![5, 4, 3], vec![2, 1, 0]]),
            (
                view(false, false, 3),
                vec![vec![2, 5], vec![1, 4], vec![0, 3]],
            ),
            (view(true, false, 0), vec![vec![2, 1, 0], vec![5, 4, 3]]),
            (view(false, true, 0), vec![vec![3, 4, 5], vec![0, 1, 2]]),
            (
                view(true, false, 1),
                vec![vec![0, 3], vec![1, 4], vec![2, 5]],
            ),
            (
                view(false, true, 1),
                vec![vec![5, 2], vec![4, 1], vec![3, 0]],
            ),
            (
                view(true, true, 3),
                vec![vec![3, 0], vec![4, 1], vec![5, 2]],
            ),
        ] {
            let image = oriented(&pixels, transform);

            assert_eq!(image.size, [rows[0].len(), rows.len()], "{transform:?}");
            let reds: Vec<Vec<u8>> = image
                .pixels
                .chunks(image.size[0])
                .map(|row| row.iter().map(|pixel| pixel.r()).collect())
                .collect();
            assert_eq!(reds, rows, "{transform:?}");
        }
    }

    /// Pixels taller than wide make the image taller, pixels wider than tall
    /// make it wider, and neither side shrinks.
    #[test]
    fn pixels_that_are_not_square_stretch_to_the_proportions_the_viewer_shows() {
        // The ratio is a pixel's height over its width.
        assert_eq!(proportional_size([3, 2], None), [3, 2]);
        assert_eq!(proportional_size([3, 2], Some(1.0)), [3, 2]);
        assert_eq!(proportional_size([3, 2], Some(2.0)), [3, 4]);
        assert_eq!(proportional_size([3, 2], Some(0.5)), [6, 2]);
        assert_eq!(proportional_size([640, 480], Some(4.0 / 3.0)), [640, 640]);
        // 640 / 0.75 is 853.3.
        assert_eq!(proportional_size([640, 480], Some(0.75)), [853, 480]);
        // Spacing that differs in its fourth decimal leaves the size alone.
        assert_eq!(
            proportional_size([512, 512], Some(0.7032 / 0.7031)),
            [512, 512]
        );

        let context = egui::Context::default();
        // Pixel Spacing gives the distance between rows, then columns.
        for (pixel_spacing, rotation_quarters, size) in [
            ("1\\0.5", 0, [3, 4]),
            ("0.5\\1", 0, [6, 2]),
            ("1\\0.5", 1, [4, 3]),
        ] {
            let mut app = DicronApp::default();
            let _ = load_test_image(&context, &mut app, Some(pixel_spacing));
            app.viewport_transform.rotation_quarters = rotation_quarters;

            let copied = copy_image(&context, &mut app);

            assert_eq!(copied[0].size, size, "{pixel_spacing}, {rotation_quarters}");
            assert_eq!(
                app.export.notice(),
                Some(
                    format!(
                        "Copied the image to the clipboard ({} × {} px).",
                        size[0], size[1]
                    )
                    .as_str()
                )
            );
        }
    }

    /// A stretch interpolates between pixel centres; beyond the outer
    /// centres it keeps the edge pixels.
    #[test]
    fn a_stretch_interpolates_between_pixel_centres() {
        let column = DisplayPixels {
            width: 1,
            height: 2,
            rgba: vec![0, 0, 0, 255, 200, 100, 40, 255],
        };

        // The output centres fall at source rows -0.25, 0.25, 0.75 and 1.25
        // when the first source centre is row 0.
        let stretched = linearly_resampled(&column, [1, 4]);
        assert_eq!([stretched.width, stretched.height], [1, 4]);
        assert_eq!(
            stretched.rgba,
            [
                0, 0, 0, 255, 50, 25, 10, 255, 150, 75, 30, 255, 200, 100, 40, 255
            ]
        );

        let row = DisplayPixels {
            width: 3,
            height: 1,
            rgba: [10, 20, 30]
                .into_iter()
                .flat_map(|grey| [grey, grey, grey, 255])
                .collect(),
        };
        let doubled = linearly_resampled(&row, [3, 2]);
        assert_eq!(doubled.rgba, [row.rgba.clone(), row.rgba.clone()].concat());
    }

    #[test]
    fn a_stretch_too_large_to_hold_is_refused() {
        let pixels = DisplayPixels {
            width: 20_000,
            height: 10,
            rgba: vec![0; 20_000 * 10 * 4],
        };

        let Err(error) = stretched_to_pixel_proportions(pixels, Some(1000.0)) else {
            panic!("a stretch to 20000 x 10000 pixels was accepted");
        };

        assert_eq!(
            error.to_string(),
            "stretched to the proportions of its pixels it would be 20000 × 10000 px, \
             too large to export"
        );
    }

    #[test]
    fn an_image_that_cannot_be_rendered_is_reported_instead_of_copied() {
        let context = egui::Context::default();
        // A texture without the decoded frame it was made from.
        let mut app = app_showing_an_image(&context);

        let copied = copy_image(&context, &mut app);

        assert!(copied.is_empty());
        assert_eq!(app.export.notice(), None);
        assert_eq!(
            app.error_message.as_deref(),
            Some("Failed to export the image: the image on screen is no longer loaded")
        );
    }

    /// The confirmation goes away by itself after four seconds, with a frame
    /// asked for when it does; a new export replaces it and starts over.
    #[test]
    fn the_confirmation_goes_away_by_itself() {
        let context = egui::Context::default();
        let mut app = DicronApp::default();
        let mut frame_at = |time: f64, copied_size: Option<[usize; 2]>| {
            let input = egui::RawInput {
                time: Some(time),
                ..Default::default()
            };
            let output = context.run_ui(input, |ui| {
                app.advance_export(ui.ctx());
                if let Some(size) = copied_size {
                    app.deliver_export(
                        ui.ctx(),
                        ExportContent::Image,
                        ExportTarget::Clipboard,
                        egui::ColorImage::filled(size, egui::Color32::WHITE),
                    );
                }
            });
            (
                app.export.notice().map(str::to_owned),
                output.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            )
        };

        // egui asks for another frame at once after its first one.
        let (_, repaint) = frame_at(9.0, None);
        assert_eq!(repaint, Duration::ZERO);
        let (_, repaint) = frame_at(9.5, None);
        assert_eq!(repaint, Duration::MAX, "nothing asks for a frame");

        let (notice, repaint) = frame_at(10.0, Some([5, 3]));
        assert_eq!(
            notice.as_deref(),
            Some("Copied the image to the clipboard (5 × 3 px).")
        );
        assert!(
            (Duration::from_millis(3_900)..=Duration::from_secs(4)).contains(&repaint),
            "{repaint:?}"
        );

        let (notice, repaint) = frame_at(13.9, None);
        assert!(notice.is_some());
        assert!(
            (Duration::from_millis(50)..=Duration::from_millis(100)).contains(&repaint),
            "{repaint:?}"
        );

        let (notice, repaint) = frame_at(14.0, None);
        assert_eq!(notice, None);
        assert_eq!(repaint, Duration::MAX, "nothing is left to take away");

        let _ = frame_at(20.0, Some([5, 3]));
        let (notice, _) = frame_at(22.0, Some([7, 2]));
        assert_eq!(
            notice.as_deref(),
            Some("Copied the image to the clipboard (7 × 2 px).")
        );
        let (notice, _) = frame_at(25.9, None);
        assert!(
            notice.is_some(),
            "the second export has its own four seconds"
        );
        let (notice, _) = frame_at(26.0, None);
        assert_eq!(notice, None);
    }
}
