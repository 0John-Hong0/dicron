//! Length and angle measurements drawn over the 2D image.

use std::path::PathBuf;

use eframe::egui;

use super::viewport::ImagePlacement;
use crate::app::DicronApp;
use crate::app::state::{Measurement, MeasurementDraft, MeasurementState, ViewerTool};
use crate::app::ui::overlay::{OVERLAY_FONT_SIZE, paint_overlay_galley};
use crate::theme;

/// Bright enough to read on dark images; the dark outline keeps it readable on
/// bright ones.
pub(super) const MEASUREMENT_COLOR: egui::Color32 = egui::Color32::from_rgb(255, 212, 0);
const MEASUREMENT_OUTLINE_COLOR: egui::Color32 = egui::Color32::from_black_alpha(160);
const LINE_WIDTH: f32 = 1.5;
/// How far the dark outline shows on each side of a line or handle.
const OUTLINE_WIDTH: f32 = 1.0;
const HANDLE_RADIUS: f32 = 3.0;
/// Space between a label and the point it labels.
const LABEL_GAP: f32 = theme::SPACE_SM;

impl MeasurementState {
    /// Whether anything is drawn on `frame`, finished or not.
    pub(super) fn any_on(&self, frame: &(PathBuf, u32)) -> bool {
        self.by_frame.contains_key(frame)
            || self
                .draft
                .as_ref()
                .is_some_and(|draft| &draft.frame == frame)
    }

    /// Removes everything drawn on `frame`, finished or not.
    pub(super) fn clear(&mut self, frame: &(PathBuf, u32)) {
        self.by_frame.remove(frame);

        if self
            .draft
            .as_ref()
            .is_some_and(|draft| &draft.frame == frame)
        {
            self.draft = None;
        }
    }
}

/// Places measurement points with the left button while the Length or Angle
/// tool is selected: a drag draws a length, and three clicks an angle.
pub(super) fn handle_input(app: &mut DicronApp, response: &egui::Response, image: ImagePlacement) {
    let Some(frame) = app.current_frame_key.clone() else {
        return;
    };
    let tool = app.viewer_tool;
    let measurements = &mut app.measurements;

    // An unfinished measurement is dropped once its frame or tool is left.
    if measurements
        .draft
        .as_ref()
        .is_some_and(|draft| draft.frame != frame || draft.tool != tool)
    {
        measurements.draft = None;
    }

    let apart = |a, b| apart_on_screen(&response.ctx, image, a, b);
    let primary = egui::PointerButton::Primary;

    match tool {
        ViewerTool::Length => {
            if response.drag_started_by(primary)
                && let Some(start) = response
                    .ctx
                    .input(|input| input.pointer.press_origin())
                    .and_then(|origin| image.point_on_image(origin))
            {
                measurements.draft = Some(MeasurementDraft {
                    frame: frame.clone(),
                    tool,
                    points: vec![start],
                });
            }

            if response.drag_stopped_by(primary)
                && let Some(draft) = measurements.draft.take()
                && let Some(pointer) = response.interact_pointer_pos()
            {
                let (start, end) = (draft.points[0], image.clamped_point(pointer));

                if apart(start, end) {
                    measurements
                        .by_frame
                        .entry(frame)
                        .or_default()
                        .push(Measurement::Length([start, end]));
                }
            }
        }
        ViewerTool::Angle => {
            if response.clicked_by(primary)
                && let Some(point) = response
                    .interact_pointer_pos()
                    .and_then(|pointer| image.point_on_image(pointer))
            {
                let draft = measurements.draft.get_or_insert_with(|| MeasurementDraft {
                    frame: frame.clone(),
                    tool,
                    points: Vec::new(),
                });

                if draft.points.last().is_none_or(|&last| apart(last, point)) {
                    draft.points.push(point);
                }

                if let [arm_end, vertex, other_arm_end] = draft.points[..] {
                    measurements.draft = None;
                    measurements
                        .by_frame
                        .entry(frame)
                        .or_default()
                        .push(Measurement::Angle([arm_end, vertex, other_arm_end]));
                }
            }
        }
        ViewerTool::WindowLevel | ViewerTool::Pan | ViewerTool::Zoom => {}
    }
}

