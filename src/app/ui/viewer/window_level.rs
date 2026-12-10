//! Window/level UI interaction and per-series application state.

use eframe::egui;

use crate::app::DicronApp;
use crate::app::state::{
    SavedWindowLevel, SeriesKey, SeriesWindows, SliceSelection, WindowLevel, WindowLevelState,
    WindowPreset,
};
use crate::dicom::DicomWindow;
use crate::theme;

/// The widest measured value span at which a window/level drag moves one
/// value unit per point, as on CT, MR and 8-bit images. Frames spanning more,
/// such as 14- and 16-bit radiographs, move span / 4096 units per point.
const DRAG_UNIT_SPAN: f64 = 4096.0;

/// Value units the window moves per point of drag on a frame whose values
/// span `measured_range`; one when the range is unknown or too wide to
/// subtract.
fn drag_step(measured_range: Option<(f64, f64)>) -> f64 {
    measured_range
        .map(|(minimum, maximum)| maximum - minimum)
        .filter(|span| span.is_finite())
        .map_or(1.0, |span| (span / DRAG_UNIT_SPAN).max(1.0))
}

impl WindowLevelState {
    pub(in crate::app) fn current(&self) -> WindowLevel {
        self.current
    }

    pub(in crate::app) fn apply_loaded_frame(
        &mut self,
        default: WindowLevel,
        current: WindowLevel,
        value_range: (f64, f64),
        customized: bool,
        available: bool,
        active_preset: Option<WindowPreset>,
    ) {
        self.default = default;
        self.current = current;
        self.value_range = value_range;
        self.customized = customized;
        self.available = available;
        self.active_preset = if customized {
            active_preset
        } else {
            Some(WindowPreset::Default)
        };
    }

    pub(in crate::app) fn is_available(&self) -> bool {
        self.available
    }

    pub(in crate::app) fn active_preset_label(&self) -> &'static str {
        self.active_preset.map_or("Custom", WindowPreset::label)
    }

    fn reset_current(&mut self) {
        self.current = self.default;
        self.customized = false;
        self.active_preset = Some(WindowPreset::Default);
    }

    fn adjust(&mut self, center_delta: f64, width_delta: f64) {
        let (minimum, maximum) = self.value_range;
        let span = (maximum - minimum).max(1.0);
        self.current.center =
            (self.current.center + center_delta).clamp(minimum - span, maximum + span);
        self.current.width = (self.current.width + width_delta).clamp(1.0, span * 4.0);
        self.customized = true;
        self.active_preset = None;
    }

    fn set_current(&mut self, window: WindowLevel, active_preset: Option<WindowPreset>) -> bool {
        if !window.center.is_finite() || !window.width.is_finite() || window.width <= 0.0 {
            return false;
        }

        self.current = window;
        self.customized = true;
        self.active_preset = active_preset;
        true
    }

    pub(in crate::app) fn clear_for_new_document(&mut self) {
        self.customized = false;
        self.available = false;
        self.active_preset = Some(WindowPreset::Default);
        self.by_series.clear();
    }
}

impl DicronApp {
    pub(in crate::app) fn effective_window(&self) -> Option<DicomWindow> {
        self.window_level.customized.then_some(DicomWindow {
            center: self.window_level.current.center,
            width: self.window_level.current.width,
        })
    }

    pub(super) fn handle_window_level_drag(
        &mut self,
        context: &egui::Context,
        response: &egui::Response,
    ) {
        if !self.window_level.is_available() {
            return;
        }

        let drag_motion = response.drag_motion();
        if drag_motion == egui::Vec2::ZERO {
            return;
        }

        let measured_range = self
            .current_frame_key
            .as_ref()
            .and_then(|(path, frame_index)| {
                self.decoded_cache
                    .peek(path, *frame_index)?
                    .frame
                    .as_ref()
                    .ok()?
                    .measured_range
            });
        let step = drag_step(measured_range);
        self.window_level
            .adjust(drag_motion.y as f64 * step, drag_motion.x as f64 * step);
        self.save_current_series_window_level();
        self.refresh_dicom_texture(context);
    }

