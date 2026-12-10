//! Image display, fitting, zooming, panning, and clipping.

use eframe::egui;

use super::{controls, image_texture::fit_image_to_available_space, measurements};
use crate::app::DicronApp;
use crate::app::state::{ViewerTool, ViewportTransform};
use crate::app::ui::overlay::{
    OVERLAY_FONT_SIZE, OVERLAY_MARGIN, displayed_image_uv, identification_overlay_text,
    join_overlay_lines, paint_overlay_text, paint_transformed_image, transformed_image_rect,
    transformed_image_uv, zoom_viewport_around_pointer,
};
use crate::dicom::dominant_patient_direction;
use crate::dicom::{DicomOverlayMetadata, PixelProbeValue};
use crate::theme;

const OVERLAY_BLOCK_GAP: f32 = theme::SPACE_LG;

/// Where the shown frame's pixels are on screen.
#[derive(Clone, Copy)]
pub(super) struct ImagePlacement {
    /// Where the image is painted, once zoomed, panned and turned.
    pub(super) rect: egui::Rect,
    /// The frame's size in pixels, columns then rows.
    pub(super) size: [usize; 2],
    pub(super) transform: ViewportTransform,
}

impl ImagePlacement {
    /// The image point under `screen_position`, in pixels from the top-left
    /// corner of the stored frame. Off the image it falls outside the frame.
    pub(super) fn image_point(self, screen_position: egui::Pos2) -> egui::Pos2 {
        let relative = (screen_position - self.rect.min) / self.rect.size();
        let (u, v) = transformed_image_uv(relative.x, relative.y, self.transform);

        egui::pos2(u * self.size[0] as f32, v * self.size[1] as f32)
    }

    /// Where the image point `image_point` is shown.
    pub(super) fn screen_point(self, image_point: egui::Pos2) -> egui::Pos2 {
        let (u, v) = displayed_image_uv(
            image_point.x / self.size[0] as f32,
            image_point.y / self.size[1] as f32,
            self.transform,
        );

        self.rect.min + egui::vec2(u, v) * self.rect.size()
    }

    /// The image point under `screen_position`, if it is over the image.
    pub(super) fn point_on_image(self, screen_position: egui::Pos2) -> Option<egui::Pos2> {
        self.rect
            .contains(screen_position)
            .then(|| self.image_point(screen_position))
    }

    /// The image point under `screen_position`, or at the nearest edge of the
    /// image when it is off it.
    pub(super) fn clamped_point(self, screen_position: egui::Pos2) -> egui::Pos2 {
        self.image_point(self.rect.clamp(screen_position))
    }
}

pub(super) fn show(app: &mut DicronApp, ui: &mut egui::Ui) {
    let raw_available_size = ui.available_size();

    let safe_available_size =
        egui::vec2(raw_available_size.x.max(1.0), raw_available_size.y.max(1.0));

    let (panel_rect, _panel_response) =
        ui.allocate_exact_size(safe_available_size, egui::Sense::hover());

    let has_series_scrollbar = app
        .current_slice_count()
        .is_some_and(|slice_count| slice_count > 1)
        && panel_rect.width() > 48.0
        && panel_rect.height() > 48.0;

    let scrollbar_width = if has_series_scrollbar {
        theme::SPACE_LG
    } else {
        0.0
    };

    let viewer_width = (panel_rect.width() - scrollbar_width).max(1.0);
    let viewer_height = panel_rect.height().max(1.0);

    let viewer_rect =
        egui::Rect::from_min_size(panel_rect.min, egui::vec2(viewer_width, viewer_height));
    app.export.view_rect = viewer_rect;

    let scrollbar_rect = egui::Rect::from_min_size(
        egui::pos2(viewer_rect.right(), panel_rect.top()),
        egui::vec2(scrollbar_width.max(1.0), viewer_height),
    );

    // A menu or dialog over the viewer keeps the wheel for itself.
    let is_pointer_over_viewer = ui.rect_contains_pointer(viewer_rect);
    let viewer_response = ui.interact(
        viewer_rect,
        ui.id().with("window_level_drag_area"),
        egui::Sense::click_and_drag(),
    );

    app.handle_viewer_scroll(ui.ctx(), is_pointer_over_viewer);

    if app.loaded_image.is_some() {
        let tool = app.viewer_tool;

        if tool_drag(
            &viewer_response,
            ViewerTool::WindowLevel,
            tool,
            egui::Response::dragged_by,
        ) {
            app.handle_window_level_drag(ui.ctx(), &viewer_response);
        }

        handle_viewport_transform(
            &mut app.viewport_transform,
            &mut app.viewport_zoom_anchor,
            viewer_rect,
            &viewer_response,
            tool,
        );

        if let Some(cursor) = tool_cursor(&viewer_response, tool) {
            ui.ctx().set_cursor_icon(cursor);
        }
    }

    if has_series_scrollbar
        && let (Some(selected_slice_index), Some(slice_count)) =
            (app.current_slice_index(), app.current_slice_count())
        && let Some(requested_slice_index) =
            controls::show_slice_scrollbar(ui, scrollbar_rect, selected_slice_index, slice_count)
    {
        app.jump_to_slice(ui.ctx(), requested_slice_index);
    }

    if let Some(loaded_image) = &app.loaded_image {
        let pixel_aspect_ratio = app
            .metadata
            .overlay
            .as_ref()
            .and_then(|metadata| metadata.pixel_aspect_ratio);
        let fitted_image_size = fit_image_to_available_space(
            loaded_image.source_size,
            pixel_aspect_ratio,
            viewer_rect.size(),
        );

        if fitted_image_size.x > 0.0 && fitted_image_size.y > 0.0 {
            let image = ImagePlacement {
                rect: transformed_image_rect(
                    viewer_rect,
                    fitted_image_size,
                    app.viewport_transform,
                ),
                size: loaded_image.source_size,
                transform: app.viewport_transform,
            };
            let painter = ui.painter().with_clip_rect(viewer_rect);
            paint_transformed_image(
                &painter,
                loaded_image.texture.id(),
                image.rect,
                image.transform,
            );

            measurements::handle_input(app, &viewer_response, image);
            measurements::paint(app, &painter, &viewer_response, image);
            show_viewer_overlays(app, ui, viewer_rect, image);
        }
    } else if let Some(reason) = &app.undisplayable_frame {
        // A selected frame that cannot be shown says why in the image's place,
        // with the error behind it on hover.
        let message_rect = paint_viewer_message(ui, viewer_rect, &reason.to_string());
        if let Some(detail) = reason.detail() {
            ui.interact(
                message_rect,
                ui.id().with("undisplayable_frame_detail"),
                egui::Sense::hover(),
            )
            .on_hover_text(detail);
        }
    } else {
        paint_viewer_message(ui, viewer_rect, "Open a DICOM file or folder.");
    }
}

/// A message centred in the viewer in place of an image, its lines wrapped
/// to the viewer's width. Returns where it was painted.
fn paint_viewer_message(ui: &egui::Ui, viewer_rect: egui::Rect, message: &str) -> egui::Rect {
    let color = ui.visuals().text_color();
    let mut job = egui::text::LayoutJob::simple(
        message.to_owned(),
        egui::FontId::proportional(16.0),
        color,
        (viewer_rect.width() - OVERLAY_MARGIN * 2.0).max(1.0),
    );
    job.halign = egui::Align::Center;
    let galley = ui.painter().layout_job(job);
    let rect = egui::Align2::CENTER_CENTER.anchor_size(viewer_rect.center(), galley.size());

    ui.painter()
        .galley(rect.min - galley.rect.min.to_vec2(), galley, color);
    rect
}

/// Whether `event` happened to a drag that does what `tool` does: a drag
/// with the tool's own button, if it has one, or a left-drag while `tool` is
/// the `selected` one. Right-drag always zooms and middle-drag always pans.
fn tool_drag(
    response: &egui::Response,
    tool: ViewerTool,
    selected: ViewerTool,
    event: fn(&egui::Response, egui::PointerButton) -> bool,
) -> bool {
    let own_button = match tool {
        ViewerTool::WindowLevel | ViewerTool::Length | ViewerTool::Angle => None,
        ViewerTool::Pan => Some(egui::PointerButton::Middle),
        ViewerTool::Zoom => Some(egui::PointerButton::Secondary),
    };

    own_button.is_some_and(|button| event(response, button))
        || (tool == selected && event(response, egui::PointerButton::Primary))
}

/// The cursor of a pan or zoom drag in progress, or else, over the image,
/// the cursor of the selected tool.
fn tool_cursor(response: &egui::Response, selected: ViewerTool) -> Option<egui::CursorIcon> {
    let dragging = |tool| tool_drag(response, tool, selected, egui::Response::dragged_by);

    if dragging(ViewerTool::Pan) {
        Some(egui::CursorIcon::Grabbing)
    } else if dragging(ViewerTool::Zoom) {
        Some(egui::CursorIcon::ResizeVertical)
    } else if response.hovered() {
        match selected {
            ViewerTool::WindowLevel => None,
            ViewerTool::Pan => Some(egui::CursorIcon::Grab),
            ViewerTool::Zoom => Some(egui::CursorIcon::ResizeVertical),
            ViewerTool::Length | ViewerTool::Angle => Some(egui::CursorIcon::Crosshair),
        }
    } else {
        None
    }
}