/// Paints the shown frame's measurements, and the one being drawn with its
/// next point following the pointer.
pub(super) fn paint(
    app: &DicronApp,
    painter: &egui::Painter,
    response: &egui::Response,
    image: ImagePlacement,
) {
    let Some(frame) = &app.current_frame_key else {
        return;
    };
    let metadata = app.metadata.overlay.as_ref();
    let pixel_spacing_mm = metadata.and_then(|metadata| metadata.pixel_spacing_mm);
    let aspect_ratio = metadata
        .and_then(|metadata| metadata.pixel_aspect_ratio)
        .unwrap_or(1.0);
    let pixel_proportions = [aspect_ratio, 1.0];
    let paint_measurement = |measurement| match measurement {
        Measurement::Length([start, end]) => {
            let end_on_screen = paint_points(painter, image, &[start, end])[1];
            paint_label(
                painter,
                length_text(start, end, pixel_spacing_mm),
                end_on_screen + egui::vec2(LABEL_GAP, -LABEL_GAP / 2.0),
                egui::Align2::LEFT_BOTTOM,
            );
        }
        Measurement::Angle([arm_end, vertex, other_arm_end]) => {
            let vertex_on_screen =
                paint_points(painter, image, &[arm_end, vertex, other_arm_end])[1];
            paint_label(
                painter,
                angle_text(arm_end, vertex, other_arm_end, pixel_proportions),
                vertex_on_screen + egui::vec2(LABEL_GAP, LABEL_GAP / 2.0),
                egui::Align2::LEFT_TOP,
            );
        }
    };

    for &measurement in app.measurements.by_frame.get(frame).into_iter().flatten() {
        paint_measurement(measurement);
    }

    let Some(draft) = &app.measurements.draft else {
        return;
    };
    // A length's end follows its drag wherever the pointer goes; an angle's
    // next point follows the pointer over the viewer.
    let pointer = match draft.tool {
        ViewerTool::Length => response.interact_pointer_pos(),
        _ => response.hover_pos(),
    };
    let mut points = draft.points.clone();
    if let Some(next) = pointer.map(|pointer| image.clamped_point(pointer))
        && draft
            .points
            .last()
            .is_none_or(|&last| apart_on_screen(&response.ctx, image, last, next))
    {
        points.push(next);
    }

    match (draft.tool, points.as_slice()) {
        (ViewerTool::Length, &[start, end]) => paint_measurement(Measurement::Length([start, end])),
        (ViewerTool::Angle, &[arm_end, vertex, other_arm_end]) => {
            paint_measurement(Measurement::Angle([arm_end, vertex, other_arm_end]));
        }
        _ => {
            paint_points(painter, image, &points);
        }
    }
}

/// Whether two image points are shown far enough apart to be two points.
/// Closer ones are one point: a double-click's second click, or a drag back
/// to where it started.
fn apart_on_screen(
    context: &egui::Context,
    image: ImagePlacement,
    a: egui::Pos2,
    b: egui::Pos2,
) -> bool {
    let same_point_distance = context.options(|options| options.input_options.max_click_dist);

    image.screen_point(a).distance(image.screen_point(b)) > same_point_distance
}

/// Paints the lines joining image points, with a handle on each, and returns
/// where they are on screen.
fn paint_points(
    painter: &egui::Painter,
    image: ImagePlacement,
    points: &[egui::Pos2],
) -> Vec<egui::Pos2> {
    let on_screen: Vec<_> = points
        .iter()
        .map(|&point| image.screen_point(point))
        .collect();
    let outline = egui::Stroke::new(OUTLINE_WIDTH, MEASUREMENT_OUTLINE_COLOR);

    if on_screen.len() > 1 {
        painter.add(egui::Shape::line(
            on_screen.clone(),
            egui::Stroke::new(LINE_WIDTH + 2.0 * OUTLINE_WIDTH, MEASUREMENT_OUTLINE_COLOR),
        ));
        painter.add(egui::Shape::line(
            on_screen.clone(),
            egui::Stroke::new(LINE_WIDTH, MEASUREMENT_COLOR),
        ));
    }

    for &point in &on_screen {
        painter.circle(point, HANDLE_RADIUS, MEASUREMENT_COLOR, outline);
    }

    on_screen
}

/// Paints `text` anchored at `position`, moved inside the painter's clip
/// rectangle when it would leave it.
fn paint_label(painter: &egui::Painter, text: String, position: egui::Pos2, anchor: egui::Align2) {
    let galley = painter.layout_no_wrap(
        text,
        egui::FontId::proportional(OVERLAY_FONT_SIZE),
        egui::Color32::PLACEHOLDER,
    );
    let rect = anchor.anchor_size(position, galley.size());
    let bounds = painter.clip_rect().shrink(theme::SPACE_XS);
    let inside = |min: f32, size: f32, bounds_min: f32, bounds_max: f32| {
        min.min(bounds_max - size).max(bounds_min)
    };
    let top_left = egui::pos2(
        inside(rect.min.x, rect.width(), bounds.min.x, bounds.max.x),
        inside(rect.min.y, rect.height(), bounds.min.y, bounds.max.y),
    );

    paint_overlay_galley(painter, top_left, galley, MEASUREMENT_COLOR);
}

/// The distance between the image points `start` and `end`, in millimetres
/// when the pixel spacing (between rows, then columns) is known, or else in
/// pixels.
fn length_text(start: egui::Pos2, end: egui::Pos2, pixel_spacing_mm: Option<[f64; 2]>) -> String {
    let [across, down] = [end.x - start.x, end.y - start.y].map(f64::from);

    match pixel_spacing_mm {
        Some([row_spacing, column_spacing]) => {
            format!(
                "{:.1} mm",
                (across * column_spacing).hypot(down * row_spacing)
            )
        }
        None => format!("{:.1} px", across.hypot(down)),
    }
}