    /// Saves the window on screen as its series' window for frames of the
    /// kind on screen, grayscale or colour.
    pub(in crate::app) fn save_current_series_window_level(&mut self) {
        let Some(series_key) = self.current_series_key() else {
            return;
        };
        *self
            .window_level
            .by_series
            .entry(series_key)
            .or_default()
            .window_for_mut(self.loaded_frame_grayscale) = Some(SavedWindowLevel {
            window: self.window_level.current,
            preset: self.window_level.active_preset,
        });
    }

    pub(super) fn clear_current_series_window_level(&mut self) {
        let Some(series_key) = self.current_series_key() else {
            return;
        };
        let Some(windows) = self.window_level.by_series.get_mut(&series_key) else {
            return;
        };
        *windows.window_for_mut(self.loaded_frame_grayscale) = None;
        if *windows == SeriesWindows::default() {
            self.window_level.by_series.remove(&series_key);
        }
    }

    pub(in crate::app) fn window_level_for_selection(
        &self,
        selection: Option<SliceSelection>,
    ) -> Option<SeriesWindows> {
        self.window_level
            .by_series
            .get(&selection?.series_key())
            .copied()
    }

    pub(in crate::app) fn current_series_key(&self) -> Option<SeriesKey> {
        self.selected_slice.map(|selection| selection.series_key())
    }

    pub(in crate::app) fn apply_window_preset(
        &mut self,
        context: &egui::Context,
        preset: WindowPreset,
    ) {
        if !self.window_level.is_available() || !preset.applies_to(self.loaded_frame_grayscale) {
            return;
        }

        if preset == WindowPreset::Default {
            self.reset_window_level(context);
            return;
        }

        let requested_window = match preset {
            WindowPreset::FullDynamic => self.current_full_dynamic_window(),
            _ => preset.fixed_window(),
        };

        let Some(requested_window) = requested_window else {
            self.error_message = Some(format!(
                "Could not apply the {} window preset to this image.",
                preset.label()
            ));
            return;
        };

        self.apply_custom_window_level(context, requested_window, Some(preset));
    }

    fn current_full_dynamic_window(&mut self) -> Option<WindowLevel> {
        let (path, frame_index) = self.current_frame_key.clone()?;
        let window = self
            .decoded_cache
            .get(&path, frame_index)?
            .frame
            .as_ref()
            .ok()?
            .full_dynamic_window()?;

        Some(WindowLevel {
            center: window.center,
            width: window.width,
        })
    }

    fn apply_custom_window_level(
        &mut self,
        context: &egui::Context,
        window: WindowLevel,
        active_preset: Option<WindowPreset>,
    ) {
        if !self.window_level.set_current(window, active_preset) {
            self.error_message = Some(
                "Window level and width must be finite, and width must be greater than zero."
                    .to_owned(),
            );
            return;
        }

        self.save_current_series_window_level();
        self.refresh_dicom_texture(context);
    }

    pub(in crate::app) fn open_edit_windowing_dialog(&mut self) {
        if !self.window_level.is_available() {
            return;
        }

        let current = self.window_level.current();
        self.edit_windowing_dialog.center = current.center;
        self.edit_windowing_dialog.width = current.width;
        self.edit_windowing_dialog.open = true;
    }

