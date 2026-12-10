//! The 2D viewer's tools row, which sets what a left-drag on the image does
//! and clears the image's measurements.

use eframe::egui;

use crate::app::DicronApp;
use crate::app::state::ViewerTool;
use crate::theme;

impl ViewerTool {
    fn label(self) -> &'static str {
        match self {
            Self::WindowLevel => "W/L",
            Self::Pan => "Pan",
            Self::Zoom => "Zoom",
            Self::Length => "Length",
            Self::Angle => "Angle",
        }
    }

    fn hover_text(self) -> &'static str {
        match self {
            Self::WindowLevel => "Left-drag changes window/level",
            Self::Pan => "Left-drag moves the image",
            Self::Zoom => "Left-drag up/down zooms",
            Self::Length => "Drag to measure a distance",
            Self::Angle => "Click three points",
        }
    }
}

pub(super) fn show_tool_row(app: &mut DicronApp, ui: &mut egui::Ui) {
    let image_loaded = app.loaded_image.is_some();
    let shown_frame = app.current_frame_key.clone();
    let image_measured = shown_frame
        .as_ref()
        .is_some_and(|frame| app.measurements.any_on(frame));
    let viewer_collapsed = app.panel_layout.viewer_collapsed();

    theme::toolbar_row(ui, |ui| {
        // Like the controls row, a collapsed viewer's tools stay in place, disabled.
        if viewer_collapsed {
            ui.disable();
        }

        ui.weak("Tools");

        for tool in ViewerTool::ALL {
            let button = egui::Button::new(tool.label()).selected(app.viewer_tool == tool);

            if ui
                .add_enabled(image_loaded, button)
                .on_hover_text(tool.hover_text())
                .clicked()
            {
                app.viewer_tool = tool;
            }
        }

        ui.separator();

        if ui
            .add_enabled(image_measured, egui::Button::new("Clear measurements"))
            .on_hover_text("Remove the measurements drawn on this image")
            .clicked()
            && let Some(frame) = &shown_frame
        {
            app.measurements.clear(frame);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where the row painted each of `labels`, in the order given.
    fn painted_label_rects(output: &egui::FullOutput, labels: &[&str]) -> Vec<egui::Rect> {
        let mut texts = Vec::new();
        for clipped in &output.shapes {
            if let egui::Shape::Text(text) = &clipped.shape {
                texts.push((
                    text.galley.text().to_owned(),
                    text.galley.rect.translate(text.pos.to_vec2()),
                ));
            }
        }

        labels
            .iter()
            .map(|label| {
                texts
                    .iter()
                    .find(|(text, _)| text == label)
                    .unwrap_or_else(|| panic!("{label} is painted: {texts:?}"))
                    .1
            })
            .collect()
    }

    /// Like the controls row, the tools row wraps onto another line rather
    /// than running past a narrow toolbar.
    #[test]
    fn the_tools_row_wraps_in_a_narrow_toolbar() {
        let context = egui::Context::default();
        let mut app = DicronApp::default();
        let width = 120.0;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, 300.0),
            )),
            ..Default::default()
        };

        let mut show_row = || {
            context.run_ui(input.clone(), |ui| {
                egui::Panel::top("narrow_toolbar")
                    .show_inside(ui, |ui| show_tool_row(&mut app, ui));
            })
        };
        // The first frame sizes the panel to its wrapped height.
        show_row();
        let output = show_row();
        let rects = painted_label_rects(&output, &["Tools", "W/L", "Pan", "Zoom"]);

        assert!(rects.iter().all(|rect| rect.right() <= width), "{rects:?}");
        assert!(rects[3].top() > rects[0].bottom(), "{rects:?}");
    }

    /// A collapsed viewer shows no image to use a tool on, so its tools row
    /// takes no clicks, as its controls row does not.
    #[test]
    fn the_tools_row_takes_no_clicks_while_the_viewer_is_collapsed() {
        for collapsed in [false, true] {
            let context = egui::Context::default();
            let mut app = DicronApp::default();
            app.loaded_image = Some(crate::app::ui::ViewerImage::upload(
                &context,
                "tools-collapsed",
                crate::dicom::DisplayPixels {
                    width: 1,
                    height: 1,
                    rgba: vec![255; 4],
                },
            ));
            app.panel_layout.viewer_covered_by =
                collapsed.then_some(crate::app::state::ResizeSide::Left);
            let mut show_row = |events: Vec<egui::Event>| {
                let input = egui::RawInput {
                    events,
                    ..Default::default()
                };
                context.run_ui(input, |ui| {
                    egui::Panel::top("collapsed_toolbar")
                        .show_inside(ui, |ui| show_tool_row(&mut app, ui));
                })
            };

            let pan = painted_label_rects(&show_row(Vec::new()), &["Pan"])[0].center();
            let button = |pressed| egui::Event::PointerButton {
                pos: pan,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            show_row(vec![egui::Event::PointerMoved(pan), button(true)]);
            show_row(vec![button(false)]);

            let expected = if collapsed {
                ViewerTool::WindowLevel
            } else {
                ViewerTool::Pan
            };
            assert_eq!(app.viewer_tool, expected, "collapsed: {collapsed}");
        }
    }
}