/// The angle at `vertex` between the arms to the other two image points, in
/// degrees. The arms are scaled by the pixel's height and width first, so the
/// angle is the one in the patient, which the stretched image shows.
fn angle_text(
    arm_end: egui::Pos2,
    vertex: egui::Pos2,
    other_arm_end: egui::Pos2,
    [pixel_height, pixel_width]: [f64; 2],
) -> String {
    let arm = |end: egui::Pos2| {
        [
            f64::from(end.x - vertex.x) * pixel_width,
            f64::from(end.y - vertex.y) * pixel_height,
        ]
    };
    let ([x1, y1], [x2, y2]) = (arm(arm_end), arm(other_arm_end));
    let degrees = (x1 * y2 - y1 * x2)
        .abs()
        .atan2(x1 * x2 + y1 * y2)
        .to_degrees();

    format!("{degrees:.1}°")
}

#[cfg(test)]
mod tests {
    use eframe::egui;

    use super::{angle_text, length_text};

    /// A length is in millimetres, across the columns by the column spacing
    /// and down the rows by the row spacing, with one decimal.
    #[test]
    fn lengths_use_the_pixel_spacing_of_each_direction() {
        let start = egui::pos2(10.0, 20.0);

        // 30 pixels across and 40 down: 50 pixels.
        let end = egui::pos2(40.0, 60.0);
        assert_eq!(length_text(start, end, Some([0.5, 0.5])), "25.0 mm");
        assert_eq!(length_text(start, end, None), "50.0 px");

        // Pixels 0.2 mm tall and 0.4 mm wide: 12 mm across, 8 mm down.
        assert_eq!(length_text(start, end, Some([0.2, 0.4])), "14.4 mm");
        // 40 pixels across and 30 down, also 50 pixels: 16 mm and 6 mm.
        let other_end = egui::pos2(50.0, 50.0);
        assert_eq!(length_text(start, other_end, Some([0.2, 0.4])), "17.1 mm");

        assert_eq!(
            length_text(start, egui::pos2(10.0, 332.0), None),
            "312.0 px"
        );
        assert_eq!(
            length_text(
                start,
                egui::pos2(10.0 + 23.44 / 0.5, 20.0),
                Some([0.1, 0.5])
            ),
            "23.4 mm"
        );
    }

    /// The angle at the middle point, in degrees with one decimal, the same
    /// whichever arm comes first and on either side of the vertex.
    #[test]
    fn angles_are_measured_at_the_vertex_in_degrees() {
        let square = [1.0, 1.0];
        let vertex = egui::pos2(100.0, 100.0);

        assert_eq!(
            angle_text(
                egui::pos2(150.0, 100.0),
                vertex,
                egui::pos2(100.0, 50.0),
                square
            ),
            "90.0°"
        );
        assert_eq!(
            angle_text(
                egui::pos2(100.0, 50.0),
                vertex,
                egui::pos2(150.0, 100.0),
                square
            ),
            "90.0°"
        );
        assert_eq!(
            angle_text(
                egui::pos2(150.0, 100.0),
                vertex,
                egui::pos2(150.0, 150.0),
                square
            ),
            "45.0°"
        );
        assert_eq!(
            angle_text(
                egui::pos2(150.0, 100.0),
                vertex,
                egui::pos2(50.0, 100.0),
                square
            ),
            "180.0°"
        );
        assert_eq!(
            angle_text(
                egui::pos2(150.0, 100.0),
                vertex,
                egui::pos2(160.0, 100.0),
                square
            ),
            "0.0°"
        );
        // 47.3 degrees, rounded to one decimal.
        let radians = 47.26_f32.to_radians();
        let other_arm_end = vertex + 80.0 * egui::vec2(radians.cos(), -radians.sin());
        assert_eq!(
            angle_text(egui::pos2(180.0, 100.0), vertex, other_arm_end, square),
            "47.3°"
        );
    }

    /// On pixels twice as tall as wide, an arm one pixel across and one down
    /// is at 63.4 degrees to the row, as the stretched image shows it, not at
    /// 45. Only the proportions matter.
    #[test]
    fn angles_are_measured_in_physical_space() {
        let vertex = egui::pos2(10.0, 10.0);
        let along_row = egui::pos2(20.0, 10.0);
        let diagonal = egui::pos2(15.0, 15.0);

        assert_eq!(angle_text(along_row, vertex, diagonal, [1.0, 1.0]), "45.0°");
        assert_eq!(angle_text(along_row, vertex, diagonal, [0.8, 0.4]), "63.4°");
        assert_eq!(angle_text(along_row, vertex, diagonal, [2.0, 1.0]), "63.4°");
        assert_eq!(angle_text(along_row, vertex, diagonal, [0.4, 0.8]), "26.6°");
    }
}