fn handle_viewport_transform(
    transform: &mut ViewportTransform,
    zoom_anchor: &mut Option<egui::Pos2>,
    viewer_rect: egui::Rect,
    response: &egui::Response,
    selected: ViewerTool,
) {
    if response.double_clicked_by(egui::PointerButton::Primary) {
        *transform = ViewportTransform::default();
        *zoom_anchor = None;
        return;
    }

    let zoom_drag = |event| tool_drag(response, ViewerTool::Zoom, selected, event);

    if zoom_drag(egui::Response::drag_started_by) {
        *zoom_anchor = response.interact_pointer_pos();
    }

    if zoom_drag(egui::Response::dragged_by) {
        let anchor = zoom_anchor
            .or_else(|| response.interact_pointer_pos())
            .unwrap_or_else(|| viewer_rect.center());
        zoom_viewport_around_pointer(
            transform,
            response.drag_delta().y,
            viewer_rect.center(),
            anchor,
        );
    } else if tool_drag(
        response,
        ViewerTool::Pan,
        selected,
        egui::Response::dragged_by,
    ) {
        *zoom_anchor = None;
        transform.pan += response.drag_delta();
    }

    if zoom_drag(egui::Response::drag_stopped_by) {
        *zoom_anchor = None;
    }
}

fn show_viewer_overlays(
    app: &DicronApp,
    ui: &egui::Ui,
    viewer_rect: egui::Rect,
    image: ImagePlacement,
) {
    let metadata = app.metadata.overlay.as_ref();
    let available_overlay_width =
        (viewer_rect.width() - OVERLAY_MARGIN * 2.0 - OVERLAY_BLOCK_GAP).max(0.0);
    let corner_max_height =
        ((viewer_rect.height() - OVERLAY_MARGIN * 2.0 - OVERLAY_BLOCK_GAP) / 2.0).max(0.0);
    let top_left_text = identification_overlay_text(metadata);
    let top_right_text = top_right_overlay_text(metadata);
    let (top_left_max_width, top_right_max_width) = paired_overlay_widths(
        ui.painter(),
        top_left_text.as_deref(),
        top_right_text.as_deref(),
        available_overlay_width,
        0.5,
    );

    if let Some(text) = top_left_text {
        paint_overlay_text(
            ui.painter(),
            viewer_rect.left_top() + egui::vec2(OVERLAY_MARGIN, OVERLAY_MARGIN),
            egui::Align2::LEFT_TOP,
            &text,
            top_left_max_width,
            corner_max_height,
        );
    }

    if let Some(text) = top_right_text {
        paint_overlay_text(
            ui.painter(),
            viewer_rect.right_top() + egui::vec2(-OVERLAY_MARGIN, OVERLAY_MARGIN),
            egui::Align2::RIGHT_TOP,
            &text,
            top_right_max_width,
            corner_max_height,
        );
    }

    let bottom_left_text = bottom_left_overlay_text(app, metadata, image.size);

    let mut bottom_right_lines = Vec::with_capacity(2);
    if let Some(pointer_position) = ui.input(|input_state| input_state.pointer.hover_pos())
        && let Some(probe_text) = pixel_probe_overlay_text(
            app,
            pointer_position,
            image,
            metadata.and_then(|metadata| metadata.modality.as_deref()),
        )
    {
        bottom_right_lines.push(probe_text);
    }

    if app.window_level.is_available() {
        let window_level = app.window_level.current();
        bottom_right_lines.push(window_overlay_text(window_level.center, window_level.width));
    } else {
        bottom_right_lines.push("RGB".to_owned());
    }

    let bottom_right_text = bottom_right_lines.join("\n");
    let (bottom_left_max_width, bottom_right_max_width) = paired_overlay_widths(
        ui.painter(),
        Some(&bottom_left_text),
        Some(&bottom_right_text),
        available_overlay_width,
        0.4,
    );

    paint_overlay_text(
        ui.painter(),
        viewer_rect.left_bottom() + egui::vec2(OVERLAY_MARGIN, -OVERLAY_MARGIN),
        egui::Align2::LEFT_BOTTOM,
        &bottom_left_text,
        bottom_left_max_width,
        corner_max_height,
    );

    paint_overlay_text(
        ui.painter(),
        viewer_rect.right_bottom() + egui::vec2(-OVERLAY_MARGIN, -OVERLAY_MARGIN),
        egui::Align2::RIGHT_BOTTOM,
        &bottom_right_text,
        bottom_right_max_width,
        corner_max_height,
    );

    if let Some((left, right)) = metadata
        .and_then(|metadata| metadata.image_orientation)
        .and_then(|orientation| side_orientation_markers(orientation, app.viewport_transform))
    {
        paint_overlay_text(
            ui.painter(),
            viewer_rect.left_center() + egui::vec2(OVERLAY_MARGIN, 0.0),
            egui::Align2::LEFT_CENTER,
            left,
            available_overlay_width,
            viewer_rect.height(),
        );
        paint_overlay_text(
            ui.painter(),
            viewer_rect.right_center() + egui::vec2(-OVERLAY_MARGIN, 0.0),
            egui::Align2::RIGHT_CENTER,
            right,
            available_overlay_width,
            viewer_rect.height(),
        );
    }
}

fn top_right_overlay_text(metadata: Option<&DicomOverlayMetadata>) -> Option<String> {
    let metadata = metadata?;
    let study_datetime = format_study_datetime(
        metadata.study_date.as_deref(),
        metadata.study_time.as_deref(),
    );

    join_overlay_lines([metadata.manufacturer.as_deref(), study_datetime.as_deref()])
}

/// The slice details and, last, the size of the image shown, `image_size`
/// being its columns and rows.
fn bottom_left_overlay_text(
    app: &DicronApp,
    metadata: Option<&DicomOverlayMetadata>,
    image_size: [usize; 2],
) -> String {
    let mut lines = Vec::with_capacity(4);

    if let Some(metadata) = metadata {
        lines.push(format_measurement("ST", metadata.slice_thickness));
        lines.push(format_measurement("SL", metadata.slice_location));
    }

    if let (Some(slice_index), Some(slice_count)) =
        (app.current_slice_index(), app.current_slice_count())
        && let Some(slice_text) = slice_overlay_text(slice_index, slice_count)
    {
        lines.push(slice_text);
    }

    let [columns, rows] = image_size;
    lines.push(format!("Size: {columns} × {rows}"));

    lines.join("\n")
}

fn format_study_datetime(date: Option<&str>, time: Option<&str>) -> Option<String> {
    let date = date.map(format_dicom_date);
    let time = time.map(format_dicom_time);
    join_overlay_lines([date.as_deref(), time.as_deref()]).map(|text| text.replace('\n', " "))
}

fn format_dicom_date(value: &str) -> String {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];

    let value = value.trim();
    let bytes = value.as_bytes();
    if bytes.len() < 8 || !bytes[..8].iter().all(u8::is_ascii_digit) {
        return value.to_owned();
    }

    let month = value[4..6].parse::<usize>().ok();
    let Some(month_name) = month.and_then(|month| MONTHS.get(month.saturating_sub(1))) else {
        return value.to_owned();
    };

    format!("{}-{month_name}-{}", &value[6..8], &value[..4])
}

fn format_dicom_time(value: &str) -> String {
    let value = value.trim();
    let bytes = value.as_bytes();
    if bytes.len() < 6 || !bytes[..6].iter().all(u8::is_ascii_digit) {
        return value.to_owned();
    }

    format!("{}:{}:{}", &value[..2], &value[2..4], &value[4..6])
}

fn format_measurement(label: &str, value: Option<f64>) -> String {
    value.map_or_else(
        || format!("{label}: -"),
        |value| format!("{label}: {value:.2} mm"),
    )
}

fn slice_overlay_text(slice_index: usize, slice_count: usize) -> Option<String> {
    (slice_count > 0 && slice_index < slice_count)
        .then(|| format!("Images: {}/{slice_count}", slice_index + 1))
}

fn window_overlay_text(center: f64, width: f64) -> String {
    format!("WL: {center:.0}  WW: {width:.0}")
}

fn pixel_probe_overlay_text(
    app: &DicronApp,
    pointer_position: egui::Pos2,
    image: ImagePlacement,
    modality: Option<&str>,
) -> Option<String> {
    let (x, y) = image_pixel_coordinates(pointer_position, image)?;
    let (path, frame_index) = app.current_frame_key.as_ref()?;
    let entry = app.decoded_cache.peek(path, *frame_index)?;
    let value = entry.frame.as_ref().ok()?.pixel_probe(x, y)?;

    Some(match value {
        PixelProbeValue::Monochrome(value) => {
            let label = if modality.is_some_and(|value| value.eq_ignore_ascii_case("CT")) {
                "HU"
            } else {
                "Value"
            };
            format!("X: {x}  Y: {y}  {label}: {}", format_probe_number(value))
        }
        PixelProbeValue::Rgb([red, green, blue]) => {
            format!("X: {x}  Y: {y}  RGB: ({red}, {green}, {blue})")
        }
    })
}