    pub(in crate::app) fn show_edit_windowing_dialog(&mut self, context: &egui::Context) {
        if !self.edit_windowing_dialog.open {
            return;
        }
        // The dialog edits the window of the frame on screen. One with no
        // window, as when autoplay reaches a frame that cannot be decoded,
        // closes it before a window can be saved for a frame that has none.
        if !self.window_level.is_available() {
            self.edit_windowing_dialog.open = false;
            return;
        }

        let mut requested_window = None;
        let modal_response =
            egui::Modal::new(egui::Id::new("edit_windowing_dialog")).show(context, |ui| {
                ui.set_min_width(300.0);
                ui.heading("Edit Windowing");
                ui.separator();

                egui::Grid::new("edit_windowing_values")
                    .num_columns(2)
                    .spacing(egui::vec2(theme::SPACE_LG, theme::SPACE_SM))
                    .show(ui, |ui| {
                        ui.label("Window Level");
                        ui.add(
                            egui::DragValue::new(&mut self.edit_windowing_dialog.center)
                                .range(WindowLevel::CENTER_RANGE)
                                .speed(1.0),
                        );
                        ui.end_row();

                        ui.label("Window Width");
                        ui.add(
                            egui::DragValue::new(&mut self.edit_windowing_dialog.width)
                                .range(WindowLevel::WIDTH_RANGE)
                                .speed(1.0),
                        );
                        ui.end_row();
                    });

                ui.add_space(theme::SPACE_SM);
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        ui.close();
                    }

                    if ui.button("Apply").clicked() {
                        requested_window = Some(WindowLevel {
                            center: self.edit_windowing_dialog.center,
                            width: self.edit_windowing_dialog.width,
                        });
                        ui.close();
                    }
                });
            });

        if modal_response.should_close() {
            self.edit_windowing_dialog.open = false;
        }

        if let Some(requested_window) = requested_window {
            self.apply_custom_window_level(context, requested_window, None);
        }
    }

    pub(in crate::app) fn reset_window_level(&mut self, context: &egui::Context) {
        self.window_level.reset_current();
        self.clear_current_series_window_level();
        self.refresh_dicom_texture(context);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use eframe::egui;

    use super::super::viewport;
    use super::{WindowLevel, WindowLevelState, WindowPreset, drag_step};
    use crate::app::DicronApp;
    use crate::app::frame_cache::DecodedCacheEntry;
    use crate::dicom::{DicomMetadata, monochrome_test_frame};

    /// One value unit per point up to a measured span of 4096, span / 4096
    /// above it: a 14-bit mammogram spanning 15,000 moves about 3.7 units
    /// per point and a 16-bit radiograph spanning 61,000 about 15.
    #[test]
    fn drag_step_is_one_up_to_a_span_of_4096_and_scales_above_it() {
        assert_eq!(drag_step(Some((0.0, 255.0))), 1.0);
        assert_eq!(drag_step(Some((-1_024.0, 3_072.0))), 1.0);
        assert_eq!(drag_step(Some((340.0, 15_340.0))), 3.662_109_375);
        assert_eq!(drag_step(Some((1_500.0, 62_500.0))), 14.892_578_125);
        assert_eq!(drag_step(Some((7.0, 7.0))), 1.0);
    }

    /// Without a measured range, or with one too wide to subtract, a drag
    /// keeps one value unit per point.
    #[test]
    fn drag_step_is_one_without_a_usable_measured_range() {
        assert_eq!(drag_step(None), 1.0);
        assert_eq!(drag_step(Some((-f64::MAX, f64::MAX))), 1.0);
    }

    /// Shows a 1 x 2 frame of `samples`, stored in 16 bits, in the 2D viewer,
    /// drags across it by `motion` points with the primary button, and
    /// returns how much the window's center and width changed.
    fn window_change_after_drag(samples: &[u16], motion: egui::Vec2) -> (f64, f64) {
        let context = egui::Context::default();
        let path = PathBuf::from("window-drag.dcm");
        let mut app = DicronApp::default();
        app.decoded_cache.insert(DecodedCacheEntry {
            path: path.clone(),
            frame_index: 0,
            frame: Ok(monochrome_test_frame(1, 2, samples)),
            metadata: DicomMetadata {
                curated_items: Vec::new(),
                all_items: Vec::new(),
                overlay: Default::default(),
            },
        });
        assert!(app.load_dicom_path(&context, path, 0, None));
        let before = app.window_level.current();

        let mut show_viewer = |events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 600.0),
                )),
                events,
                ..Default::default()
            };
            let _ = context.run_ui(input, |ui| viewport::show(&mut app, ui));
        };
        let start = egui::pos2(400.0, 300.0);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        show_viewer(Vec::new());
        show_viewer(vec![egui::Event::PointerMoved(start), button(start, true)]);
        show_viewer(vec![egui::Event::PointerMoved(start + motion)]);
        show_viewer(vec![button(start + motion, false)]);

        let after = app.window_level.current();
        (after.center - before.center, after.width - before.width)
    }

    /// A drag moves the window by the frame's measured span / 4096 per point:
    /// 61,440 / 4096 = 15 here. Dragging down raises the center and dragging
    /// right widens the window.
    #[test]
    fn dragging_a_wide_range_frame_moves_the_window_proportionally_faster() {
        assert_eq!(
            window_change_after_drag(&[0, 61_440], egui::vec2(10.0, 4.0)),
            (4.0 * 15.0, 10.0 * 15.0)
        );
    }

    /// A CT-like frame, 12-bit values stored in 16 bits, measures a span under
    /// 4096 and keeps one value unit per point, though its 16 stored bits
    /// allow 65,536 values.
    #[test]
    fn dragging_a_ct_like_frame_moves_the_window_one_unit_per_point() {
        assert_eq!(
            window_change_after_drag(&[0, 4_095], egui::vec2(10.0, 4.0)),
            (4.0, 10.0)
        );
    }

    #[test]
    fn adjustment_clamps_width_and_center_to_the_frame_range() {
        let mut state = WindowLevelState::default();
        state.apply_loaded_frame(
            WindowLevel {
                center: 50.0,
                width: 100.0,
            },
            WindowLevel {
                center: 50.0,
                width: 100.0,
            },
            (0.0, 100.0),
            false,
            true,
            None,
        );
        state.adjust(1_000.0, -1_000.0);
        assert_eq!(state.current.center, 200.0);
        assert_eq!(state.current.width, 1.0);
        assert!(state.customized);
        assert_eq!(state.active_preset_label(), "Custom");
    }

    #[test]
    fn reset_restores_the_loaded_default() {
        let mut state = WindowLevelState::default();
        let default = WindowLevel {
            center: 40.0,
            width: 80.0,
        };
        state.apply_loaded_frame(
            default,
            WindowLevel {
                center: 10.0,
                width: 20.0,
            },
            (0.0, 100.0),
            true,
            true,
            Some(WindowPreset::Lung),
        );
        assert_eq!(state.active_preset_label(), "Lung");
        state.reset_current();
        assert_eq!(state.current.center, default.center);
        assert_eq!(state.current.width, default.width);
        assert!(!state.customized);
        assert_eq!(state.active_preset_label(), "Default");
    }

    #[test]
    fn fixed_presets_match_the_reference_values() {
        assert_eq!(
            WindowPreset::Lung.fixed_window(),
            Some(WindowLevel {
                center: -400.0,
                width: 1600.0,
            })
        );
        assert_eq!(
            WindowPreset::Felsenbein.fixed_window(),
            Some(WindowLevel {
                center: 500.0,
                width: 4000.0,
            })
        );
        assert_eq!(WindowPreset::Default.fixed_window(), None);
        assert_eq!(WindowPreset::FullDynamic.fixed_window(), None);
    }

    #[test]
    fn custom_window_requires_finite_values_and_positive_width() {
        let mut state = WindowLevelState::default();

        assert!(!state.set_current(
            WindowLevel {
                center: f64::NAN,
                width: 100.0,
            },
            None,
        ));
        assert!(!state.set_current(
            WindowLevel {
                center: 10.0,
                width: 0.0,
            },
            None,
        ));
        assert!(state.set_current(
            WindowLevel {
                center: 10.0,
                width: 50.0,
            },
            None,
        ));
        assert_eq!(
            state.current,
            WindowLevel {
                center: 10.0,
                width: 50.0,
            }
        );
        assert!(state.customized);
        assert_eq!(state.active_preset_label(), "Custom");
    }

    /// The window dialog edits the window of the frame on screen. When
    /// autoplay moves onto a frame that cannot be decoded while it is open,
    /// it closes at the next frame, and no window is saved for the series.
    #[test]
    fn the_window_dialog_closes_on_a_frame_that_cannot_be_decoded() {
        use crate::app::actions::loading_tests::app_with_video_slice;

        let context = eframe::egui::Context::default();
        let (mut app, _image, _video) = app_with_video_slice("window-dialog");
        assert!(app.load_slice_by_indices(&context, 0, 0, 0, 0));
        app.open_edit_windowing_dialog();
        assert!(app.edit_windowing_dialog.open);
        app.playback.loop_mode = crate::app::state::PlaybackLoopMode::Loop;
        app.advance_autoplay(&context, 2);
        assert!(app.undisplayable_frame.is_some());

        let _ = context.run_ui(eframe::egui::RawInput::default(), |ui| {
            app.show_edit_windowing_dialog(ui.ctx());
        });

        assert!(!app.edit_windowing_dialog.open);
        assert!(app.window_level.by_series.is_empty());
    }
}