fn image_pixel_coordinates(
    pointer_position: egui::Pos2,
    image: ImagePlacement,
) -> Option<(usize, usize)> {
    let [columns, rows] = image.size;
    if columns == 0 || rows == 0 {
        return None;
    }

    let point = image.point_on_image(pointer_position)?;
    let x = point.x.floor() as usize;
    let y = point.y.floor() as usize;

    Some((x.min(columns - 1), y.min(rows - 1)))
}

fn format_probe_number(value: f64) -> String {
    if (value - value.round()).abs() < 0.05 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    }
}

/// The patient directions at the middle of the displayed left and right edges.
///
/// Each edge is traced back through the same mapping that draws the image, so
/// a flip or a quarter turn moves the letters with the anatomy.
fn side_orientation_markers(
    orientation: [f64; 6],
    transform: ViewportTransform,
) -> Option<(&'static str, &'static str)> {
    let edge_direction = |displayed_u: f32| {
        let (u, v) = transformed_image_uv(displayed_u, 0.5, transform);
        // From the image centre to that edge, along the image rows and columns.
        let (across_row, down_column) = (f64::from(u) - 0.5, f64::from(v) - 0.5);

        dominant_patient_direction(std::array::from_fn(|axis| {
            across_row * orientation[axis] + down_column * orientation[axis + 3]
        }))
    };

    Some((edge_direction(0.0)?, edge_direction(1.0)?))
}

fn paired_overlay_widths(
    painter: &egui::Painter,
    left_text: Option<&str>,
    right_text: Option<&str>,
    available_width: f32,
    constrained_left_share: f32,
) -> (f32, f32) {
    match (left_text, right_text) {
        (None, None) => (0.0, 0.0),
        (Some(_), None) => (available_width, 0.0),
        (None, Some(_)) => (0.0, available_width),
        (Some(left_text), Some(right_text)) => {
            let font = egui::FontId::monospace(OVERLAY_FONT_SIZE);
            let left_desired_width = overlay_text_width(painter, left_text, &font);
            let right_desired_width = overlay_text_width(painter, right_text, &font);

            if left_desired_width + right_desired_width <= available_width {
                return (left_desired_width, right_desired_width);
            }

            let left_width = available_width * constrained_left_share.clamp(0.0, 1.0);
            (left_width, available_width - left_width)
        }
    }
}

fn overlay_text_width(painter: &egui::Painter, text: &str, font: &egui::FontId) -> f32 {
    text.lines()
        .map(|line| {
            painter
                .layout_no_wrap(line.to_owned(), font.clone(), egui::Color32::PLACEHOLDER)
                .size()
                .x
        })
        .fold(0.0, f32::max)
}

#[cfg(test)]
mod tests {
    use eframe::egui;

    use super::super::measurements::MEASUREMENT_COLOR;
    use super::{
        ImagePlacement, dominant_patient_direction, format_dicom_date, format_dicom_time,
        format_probe_number, image_pixel_coordinates, side_orientation_markers, slice_overlay_text,
        transformed_image_rect, window_overlay_text, zoom_viewport_around_pointer,
    };
    use crate::app::state::{Measurement, ViewerTool, ViewportTransform};
    use crate::app::ui::overlay::VIEWER_ZOOM_DRAG_SENSITIVITY;
    use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
    use dicom_dictionary_std::{tags, uids};
    use dicom_object::{FileDicomObject, FileMetaTableBuilder};

    /// The side letters must name what is drawn at each edge after a flip or a
    /// quarter turn. A quarter turn is clockwise, and flips act on the screen
    /// after it: an axial slice turned once shows its posterior (bottom) side
    /// on the left.
    #[test]
    fn side_markers_follow_flips_and_rotations() {
        const AXIAL: [f64; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        const CORONAL: [f64; 6] = [1.0, 0.0, 0.0, 0.0, 0.0, -1.0];
        let transform = |flip_horizontal, flip_vertical, rotation_quarters| ViewportTransform {
            flip_horizontal,
            flip_vertical,
            rotation_quarters,
            ..Default::default()
        };

        for (orientation, view, expected) in [
            (AXIAL, transform(false, false, 0), ("R", "L")),
            (AXIAL, transform(true, false, 0), ("L", "R")),
            (AXIAL, transform(false, true, 0), ("R", "L")),
            (AXIAL, transform(false, false, 1), ("P", "A")),
            (AXIAL, transform(false, false, 2), ("L", "R")),
            (AXIAL, transform(false, false, 3), ("A", "P")),
            (AXIAL, transform(true, false, 1), ("A", "P")),
            (AXIAL, transform(false, true, 1), ("P", "A")),
            (CORONAL, transform(false, false, 0), ("R", "L")),
            (CORONAL, transform(false, false, 1), ("F", "H")),
        ] {
            assert_eq!(
                side_orientation_markers(orientation, view),
                Some(expected),
                "flips {}/{}, quarters {}",
                view.flip_horizontal,
                view.flip_vertical,
                view.rotation_quarters
            );
        }
    }

    #[test]
    fn wheel_over_a_popup_is_not_consumed_by_the_viewer() {
        for show_popup in [false, true] {
            let context = egui::Context::default();
            let mut app = crate::app::DicronApp::default();
            for frame in 0..3 {
                let mut events = vec![egui::Event::PointerMoved(egui::pos2(150.0, 150.0))];
                if frame == 2 {
                    events.push(egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Line,
                        delta: egui::vec2(0.0, -1.0),
                        phase: egui::TouchPhase::Move,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(500.0, 400.0),
                    )),
                    events,
                    ..Default::default()
                };
                let _ = context.run_ui(input, |ui| {
                    if show_popup {
                        egui::Area::new(egui::Id::new("test_popup"))
                            .order(egui::Order::Foreground)
                            .fixed_pos(egui::pos2(100.0, 100.0))
                            .show(ui.ctx(), |ui| {
                                ui.set_min_size(egui::vec2(200.0, 200.0));
                                ui.label("Popup");
                            });
                    }
                    egui::CentralPanel::default().show_inside(ui, |ui| super::show(&mut app, ui));
                });
            }
            let remaining = context.input(|input| {
                input
                    .events
                    .iter()
                    .filter(|event| matches!(event, egui::Event::MouseWheel { .. }))
                    .count()
            });
            assert_eq!(remaining, usize::from(show_popup));
        }
    }

    /// A temporary 8-bit MONOCHROME2 image, `columns` wide and `rows` tall,
    /// carrying the given text elements, loaded the way the viewer opens a
    /// file. The file is removed once loaded.
    fn app_showing_image(
        context: &egui::Context,
        label: &str,
        [columns, rows]: [u16; 2],
        text_elements: &[(Tag, VR, &str)],
    ) -> crate::app::DicronApp {
        // The texture limit the viewer is given, before anything uploads.
        let _ = context.run_ui(viewer_input(Vec::new()), |_| {});
        app_loading_image(context, label, [columns, rows], text_elements)
    }

    /// The same image, loaded without running a frame first.
    fn app_loading_image(
        context: &egui::Context,
        label: &str,
        [columns, rows]: [u16; 2],
        text_elements: &[(Tag, VR, &str)],
    ) -> crate::app::DicronApp {
        let path = std::env::temp_dir().join(format!(
            "dicron-viewport-{label}-{}.dcm",
            std::process::id()
        ));
        let meta = FileMetaTableBuilder::new()
            .transfer_syntax(uids::EXPLICIT_VR_LITTLE_ENDIAN)
            .media_storage_sop_class_uid(uids::SECONDARY_CAPTURE_IMAGE_STORAGE)
            .media_storage_sop_instance_uid("2.25.800")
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
        for &(tag, vr, value) in text_elements {
            object.put_element(DataElement::new(tag, vr, PrimitiveValue::from(value)));
        }
        let pixel_count = usize::from(columns) * usize::from(rows);
        object.put_element(DataElement::new(
            tags::PIXEL_DATA,
            VR::OB,
            PrimitiveValue::from(
                (0..pixel_count)
                    .map(|index| (index % 251) as u8)
                    .collect::<Vec<_>>(),
            ),
        ));
        object.write_to_file(&path).unwrap();

        let mut app = crate::app::DicronApp {
            dicom_index: crate::dicom::build_for_file(&path).ok(),
            ..Default::default()
        };
        let loaded = app.load_slice_by_indices(context, 0, 0, 0, 0);
        std::fs::remove_file(&path).unwrap();
        assert!(loaded, "{:?}", app.error_message);
        app
    }

    fn viewer_input(events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(600.0, 400.0),
            )),
            max_texture_side: Some(8192),
            events,
            ..Default::default()
        }
    }

    /// Everything the viewer paints in one frame, with the pointer at `pointer`.
    fn paint_viewer(
        context: &egui::Context,
        app: &mut crate::app::DicronApp,
        pointer: Option<egui::Pos2>,
    ) -> Vec<egui::Shape> {
        let events = pointer.map(egui::Event::PointerMoved).into_iter().collect();
        paint_viewer_with(context, app, viewer_input(events))
    }

    /// Everything the viewer paints in one frame of `input`.
    fn paint_viewer_with(
        context: &egui::Context,
        app: &mut crate::app::DicronApp,
        input: egui::RawInput,
    ) -> Vec<egui::Shape> {
        let output = context.run_ui(input, |ui| {
            egui::CentralPanel::default().show_inside(ui, |ui| super::show(app, ui));
        });

        fn flatten(shape: egui::Shape, shapes: &mut Vec<egui::Shape>) {
            match shape {
                egui::Shape::Vec(nested) => {
                    for shape in nested {
                        flatten(shape, shapes);
                    }
                }
                shape => shapes.push(shape),
            }
        }
        let mut shapes = Vec::new();
        for clipped in output.shapes {
            flatten(clipped.shape, &mut shapes);
        }
        shapes
    }

    fn painted_texts(shapes: &[egui::Shape]) -> Vec<String> {
        shapes
            .iter()
            .filter_map(|shape| match shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            })
            .collect()
    }

    /// The overlay lines painted in one quarter of `screen`, top to bottom,
    /// each with the rect of its text.
    fn quarter_lines(
        shapes: &[egui::Shape],
        screen: egui::Rect,
        [right, bottom]: [bool; 2],
    ) -> Vec<(String, egui::Rect)> {
        let mut lines: Vec<_> = shapes
            .iter()
            .filter_map(|shape| match shape {
                egui::Shape::Text(text) => Some((
                    text.galley.text().to_owned(),
                    egui::Rect::from_min_size(text.pos, text.galley.size()),
                )),
                _ => None,
            })
            .filter(|(_, rect)| {
                (rect.center().x > screen.center().x) == right
                    && (rect.center().y > screen.center().y) == bottom
            })
            .collect();
        lines.sort_by(|(_, a), (_, b)| a.top().total_cmp(&b.top()));
        // Each line is painted over its own shadow, one point lower.
        lines.dedup_by(|(below, _), (above, _)| below == above);
        lines
    }

    fn bottom_left_lines(shapes: &[egui::Shape]) -> Vec<String> {
        let screen = viewer_input(Vec::new()).screen_rect.unwrap();
        quarter_lines(shapes, screen, [false, true])
            .into_iter()
            .map(|(text, _)| text)
            .collect()
    }

    /// The slice details of a CT slice, then its columns by rows, are the
    /// lines in the lower left corner.
    #[test]
    fn the_lower_left_overlay_ends_with_the_image_size() {
        let context = egui::Context::default();
        let mut app = app_showing_image(&context, "size-ct", [512, 512], &CT_SLICE_ELEMENTS);

        let lines = bottom_left_lines(&paint_viewer(&context, &mut app, None));

        assert_eq!(
            lines,
            [
                "ST: 5.00 mm",
                "SL: -12.50 mm",
                "Images: 1/1",
                "Size: 512 × 512"
            ]
        );
    }

    const CT_SLICE_ELEMENTS: [(Tag, VR, &str); 3] = [
        (tags::MODALITY, VR::CS, "CT"),
        (tags::SLICE_THICKNESS, VR::DS, "5"),
        (tags::SLICE_LOCATION, VR::DS, "-12.5"),
    ];

    /// The size is the image's columns by its rows, however the view flips,
    /// turns or zooms it.
    #[test]
    fn the_image_size_is_columns_by_rows_in_any_view() {
        let context = egui::Context::default();
        let mut app = app_showing_image(&context, "size-turned", [300, 200], &[]);

        for transform in [
            ViewportTransform::default(),
            ViewportTransform {
                rotation_quarters: 1,
                ..Default::default()
            },
            ViewportTransform {
                rotation_quarters: 3,
                flip_horizontal: true,
                ..Default::default()
            },
            ViewportTransform {
                zoom: 4.0,
                pan: egui::vec2(-150.0, 60.0),
                flip_vertical: true,
                ..Default::default()
            },
        ] {
            app.viewport_transform = transform;

            let lines = bottom_left_lines(&paint_viewer(&context, &mut app, None));

            assert_eq!(
                lines.last().map(String::as_str),
                Some("Size: 300 × 200"),
                "{transform:?}"
            );
        }
    }

    /// Nothing is shown, so no size is either.
    #[test]
    fn no_image_size_is_shown_without_an_image() {
        let context = egui::Context::default();
        let mut app = crate::app::DicronApp::default();

        let texts = painted_texts(&paint_viewer(&context, &mut app, None));

        assert!(
            texts
                .iter()
                .any(|text| text == "Open a DICOM file or folder.")
        );
        assert!(!texts.iter().any(|text| text.contains("Size")), "{texts:?}");
    }

    /// In a viewer too small for every line, the size stays the last line of
    /// the lower left corner, which drops lines from its top rather than reach
    /// the upper corner, and shares the width with the lower right corner,
    /// truncating its lines rather than overlap it.
    #[test]
    fn a_small_viewer_keeps_the_lower_left_overlay_inside_its_corner() {
        let context = egui::Context::default();
        let mut elements = CT_SLICE_ELEMENTS.to_vec();
        elements.extend([
            (tags::PATIENT_NAME, VR::PN, "Doe^Jane"),
            (tags::STUDY_DESCRIPTION, VR::LO, "Chest"),
            (tags::SERIES_DESCRIPTION, VR::LO, "Axial 5 mm"),
        ]);
        let mut app = app_showing_image(&context, "size-small", [512, 512], &elements);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(260.0, 150.0));

        let shapes = paint_viewer_with(
            &context,
            &mut app,
            egui::RawInput {
                screen_rect: Some(screen),
                ..viewer_input(Vec::new())
            },
        );
        let lower_left = quarter_lines(&shapes, screen, [false, true]);
        let lower_right = quarter_lines(&shapes, screen, [true, true]);
        let upper_left = quarter_lines(&shapes, screen, [false, false]);

        let full_lines = [
            "ST: 5.00 mm",
            "SL: -12.50 mm",
            "Images: 1/1",
            "Size: 512 × 512",
        ];
        assert!(
            (1..full_lines.len()).contains(&lower_left.len()),
            "{lower_left:?}"
        );
        for ((painted, _), full) in lower_left
            .iter()
            .zip(&full_lines[full_lines.len() - lower_left.len()..])
        {
            assert!(
                painted == full
                    || painted
                        .strip_suffix("...")
                        .is_some_and(|start| full.starts_with(start)),
                "{painted} is not {full}"
            );
        }
        assert!(!lower_right.is_empty() && !upper_left.is_empty());
        let lower_left_right = lower_left
            .iter()
            .map(|(_, rect)| rect.right())
            .fold(0.0, f32::max);
        let lower_right_left = lower_right
            .iter()
            .map(|(_, rect)| rect.left())
            .fold(f32::INFINITY, f32::min);
        assert!(
            lower_left_right <= lower_right_left,
            "{lower_left:?} {lower_right:?}"
        );
        let upper_left_bottom = upper_left
            .iter()
            .map(|(_, rect)| rect.bottom())
            .fold(0.0, f32::max);
        assert!(
            lower_left[0].1.top() >= upper_left_bottom,
            "{upper_left:?} {lower_left:?}"
        );
    }

    /// Where the image is painted, and the texture it is painted from.
    fn painted_image(shapes: &[egui::Shape]) -> (egui::Rect, egui::TextureId) {
        let mesh = shapes
            .iter()
            .find_map(|shape| match shape {
                egui::Shape::Mesh(mesh) => Some(mesh),
                _ => None,
            })
            .expect("the image is painted");

        (mesh.calc_bounds(), mesh.texture_id)
    }

    /// The source pixel the probe reports with the pointer at the given
    /// fraction of the painted image.
    fn probed_pixel(
        context: &egui::Context,
        app: &mut crate::app::DicronApp,
        image_rect: egui::Rect,
        fraction: egui::Vec2,
    ) -> String {
        let pointer = image_rect.min + fraction * image_rect.size();
        let texts = painted_texts(&paint_viewer(context, app, Some(pointer)));
        let probe = texts
            .iter()
            .find(|text| text.starts_with("X: "))
            .expect("the probe is shown");

        probe.split("  ").take(2).collect::<Vec<_>>().join(" ")
    }

    /// Both side letters must show however the app's fonts measure at the
    /// display's scale factor.
    #[test]
    fn side_markers_are_painted_with_the_app_fonts_at_any_scale() {
        for (app_fonts, pixels_per_point) in [
            (true, 1.0),
            (true, 1.25),
            (true, 1.5),
            (true, 2.0),
            (false, 1.25),
        ] {
            let context = egui::Context::default();
            if app_fonts {
                crate::configure_fonts(&context);
            }
            context.set_pixels_per_point(pixels_per_point);
            let mut app = app_showing_image(
                &context,
                "side-markers",
                [4, 4],
                &[(tags::IMAGE_ORIENTATION_PATIENT, VR::DS, "1\\0\\0\\0\\1\\0")],
            );

            paint_viewer(&context, &mut app, None);
            let texts = painted_texts(&paint_viewer(&context, &mut app, None));

            assert_eq!(context.pixels_per_point(), pixels_per_point);
            for letter in ["R", "L"] {
                assert!(
                    texts.iter().any(|text| text == letter),
                    "{letter} missing with app fonts {app_fonts} at {pixels_per_point}: {texts:?}"
                );
            }
        }
    }

    /// The painted image uses the pixel proportions recorded in the DICOM file.
    #[test]
    fn painted_images_use_declared_pixel_proportions() {
        for (tag, vr, value, expected_aspect) in [
            (tags::PIXEL_SPACING, VR::DS, "2\\1", 1.0),
            (tags::PIXEL_ASPECT_RATIO, VR::IS, "4\\1", 0.5),
        ] {
            let context = egui::Context::default();
            let mut app = app_showing_image(
                &context,
                "pixel-proportions",
                [100, 50],
                &[(tag, vr, value)],
            );
            let texture = app.loaded_image.as_ref().unwrap().texture.id();
            let shapes = paint_viewer(&context, &mut app, None);
            let image = shapes
                .iter()
                .find_map(|shape| match shape {
                    egui::Shape::Mesh(mesh) if mesh.texture_id == texture => {
                        Some(mesh.calc_bounds())
                    }
                    _ => None,
                })
                .expect("the image is painted");
            assert_approximately_equal(image.aspect_ratio(), expected_aspect);
        }
    }

    /// A long stitched radiograph wider or taller than the GPU allows is
    /// uploaded smaller, but still shown and probed at its own size.
    #[test]
    fn images_larger_than_the_texture_limit_are_shown_at_their_own_size() {
        for (size, fraction, expected_pixel) in [
            ([8200, 16], egui::vec2(6150.5 / 8200.0, 0.5), "X: 6150 Y: 8"),
            ([16, 8200], egui::vec2(0.5, 6150.5 / 8200.0), "X: 8 Y: 6150"),
        ] {
            let context = egui::Context::default();
            let mut app = app_showing_image(&context, "oversized", size, &[]);

            let (image_rect, texture_id) = painted_image(&paint_viewer(&context, &mut app, None));
            let texture_size = context.tex_manager().read().meta(texture_id).unwrap().size;

            assert!(
                texture_size.iter().all(|&side| side <= 8192),
                "{texture_size:?}"
            );
            let source_aspect = f32::from(size[0]) / f32::from(size[1]);
            let texture_aspect = texture_size[0] as f32 / texture_size[1] as f32;
            assert!(
                (texture_aspect / source_aspect - 1.0).abs() < 0.01,
                "{texture_size:?}"
            );
            assert!(
                (image_rect.aspect_ratio() / source_aspect - 1.0).abs() < 0.01,
                "{image_rect:?}"
            );
            assert_eq!(
                probed_pixel(&context, &mut app, image_rect, fraction),
                expected_pixel
            );
            assert_eq!(
                bottom_left_lines(&paint_viewer(&context, &mut app, None)).last(),
                Some(&format!("Size: {} × {}", size[0], size[1]))
            );
        }
    }

    fn assert_approximately_equal(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 0.001,
            "expected {expected}, got {actual}"
        );
    }

    /// Until the first frame tells egui the GPU's texture limit, egui assumes
    /// 2048 texels a side. A file opened from the command line waits for that
    /// frame, and an image loaded in it, well inside every GPU's limit,
    /// uploads at full size.
    #[test]
    fn images_opened_before_the_first_frame_upload_at_full_size() {
        let context = egui::Context::default();
        let missing_path = std::env::temp_dir().join(format!(
            "dicron-viewport-missing-startup-{}.dcm",
            std::process::id()
        ));
        let mut startup_app = crate::app::DicronApp::new(&context, vec![missing_path]);
        assert_eq!(
            startup_app.error_message, None,
            "opened before the first frame"
        );

        let mut first_frame_app = None;
        let _ = context.run_ui(viewer_input(Vec::new()), |ui| {
            eframe::App::logic(
                &mut startup_app,
                ui.ctx(),
                &mut eframe::Frame::_new_kittest(),
            );
            first_frame_app = Some(app_loading_image(ui.ctx(), "first-frame", [3000, 16], &[]));
        });
        assert!(
            startup_app.error_message.is_some(),
            "not opened on the first frame"
        );

        let mut app = first_frame_app.unwrap();
        let (_, texture_id) = painted_image(&paint_viewer(&context, &mut app, None));
        let texture_size = context.tex_manager().read().meta(texture_id).unwrap().size;

        assert_eq!(texture_size, [3000, 16]);
    }

    /// A one-row strip uses the full texture limit and keeps its single row,
    /// while layout and the probe use the source dimensions.
    #[test]
    fn oversized_one_row_strips_keep_their_source_proportions() {
        let context = egui::Context::default();
        let mut app = app_showing_image(&context, "oversized-strip", [8200, 1], &[]);

        let (image_rect, texture_id) = painted_image(&paint_viewer(&context, &mut app, None));
        let texture_size = context.tex_manager().read().meta(texture_id).unwrap().size;

        assert_eq!(texture_size, [8192, 1]);
        assert!(
            (image_rect.aspect_ratio() / 8200.0 - 1.0).abs() < 0.01,
            "{image_rect:?}"
        );
        assert_eq!(
            probed_pixel(&context, &mut app, image_rect, egui::vec2(0.9999, 0.5)),
            "X: 8199 Y: 0"
        );
    }

    /// A frame that cannot be decoded is said in the image's place, in the
    /// viewer's message style and wrapped to a narrow viewer, while the tags
    /// panel beside it lists the file's tags.
    #[test]
    fn an_undecodable_frame_says_why_in_the_images_place_beside_its_tags() {
        use crate::app::actions::loading_tests::{
            H264_MESSAGE, temporary_file, write_undecodable_dicom,
        };

        let context = egui::Context::default();
        let path = temporary_file("viewport-undecodable");
        write_undecodable_dicom(&path, uids::MPEG4HP41, "Video^Patient");
        let mut app = crate::app::DicronApp {
            dicom_index: crate::dicom::build_for_file(&path).ok(),
            ..Default::default()
        };
        assert!(app.load_slice_by_indices(&context, 0, 0, 0, 0));

        for viewer_width in [600.0, 240.0] {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(viewer_width + 300.0, 400.0),
                )),
                ..Default::default()
            };
            let output = context.run_ui(input, |ui| {
                egui::Panel::right("test_tags")
                    .exact_size(300.0)
                    .show_inside(ui, |ui| {
                        crate::app::ui::metadata_panel::show(ui, &mut app.metadata);
                    });
                egui::CentralPanel::default().show_inside(ui, |ui| super::show(&mut app, ui));
            });

            let viewer =
                egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(viewer_width, 400.0));
            let mut texts = Vec::new();
            let mut viewer_meshes = 0;
            let mut stack: Vec<_> = output
                .shapes
                .into_iter()
                .map(|clipped| clipped.shape)
                .collect();
            while let Some(shape) = stack.pop() {
                match shape {
                    egui::Shape::Vec(nested) => stack.extend(nested),
                    egui::Shape::Text(text) => texts.push(text),
                    egui::Shape::Mesh(mesh) if mesh.calc_bounds().intersects(viewer) => {
                        viewer_meshes += 1;
                    }
                    _ => {}
                }
            }
            let message = texts
                .iter()
                .find(|text| text.galley.text() == H264_MESSAGE)
                .expect("the reason is shown");
            let bounds = message.visual_bounding_rect();
            assert!(viewer.contains_rect(bounds), "{viewer_width}: {bounds:?}");
            assert!(
                (bounds.center().x - viewer.center().x).abs() < 1.0,
                "{viewer_width}: {bounds:?}"
            );
            assert_eq!(message.galley.rows.len() > 1, viewer_width < 400.0);
            assert_eq!(
                message.galley.job.sections[0].format.font_id,
                egui::FontId::proportional(16.0)
            );
            assert_eq!(
                message.fallback_color,
                context.global_style().visuals.text_color()
            );
            assert!(
                texts
                    .iter()
                    .any(|text| text.galley.text() == "Video^Patient")
            );
            assert_eq!(viewer_meshes, 0, "no image is painted");
        }
    }

    /// The text shapes of a frame, from every layer.
    fn text_shapes(output: egui::FullOutput) -> Vec<egui::epaint::TextShape> {
        let mut texts = Vec::new();
        let mut stack: Vec<_> = output
            .shapes
            .into_iter()
            .map(|clipped| clipped.shape)
            .collect();
        while let Some(shape) = stack.pop() {
            match shape {
                egui::Shape::Vec(nested) => stack.extend(nested),
                egui::Shape::Text(text) => texts.push(text),
                _ => {}
            }
        }
        texts
    }

    /// A frame of a file cut short says it seems to be damaged, centred in a
    /// narrow viewer and wrapped as other viewer messages are, without the
    /// error. The error shows when the pointer rests on the message, and not
    /// when it rests elsewhere in the viewer.
    #[test]
    fn a_damaged_frame_says_so_with_its_error_on_hover() {
        use crate::app::actions::loading_tests::{
            DAMAGED_MESSAGE, cut_pixel_data_short, temporary_file, write_single_pixel_dicom,
        };

        let context = egui::Context::default();
        let path = temporary_file("viewport-damaged");
        write_single_pixel_dicom(&path);
        cut_pixel_data_short(&path);
        let mut app = crate::app::DicronApp {
            dicom_index: crate::dicom::build_for_file(&path).ok(),
            ..Default::default()
        };
        assert!(app.load_slice_by_indices(&context, 0, 0, 0, 0));
        let detail = app
            .undisplayable_frame
            .as_ref()
            .unwrap()
            .detail()
            .unwrap()
            .to_owned();
        assert!(
            detail.contains("(7FE0,0010) declares 1000 bytes"),
            "{detail}"
        );
        let viewer = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(240.0, 400.0));
        // A frame at `time`, after the pointer moves to `pointer`, if it does.
        let mut frame = |pointer: Option<egui::Pos2>, time: f64| {
            let input = egui::RawInput {
                screen_rect: Some(viewer),
                time: Some(time),
                events: pointer.map(egui::Event::PointerMoved).into_iter().collect(),
                ..Default::default()
            };
            text_shapes(context.run_ui(input, |ui| {
                egui::CentralPanel::default().show_inside(ui, |ui| super::show(&mut app, ui));
            }))
        };

        let texts = frame(Some(egui::pos2(5.0, 5.0)), 0.0);
        let message = texts
            .iter()
            .find(|text| text.galley.text() == DAMAGED_MESSAGE)
            .expect("the message is shown");
        let bounds = message.visual_bounding_rect();
        assert!(viewer.contains_rect(bounds), "{bounds:?}");
        assert!(
            (bounds.center().x - viewer.center().x).abs() < 1.0,
            "{bounds:?}"
        );
        assert!(message.galley.rows.len() > 1, "the message is wrapped");
        assert_eq!(
            message.galley.job.sections[0].format.font_id,
            egui::FontId::proportional(16.0)
        );

        // The pointer rests on the message, then elsewhere, past the
        // tooltip delay each time.
        for (start, pointer, error_shown) in [
            (1.0, bounds.center(), true),
            (10.0, egui::pos2(5.0, 5.0), false),
        ] {
            frame(Some(pointer), start);
            let shown = [0.5, 1.0, 2.0, 3.0].into_iter().any(|wait| {
                frame(None, start + wait)
                    .iter()
                    .any(|text| text.galley.text() == detail)
            });
            assert_eq!(shown, error_shown, "pointer at {pointer:?}");
        }
    }

    /// An export captures the image viewport with its overlays; the series
    /// scrollbar beside it is left out.
    #[test]
    fn the_exported_area_leaves_out_the_series_scrollbar() {
        let context = egui::Context::default();
        let single_image = app_showing_image(&context, "export-area", [4, 4], &[]);
        let mut series = crate::app::DicronApp::default();
        series.index_in_memory_series(1);

        for (mut app, scrollbar_width) in [(single_image, 0.0), (series, crate::theme::SPACE_LG)] {
            let mut panel_rect = egui::Rect::NOTHING;
            let _ = context.run_ui(viewer_input(Vec::new()), |ui| {
                egui::CentralPanel::default().show_inside(ui, |ui| {
                    panel_rect = ui.max_rect();
                    super::show(&mut app, ui);
                });
            });

            let mut expected = panel_rect;
            expected.max.x -= scrollbar_width;
            assert_eq!(app.export.view_rect, expected);
        }
    }

    #[test]
    fn slice_overlay_uses_human_readable_numbering() {
        assert_eq!(slice_overlay_text(0, 20).as_deref(), Some("Images: 1/20"));
        assert_eq!(slice_overlay_text(19, 20).as_deref(), Some("Images: 20/20"));
    }

    #[test]
    fn slice_overlay_rejects_inconsistent_ranges() {
        assert_eq!(slice_overlay_text(0, 0), None);
        assert_eq!(slice_overlay_text(20, 20), None);
    }

    #[test]
    fn window_overlay_uses_the_compact_single_line_layout() {
        assert_eq!(window_overlay_text(510.0, 1091.0), "WL: 510  WW: 1091");
    }

    #[test]
    fn dicom_date_and_time_use_readable_overlay_formats() {
        assert_eq!(format_dicom_date("20241116"), "16-November-2024");
        assert_eq!(format_dicom_time("195257.123456"), "19:52:57");
        assert_eq!(format_dicom_date("unknown"), "unknown");
    }

    #[test]
    fn pointer_position_maps_to_fitted_image_pixels() {
        let image = ImagePlacement {
            rect: egui::Rect::from_min_max(egui::pos2(10.0, 20.0), egui::pos2(210.0, 120.0)),
            size: [400, 200],
            transform: ViewportTransform::default(),
        };

        assert_eq!(
            image_pixel_coordinates(egui::pos2(110.0, 70.0), image),
            Some((200, 100))
        );
        assert_eq!(image_pixel_coordinates(egui::pos2(9.0, 70.0), image), None);
    }

    #[test]
    fn viewport_transform_scales_from_fit_and_applies_pan() {
        let viewer_rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(200.0, 100.0));
        let transform = ViewportTransform {
            zoom: 2.0,
            pan: egui::vec2(20.0, -5.0),
            ..Default::default()
        };

        let image_rect = transformed_image_rect(viewer_rect, egui::vec2(100.0, 50.0), transform);

        assert_eq!(image_rect.center(), egui::pos2(120.0, 45.0));
        assert_eq!(image_rect.size(), egui::vec2(200.0, 100.0));
    }

    #[test]
    fn right_drag_down_zoom_keeps_the_drag_start_point_anchored() {
        let viewer_rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(200.0, 100.0));
        let fitted_size = egui::vec2(100.0, 50.0);
        let anchor = egui::pos2(125.0, 50.0);
        let mut transform = ViewportTransform::default();
        let before = transformed_image_rect(viewer_rect, fitted_size, transform);
        let relative_anchor = (anchor - before.min) / before.size();
        zoom_viewport_around_pointer(
            &mut transform,
            std::f32::consts::LN_2 / VIEWER_ZOOM_DRAG_SENSITIVITY,
            viewer_rect.center(),
            anchor,
        );
        let after = transformed_image_rect(viewer_rect, fitted_size, transform);
        let transformed_anchor = after.min + relative_anchor * after.size();

        assert_approximately_equal(transform.zoom, 2.0);
        assert_approximately_equal(transformed_anchor.x, anchor.x);
        assert_approximately_equal(transformed_anchor.y, anchor.y);
    }

    /// Each frame of a window/level drag paints the image from a texture that
    /// holds the frame drawn with the window dragged to, as a fresh upload of
    /// that drawing would.
    #[test]
    fn window_level_drag_paints_the_frame_with_the_dragged_window() {
        let context = egui::Context::default();
        let mut app = app_showing_image(&context, "window-level-drag", [64, 32], &[]);
        let start = egui::pos2(300.0, 200.0);
        let run = |app: &mut crate::app::DicronApp, event| {
            context.run_ui(viewer_input(vec![event]), |ui| {
                egui::CentralPanel::default().show_inside(ui, |ui| super::show(app, ui));
            })
        };

        run(&mut app, egui::Event::PointerMoved(start));
        run(
            &mut app,
            egui::Event::PointerButton {
                pos: start,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        );
        let mut windows_seen = vec![app.window_level.current()];
        for step in 1..=3 {
            let pointer = start + egui::vec2(20.0, 10.0) * step as f32;
            let output = run(&mut app, egui::Event::PointerMoved(pointer));
            windows_seen.push(app.window_level.current());

            let (path, frame_index) = app.current_frame_key.clone().unwrap();
            let window = app.effective_window();
            let entry = app.decoded_cache.get(&path, frame_index).unwrap();
            let drawn = crate::dicom::render_frame(entry.frame.as_ref().unwrap(), window).unwrap();
            let expected =
                egui::ColorImage::from_rgba_unmultiplied([drawn.width, drawn.height], &drawn.rgba);
            let painted = output
                .shapes
                .into_iter()
                .find_map(|clipped| match clipped.shape {
                    egui::Shape::Mesh(mesh) => Some(mesh.texture_id),
                    _ => None,
                })
                .expect("the image is painted");
            let sent = output
                .textures_delta
                .set
                .iter()
                .rfind(|(id, _)| *id == painted)
                .map(|(_, delta)| {
                    let egui::ImageData::Color(image) = &delta.image;
                    egui::ColorImage::clone(image)
                });
            assert_eq!(sent, Some(expected), "drag step {step}");
        }
        assert!(
            windows_seen.windows(2).all(|pair| pair[0] != pair[1]),
            "{windows_seen:?}"
        );
    }

    /// One frame of the viewer showing `app`.
    fn show_viewer(
        context: &egui::Context,
        app: &mut crate::app::DicronApp,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        context.run_ui(viewer_input(events), |ui| {
            egui::CentralPanel::default().show_inside(ui, |ui| super::show(app, ui));
        })
    }

    fn pointer_button(pos: egui::Pos2, button: egui::PointerButton, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// What one drag over the image left behind, and the cursor it showed.
    struct ToolDrag {
        transform: ViewportTransform,
        window_moved: bool,
        cursor: egui::CursorIcon,
        /// Whether a measurement is painted once the drag is over.
        measured: bool,
    }

    /// Shows an image with `tool` selected and drags across it with `button`
    /// by `motion` points, starting off its centre.
    fn drag_with_tool(
        label: &str,
        tool: ViewerTool,
        button: egui::PointerButton,
        motion: egui::Vec2,
    ) -> ToolDrag {
        let context = egui::Context::default();
        let mut app = app_showing_image(&context, label, [4, 4], &[]);
        app.viewer_tool = tool;
        let window = app.window_level.current();
        let start = egui::pos2(250.0, 150.0);

        show_viewer(&context, &mut app, Vec::new());
        let press = pointer_button(start, button, true);
        show_viewer(
            &context,
            &mut app,
            vec![egui::Event::PointerMoved(start), press],
        );
        let output = show_viewer(
            &context,
            &mut app,
            vec![egui::Event::PointerMoved(start + motion)],
        );
        show_viewer(
            &context,
            &mut app,
            vec![pointer_button(start + motion, button, false)],
        );

        ToolDrag {
            transform: app.viewport_transform,
            window_moved: app.window_level.current() != window,
            cursor: output.platform_output.cursor_icon,
            measured: !measurement_handles(&paint_viewer(&context, &mut app, None)).is_empty(),
        }
    }

    /// Right-drag zooms and middle-drag pans, with their cursors, whichever
    /// tool the left button uses, and neither moves the window nor measures.
    #[test]
    fn right_and_middle_drags_do_not_depend_on_the_selected_tool() {
        let zoom_motion = egui::vec2(0.0, std::f32::consts::LN_2 / VIEWER_ZOOM_DRAG_SENSITIVITY);
        let right_drag_by_window_level = drag_with_tool(
            "right-drag-reference",
            ViewerTool::WindowLevel,
            egui::PointerButton::Secondary,
            zoom_motion,
        );
        assert_approximately_equal(right_drag_by_window_level.transform.zoom, 2.0);

        for tool in ViewerTool::ALL {
            let right_drag = drag_with_tool(
                "right-drag",
                tool,
                egui::PointerButton::Secondary,
                zoom_motion,
            );
            assert_eq!(
                right_drag.transform, right_drag_by_window_level.transform,
                "{tool:?}"
            );
            assert!(!right_drag.window_moved, "{tool:?}");
            assert!(!right_drag.measured, "{tool:?}");
            assert_eq!(right_drag.cursor, egui::CursorIcon::ResizeVertical);

            let middle_drag = drag_with_tool(
                "middle-drag",
                tool,
                egui::PointerButton::Middle,
                egui::vec2(30.0, 20.0),
            );
            assert_eq!(
                middle_drag.transform,
                ViewportTransform {
                    pan: egui::vec2(30.0, 20.0),
                    ..Default::default()
                },
                "{tool:?}"
            );
            assert!(!middle_drag.window_moved, "{tool:?}");
            assert!(!middle_drag.measured, "{tool:?}");
            assert_eq!(middle_drag.cursor, egui::CursorIcon::Grabbing);
        }
    }

    /// A left-drag shows the cursor of the tool it uses.
    #[test]
    fn a_left_drag_shows_the_cursor_of_the_selected_tool() {
        for (tool, cursor) in [
            (ViewerTool::WindowLevel, egui::CursorIcon::Default),
            (ViewerTool::Pan, egui::CursorIcon::Grabbing),
            (ViewerTool::Zoom, egui::CursorIcon::ResizeVertical),
            (ViewerTool::Length, egui::CursorIcon::Crosshair),
            (ViewerTool::Angle, egui::CursorIcon::Crosshair),
        ] {
            let left_drag = drag_with_tool(
                "left-drag-cursor",
                tool,
                egui::PointerButton::Primary,
                egui::vec2(0.0, 30.0),
            );
            assert_eq!(left_drag.cursor, cursor, "{tool:?}");
        }
    }

    /// Hovering the image shows the selected tool's cursor, and leaving the
    /// viewer restores the default one.
    #[test]
    fn hovering_the_image_shows_the_cursor_of_the_selected_tool() {
        for (tool, cursor) in [
            (ViewerTool::WindowLevel, egui::CursorIcon::Default),
            (ViewerTool::Pan, egui::CursorIcon::Grab),
            (ViewerTool::Zoom, egui::CursorIcon::ResizeVertical),
            (ViewerTool::Length, egui::CursorIcon::Crosshair),
            (ViewerTool::Angle, egui::CursorIcon::Crosshair),
        ] {
            let context = egui::Context::default();
            let mut app = app_showing_image(&context, "hover-cursor", [4, 4], &[]);
            app.viewer_tool = tool;

            let over_image = vec![egui::Event::PointerMoved(egui::pos2(250.0, 150.0))];
            show_viewer(&context, &mut app, over_image.clone());
            let output = show_viewer(&context, &mut app, over_image);
            assert_eq!(output.platform_output.cursor_icon, cursor, "{tool:?}");

            let outside = vec![egui::Event::PointerMoved(egui::pos2(300.0, 500.0))];
            let output = show_viewer(&context, &mut app, outside);
            assert_eq!(
                output.platform_output.cursor_icon,
                egui::CursorIcon::Default,
                "{tool:?}"
            );
        }
    }

    /// A left double-click resets the view under every tool.
    #[test]
    fn a_double_click_resets_the_view_under_every_tool() {
        for tool in ViewerTool::ALL {
            let context = egui::Context::default();
            let mut app = app_showing_image(&context, "double-click", [4, 4], &[]);
            app.viewer_tool = tool;
            app.viewport_transform = ViewportTransform {
                zoom: 2.0,
                pan: egui::vec2(30.0, 20.0),
                ..Default::default()
            };
            let pos = egui::pos2(250.0, 150.0);

            show_viewer(&context, &mut app, vec![egui::Event::PointerMoved(pos)]);
            for _ in 0..2 {
                let press = pointer_button(pos, egui::PointerButton::Primary, true);
                show_viewer(&context, &mut app, vec![press]);
                let release = pointer_button(pos, egui::PointerButton::Primary, false);
                show_viewer(&context, &mut app, vec![release]);
            }

            assert_eq!(
                app.viewport_transform,
                ViewportTransform::default(),
                "{tool:?}"
            );
        }
    }

    /// Where the measurement handles were painted, in painting order.
    fn measurement_handles(shapes: &[egui::Shape]) -> Vec<egui::Pos2> {
        shapes
            .iter()
            .filter_map(|shape| match shape {
                egui::Shape::Circle(circle) if circle.fill == MEASUREMENT_COLOR => {
                    Some(circle.center)
                }
                _ => None,
            })
            .collect()
    }

    /// The width of each measurement line painted.
    fn measurement_line_widths(shapes: &[egui::Shape]) -> Vec<f32> {
        shapes
            .iter()
            .filter_map(|shape| match shape {
                egui::Shape::Path(path)
                    if path.stroke.color == egui::epaint::ColorMode::Solid(MEASUREMENT_COLOR) =>
                {
                    Some(path.stroke.width)
                }
                _ => None,
            })
            .collect()
    }

    /// Where each text equal to `label` was painted: under its shadow first.
    fn label_rects(shapes: &[egui::Shape], label: &str) -> Vec<egui::Rect> {
        shapes
            .iter()
            .filter_map(|shape| match shape {
                egui::Shape::Text(text) if text.galley.text() == label => {
                    Some(text.galley.rect.translate(text.pos.to_vec2()))
                }
                _ => None,
            })
            .collect()
    }

    /// The screen point at `fraction` of the painted image's width and height.
    fn on_screen(image_rect: egui::Rect, [u, v]: [f32; 2]) -> egui::Pos2 {
        image_rect.min + egui::vec2(u, v) * image_rect.size()
    }

    fn assert_near(actual: egui::Pos2, expected: egui::Pos2) {
        assert!(
            actual.distance(expected) < 0.01,
            "expected {expected:?}, got {actual:?}"
        );
    }

    /// Presses `button` at `from`, moves to `to` and releases it there.
    fn drag_between(
        context: &egui::Context,
        app: &mut crate::app::DicronApp,
        button: egui::PointerButton,
        from: egui::Pos2,
        to: egui::Pos2,
    ) {
        let press = pointer_button(from, button, true);
        show_viewer(context, app, vec![egui::Event::PointerMoved(from), press]);
        show_viewer(context, app, vec![egui::Event::PointerMoved(to)]);
        show_viewer(context, app, vec![pointer_button(to, button, false)]);
    }

    fn click_at(context: &egui::Context, app: &mut crate::app::DicronApp, pos: egui::Pos2) {
        let press = pointer_button(pos, egui::PointerButton::Primary, true);
        show_viewer(context, app, vec![egui::Event::PointerMoved(pos), press]);
        let release = pointer_button(pos, egui::PointerButton::Primary, false);
        show_viewer(context, app, vec![release]);
    }

    /// The finished measurements of the frame on screen.
    fn shown_measurements(app: &crate::app::DicronApp) -> Vec<Measurement> {
        let frame = app.current_frame_key.as_ref().unwrap();
        app.measurements
            .by_frame
            .get(frame)
            .cloned()
            .unwrap_or_default()
    }

    /// A left-drag with Length keeps one measurement in the frame's pixels,
    /// labelled in millimetres by the spacing of each direction. Zoom, pan,
    /// flips and quarter turns move its painted ends with the image, while
    /// its line and label keep their size on screen.
    #[test]
    fn a_length_drag_is_kept_in_image_pixels_and_follows_the_view() {
        let context = egui::Context::default();
        // Pixels 0.5 mm tall and 0.25 mm wide, shown twice as tall as wide.
        let mut app = app_showing_image(
            &context,
            "length",
            [40, 20],
            &[(tags::PIXEL_SPACING, VR::DS, "0.5\\0.25")],
        );
        app.viewer_tool = ViewerTool::Length;
        let (image_rect, _) = painted_image(&paint_viewer(&context, &mut app, None));
        // Pixels (10, 5) and (30, 15): 20 columns across and 10 rows down,
        // 5 mm each way.
        let (start, end) = ([10.0 / 40.0, 5.0 / 20.0], [30.0 / 40.0, 15.0 / 20.0]);

        drag_between(
            &context,
            &mut app,
            egui::PointerButton::Primary,
            on_screen(image_rect, start),
            on_screen(image_rect, end),
        );

        let [Measurement::Length([stored_start, stored_end])] = shown_measurements(&app)[..] else {
            panic!("{:?}", shown_measurements(&app));
        };
        assert_near(stored_start, egui::pos2(10.0, 5.0));
        assert_near(stored_end, egui::pos2(30.0, 15.0));

        type Displayed = fn([f32; 2]) -> [f32; 2];
        let unturned: Displayed = |point| point;
        let mut label_size = None;
        for (transform, displayed) in [
            (ViewportTransform::default(), unturned),
            (
                ViewportTransform {
                    zoom: 2.0,
                    pan: egui::vec2(30.0, -20.0),
                    ..Default::default()
                },
                unturned,
            ),
            (
                ViewportTransform {
                    flip_horizontal: true,
                    ..Default::default()
                },
                |[u, v]| [1.0 - u, v],
            ),
            (
                ViewportTransform {
                    flip_vertical: true,
                    ..Default::default()
                },
                |[u, v]| [u, 1.0 - v],
            ),
            // Clockwise: the left edge turns to the top.
            (
                ViewportTransform {
                    rotation_quarters: 1,
                    ..Default::default()
                },
                |[u, v]| [1.0 - v, u],
            ),
            // A horizontal flip after a quarter turn mirrors the image across
            // its diagonal.
            (
                ViewportTransform {
                    zoom: 1.5,
                    flip_horizontal: true,
                    rotation_quarters: 1,
                    ..Default::default()
                },
                |[u, v]| [v, u],
            ),
        ] {
            app.viewport_transform = transform;
            let shapes = paint_viewer(&context, &mut app, None);
            let (image_rect, _) = painted_image(&shapes);
            let handles = measurement_handles(&shapes);

            assert_eq!(handles.len(), 2, "{transform:?}");
            assert_near(handles[0], on_screen(image_rect, displayed(start)));
            assert_near(handles[1], on_screen(image_rect, displayed(end)));
            assert_eq!(measurement_line_widths(&shapes), [1.5], "{transform:?}");
            let labels = label_rects(&shapes, "7.1 mm");
            assert!(!labels.is_empty(), "{transform:?}");
            let size = labels[0].size();
            assert_eq!(*label_size.get_or_insert(size), size, "{transform:?}");
        }
    }

    /// Measurements start on the image: a drag from beside it measures
    /// nothing, and one dragged past its edge ends at the edge.
    #[test]
    fn a_length_starts_on_the_image_and_ends_at_its_edge() {
        let context = egui::Context::default();
        // Wide enough to leave room above and below it.
        let mut app = app_showing_image(&context, "length-edge", [40, 20], &[]);
        app.viewer_tool = ViewerTool::Length;
        let (image_rect, _) = painted_image(&paint_viewer(&context, &mut app, None));

        let above = egui::pos2(image_rect.center().x, image_rect.top() - 10.0);
        drag_between(
            &context,
            &mut app,
            egui::PointerButton::Primary,
            above,
            image_rect.center(),
        );
        assert!(measurement_handles(&paint_viewer(&context, &mut app, None)).is_empty());

        drag_between(
            &context,
            &mut app,
            egui::PointerButton::Primary,
            on_screen(image_rect, [0.5, 0.5]),
            egui::pos2(image_rect.right() + 5.0, image_rect.center().y),
        );
        let shapes = paint_viewer(&context, &mut app, None);
        assert_near(
            measurement_handles(&shapes)[1],
            on_screen(image_rect, [1.0, 0.5]),
        );
        // From column 20 to the right edge of column 39, without a spacing.
        assert!(!label_rects(&shapes, "20.0 px").is_empty());
    }

    /// A label that would run past the viewer's edge is moved inside it.
    #[test]
    fn a_label_at_the_viewer_edge_stays_inside_it() {
        let context = egui::Context::default();
        // As wide as the viewer, so its right edge is the viewer's.
        let mut app = app_showing_image(&context, "label-edge", [40, 10], &[]);
        app.viewer_tool = ViewerTool::Length;
        let (image_rect, _) = painted_image(&paint_viewer(&context, &mut app, None));

        drag_between(
            &context,
            &mut app,
            egui::PointerButton::Primary,
            on_screen(image_rect, [0.5, 0.5]),
            on_screen(image_rect, [0.999, 0.5]),
        );

        let shapes = paint_viewer(&context, &mut app, None);
        let labels = label_rects(&shapes, "20.0 px");
        assert!(!labels.is_empty());
        for label in labels {
            assert!(
                label.right() <= image_rect.right(),
                "{label:?} {image_rect:?}"
            );
        }
    }

    /// With Angle, the first two clicks place an arm's end and the vertex,
    /// and the next point follows the pointer, labelled with the angle it
    /// would make, until the third click finishes it.
    #[test]
    fn three_clicks_measure_an_angle_and_its_next_point_follows_the_pointer() {
        let context = egui::Context::default();
        let mut app = app_showing_image(&context, "angle", [40, 40], &[]);
        app.viewer_tool = ViewerTool::Angle;
        let (image_rect, _) = painted_image(&paint_viewer(&context, &mut app, None));
        let at = |x: f32, y: f32| on_screen(image_rect, [x / 40.0, y / 40.0]);
        let angle_labels = |shapes: &[egui::Shape]| {
            painted_texts(shapes)
                .into_iter()
                .filter(|text| text.ends_with('°'))
                .collect::<Vec<_>>()
        };

        click_at(&context, &mut app, at(30.0, 20.0));
        let shapes = paint_viewer(&context, &mut app, Some(at(30.0, 30.0)));
        assert_eq!(measurement_handles(&shapes).len(), 2);
        assert_near(measurement_handles(&shapes)[1], at(30.0, 30.0));
        assert!(angle_labels(&shapes).is_empty());

        click_at(&context, &mut app, at(20.0, 20.0));
        let shapes = paint_viewer(&context, &mut app, Some(at(30.0, 30.0)));
        assert_near(measurement_handles(&shapes)[2], at(30.0, 30.0));
        assert!(angle_labels(&shapes).contains(&"45.0°".to_owned()));
        let shapes = paint_viewer(&context, &mut app, Some(at(10.0, 20.0)));
        assert_near(measurement_handles(&shapes)[2], at(10.0, 20.0));
        assert!(angle_labels(&shapes).contains(&"180.0°".to_owned()));
        assert!(shown_measurements(&app).is_empty());

        click_at(&context, &mut app, at(20.0, 10.0));
        let [Measurement::Angle(points)] = shown_measurements(&app)[..] else {
            panic!("{:?}", shown_measurements(&app));
        };
        for (point, expected) in points
            .into_iter()
            .zip([(30.0, 20.0), (20.0, 20.0), (20.0, 10.0)])
        {
            assert_near(point, egui::pos2(expected.0, expected.1));
        }
        // Finished, it no longer follows the pointer.
        let shapes = paint_viewer(&context, &mut app, Some(at(10.0, 30.0)));
        let handles = measurement_handles(&shapes);
        assert_eq!(handles.len(), 3);
        for (handle, (x, y)) in handles
            .into_iter()
            .zip([(30.0, 20.0), (20.0, 20.0), (20.0, 10.0)])
        {
            assert_near(handle, at(x, y));
        }
        assert_eq!(angle_labels(&shapes)[0], "90.0°");
    }

    /// A double-click with Angle resets the view and places one point, not
    /// two on top of each other.
    #[test]
    fn a_double_click_places_one_angle_point() {
        let context = egui::Context::default();
        let mut app = app_showing_image(&context, "angle-double-click", [40, 40], &[]);
        app.viewer_tool = ViewerTool::Angle;
        let (image_rect, _) = painted_image(&paint_viewer(&context, &mut app, None));
        let at = |x: f32, y: f32| on_screen(image_rect, [x / 40.0, y / 40.0]);

        click_at(&context, &mut app, at(10.0, 20.0));
        click_at(&context, &mut app, at(10.0, 20.0));
        click_at(&context, &mut app, at(20.0, 20.0));
        click_at(&context, &mut app, at(20.0, 10.0));

        let shapes = paint_viewer(&context, &mut app, None);
        assert_eq!(measurement_handles(&shapes).len(), 3);
        assert!(!label_rects(&shapes, "90.0°").is_empty());
    }

    #[test]
    fn pixel_probe_numbers_keep_useful_fractional_precision() {
        assert_eq!(format_probe_number(43.01), "43");
        assert_eq!(format_probe_number(43.25), "43.2");
    }

    #[test]
    fn orientation_uses_the_dominant_patient_axis() {
        assert_eq!(dominant_patient_direction([1.0, 0.0, 0.0]), Some("L"));
        assert_eq!(dominant_patient_direction([0.0, -0.9, 0.1]), Some("A"));
        assert_eq!(dominant_patient_direction([0.0, 0.0, 0.0]), None);
    }
}
