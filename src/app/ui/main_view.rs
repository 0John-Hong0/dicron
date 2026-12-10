//! Composition of the application's major visible regions.

use eframe::egui;

use super::three_d::ThreeDControlAction;
use super::toolbar::ToolbarAction;
use super::{metadata_panel, status_bar as status, three_d, toolbar, viewer};
use crate::app::DicronApp;
use crate::app::state::ResizeSide;
use crate::settings::DicomTreeViewMode;
use crate::theme;

pub(super) fn show(app: &mut DicronApp, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
    let check_for_updates_on_startup = app.settings.check_for_updates_on_startup;
    app.about_dialog
        .poll(ui.ctx(), check_for_updates_on_startup);

    three_d::sync_render_state(app, frame, ui.ctx());
    app.receive_scan_messages(ui.ctx());
    app.receive_volume_job_messages(ui.ctx());
    app.receive_frame_load(ui.ctx());
    app.handle_dropped_paths(ui.ctx());
    app.handle_keyboard_shortcuts(ui.ctx());
    app.handle_autoplay(ui.ctx());
    app.ensure_volume_for_selection(ui.ctx());
    app.ensure_gpu_volume(ui.ctx());
    panel_resize::clamp_panel_widths(ui, &mut app.panel_layout);

    egui::Panel::top("toolbar_panel")
        .frame(theme::toolbar_panel_frame(ui.style()))
        .show_inside(ui, |ui| {
            if let Some(action) = toolbar::show_actions(
                ui,
                app.settings.theme_preference,
                app.open_source.is_some() && !app.scan.is_active() && !app.frame_load.is_active(),
                app.text_encoding,
            ) {
                app.handle_toolbar_action(ui.ctx(), action);
            }

            app.about_dialog.show(ui.ctx(), &mut app.settings);

            // Read after the toolbar action so opening or leaving 3D swaps the
            // control row in the same frame.
            let in_three_d = app.three_d.view_mode.three_d_mode().is_some();

            if toolbar::show_loaded_dicom_status(ui, app.selected_dicom_path.as_deref()) {
                ui.add(egui::Separator::default().spacing(theme::SPACE_XXS));

                if in_three_d {
                    if let Some(action) = three_d::show_control_row(app, ui) {
                        app.handle_three_d_control_action(ui.ctx(), action);
                    }
                } else if let Some(action) = viewer::show_controls(app, ui) {
                    app.handle_viewer_control_action(ui.ctx(), action);
                }
            }

            let _ = status::show_loading_status(ui, app.scan.progress(), app.frame_load.progress());
            // In 3D, 2D and Escape already leave a preparation behind.
            if status::show_volume_build_status(ui, app.three_d.job.progress(), !in_three_d) {
                app.cancel_volume_build();
            }

            if status::show_error_status(ui, app.error_message.as_deref()) {
                app.error_message = None;
            }

            // The panel initially clips to its height from the previous frame. When loading
            // adds status rows, rerun layout so those rows are visible in the grown panel.
            request_toolbar_relayout_if_clipped(ui);
        });

    let viewer_was_collapsed = app.panel_layout.viewer_collapsed();

    if app.panel_layout.is_collapsed(ResizeSide::Left) {
        // `Panel::show_inside` consumes one auto ID. Keep later panel/widget IDs stable when this
        // conditional panel disappears, especially across the collapse discard pass.
        ui.skip_ahead_auto_ids(1);
    } else {
        egui::Panel::left("dicom_tree_panel")
            .exact_size(app.panel_layout.left_width())
            .resizable(false)
            .frame(theme::content_panel_frame(ui.style()))
            .show_inside(ui, |ui| {
                ui.take_available_width();

                ui.heading("DICOM Tree");
                ui.separator();

                let mut tree_view_mode = app.settings.dicom_tree_view_mode;
                ui.horizontal_wrapped(|ui| {
                    ui.label("View:");
                    ui.selectable_value(
                        &mut tree_view_mode,
                        DicomTreeViewMode::SeriesPreviews,
                        "Series previews",
                    );
                    ui.selectable_value(
                        &mut tree_view_mode,
                        DicomTreeViewMode::FileList,
                        "File list",
                    );
                });
                if tree_view_mode != app.settings.dicom_tree_view_mode {
                    app.settings.set_dicom_tree_view_mode(tree_view_mode);
                    app.tree_view_generation = app.tree_view_generation.wrapping_add(1);
                }

                let mut expand_tree = app.settings.expand_tree_by_default;
                if ui
                    .checkbox(&mut expand_tree, "Expand all by default")
                    .on_hover_text(super::dicom_tree::auto_collapse_help_text(tree_view_mode))
                    .changed()
                {
                    app.settings.set_expand_tree_by_default(expand_tree);
                    app.tree_view_generation = app.tree_view_generation.wrapping_add(1);
                }

                app.show_dicom_tree(ui);
            });
    }

    panel_resize::show_resize_rail(ui, ResizeSide::Left, &mut app.panel_layout);

    if app.panel_layout.is_collapsed(ResizeSide::Right) {
        // Match the auto ID consumed by the expanded panel so the rail and viewer keep their IDs.
        ui.skip_ahead_auto_ids(1);
    } else {
        egui::Panel::right("metadata_panel")
            .exact_size(app.panel_layout.right_width())
            .resizable(false)
            .frame(theme::content_panel_frame(ui.style()))
            .show_inside(ui, |ui| {
                ui.take_available_width();
                metadata_panel::show(ui, &mut app.metadata);
            });
    }

    panel_resize::show_resize_rail(ui, ResizeSide::Right, &mut app.panel_layout);

    match (viewer_was_collapsed, app.panel_layout.viewer_collapsed()) {
        (false, true) => app.stop_viewer_work(),
        (true, false) => app.decode_frame_selected_while_collapsed(ui.ctx()),
        _ => {}
    }

    if app.panel_layout.viewer_collapsed() {
        // The side panels share the whole width; keep later IDs as the viewer leaves them.
        ui.skip_ahead_auto_ids(1);
    } else {
        let in_three_d = app.three_d.view_mode.three_d_mode().is_some();

        egui::CentralPanel::default()
            .frame(theme::viewer_frame(ui.style()))
            .show_inside(ui, |ui| {
                let dark_style = ui.ctx().style_of(egui::Theme::Dark);
                ui.set_style(dark_style);

                if in_three_d {
                    three_d::show_body(app, ui);
                } else {
                    viewer::show(app, ui);
                }
            });
    }

    app.about_dialog.show_notification(ui.ctx());
    app.show_edit_windowing_dialog(ui.ctx());
    show_low_resolution_prompt(app, ui.ctx());

    app.keyboard_owned_last_frame = ui.ctx().text_edit_focused();
}

/// The warning shown before a coarse series is opened in 3D.
fn show_low_resolution_prompt(app: &mut DicronApp, context: &egui::Context) {
    let Some(prompt) = &app.three_d.low_resolution_prompt else {
        return;
    };
    let geometry = &prompt.prepared.series.geometry;
    let slice_count = geometry.slice_count;
    let slice_thickness_mm = geometry.slice_thickness_mm;
    let slice_spacing = geometry.slice_spacing_text();
    let cause = prompt.cause.clone();
    let mut accepted = false;

    let modal_response =
        egui::Modal::new(egui::Id::new("low_resolution_three_d_dialog")).show(context, |ui| {
            ui.set_min_width(360.0);
            ui.set_max_width(440.0);
            ui.heading("Low-resolution 3D source");
            ui.separator();

            ui.label(format!("Images: {slice_count}"));
            ui.label(format!(
                "Slice Thickness: {}",
                slice_thickness_mm
                    .map_or_else(|| "-".to_owned(), |thickness| format!("{thickness:.2} mm"))
            ));
            ui.label(format!("Z Spacing: {slice_spacing}"));

            ui.add_space(theme::SPACE_XS);
            ui.add(
                egui::Label::new(format!(
                    "This series has {cause}, so coronal, sagittal and 3D views may show \
                     stair-stepping or blurring."
                ))
                .wrap(),
            );
            ui.add_space(theme::SPACE_SM);

            ui.horizontal(|ui| {
                if ui.button("Open Low-resolution 3D").clicked() {
                    accepted = true;
                    ui.close();
                }

                if ui.button("Cancel").clicked() {
                    ui.close();
                }
            });
        });

    if modal_response.should_close() {
        if accepted {
            app.accept_low_resolution_prompt();
        } else {
            app.cancel_low_resolution_prompt();
        }
    }
}

fn request_toolbar_relayout_if_clipped(ui: &egui::Ui) {
    if ui.min_rect().bottom() > ui.clip_rect().bottom() + 1.0 {
        ui.ctx()
            .request_discard("toolbar content grew beyond panel clip");
    }
}

#[cfg(test)]
mod toolbar_tests {
    use std::time::Instant;

    use super::*;
    use crate::app::background_tasks::ScanProgress;
    use crate::app::frame_loading::FrameLoadPhase;

    #[test]
    fn loading_status_stays_visible_and_in_place_through_scan_to_image_handoff() {
        let context = egui::Context::default();
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1_200.0, 700.0),
            )),
            ..Default::default()
        };
        let show_toolbar =
            |scan_state: Option<&ScanProgress>,
             image_phase: Option<FrameLoadPhase>,
             layouts: &mut Vec<(egui::Rect, Option<egui::Rect>, bool)>| {
                context.run_ui(input(), |ui| {
                    let panel = egui::Panel::top("test_toolbar")
                        .frame(theme::toolbar_panel_frame(ui.style()))
                        .show_inside(ui, |ui| {
                            let _ = ui.button("Open Folder");
                            let bar = status::show_loading_status(ui, scan_state, image_phase);
                            let visible = ui.min_rect().bottom() <= ui.clip_rect().bottom() + 1.0;
                            request_toolbar_relayout_if_clipped(ui);
                            (bar.map(|bar| bar.rect), visible)
                        });
                    layouts.push((panel.response.rect, panel.inner.0, panel.inner.1));
                })
            };

        let mut layouts = Vec::new();
        show_toolbar(None, None, &mut layouts);
        let idle_rect = layouts.last().unwrap().0;
        assert!(layouts.last().unwrap().1.is_none());
        let scan_state = ScanProgress {
            source_label: "sample folder/".repeat(30),
            started_at: Instant::now(),
            processed_file_count: 0,
            total_file_count: 4,
            readable_dicom_count: 0,
        };
        layouts.clear();
        let output = show_toolbar(Some(&scan_state), None, &mut layouts);

        assert_eq!(
            layouts.iter().map(|layout| layout.2).collect::<Vec<_>>(),
            [false, true]
        );
        assert_eq!(output.platform_output.num_completed_passes, 2);
        let scan_layout = *layouts.last().unwrap();
        assert!(scan_layout.1.is_some());

        for phase in [
            FrameLoadPhase::Decoding,
            FrameLoadPhase::Rendering,
            FrameLoadPhase::PreparingDisplay,
        ] {
            layouts.clear();
            let output = show_toolbar(None, Some(phase), &mut layouts);
            assert_eq!(output.platform_output.num_completed_passes, 1);
            assert_eq!(layouts, [scan_layout]);
        }

        layouts.clear();
        show_toolbar(None, None, &mut layouts);
        assert_eq!(layouts.last().unwrap().0, idle_rect);
        assert!(layouts.last().unwrap().1.is_none());

        layouts.clear();
        let output = show_toolbar(None, Some(FrameLoadPhase::Decoding), &mut layouts);
        assert_eq!(
            layouts.iter().map(|layout| layout.2).collect::<Vec<_>>(),
            [false, true]
        );
        assert_eq!(output.platform_output.num_completed_passes, 2);
    }
}

#[cfg(test)]
mod viewer_collapse_tests {
    use super::*;
    use crate::app::actions::loading_tests::{temporary_file, write_single_pixel_dicom};

    const WINDOW: egui::Vec2 = egui::vec2(1_200.0, 700.0);

    /// One frame of the whole window with these input events, and every
    /// shape it paints.
    fn show_window(
        context: &egui::Context,
        app: &mut DicronApp,
        events: Vec<egui::Event>,
    ) -> Vec<egui::Shape> {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, WINDOW)),
            max_texture_side: Some(8192),
            events,
            ..Default::default()
        };
        let mut frame = eframe::Frame::_new_kittest();
        let output = context.run_ui(input, |ui| show(app, ui, &mut frame));

        let mut shapes = Vec::new();
        let mut stack: Vec<_> = output
            .shapes
            .into_iter()
            .map(|clipped| clipped.shape)
            .collect();
        while let Some(shape) = stack.pop() {
            match shape {
                egui::Shape::Vec(nested) => stack.extend(nested),
                shape => shapes.push(shape),
            }
        }
        shapes
    }

    fn pointer_button(position: egui::Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos: position,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// Where the resize grips are painted, by x, left to right.
    fn grips(shapes: &[egui::Shape]) -> Vec<f32> {
        let mut grips: Vec<f32> = shapes
            .iter()
            .filter_map(|shape| match shape {
                egui::Shape::LineSegment { points, .. }
                    if points[0].x == points[1].x && (points[1].y - points[0].y).abs() == 40.0 =>
                {
                    Some(points[0].x)
                }
                _ => None,
            })
            .collect();
        grips.sort_by(f32::total_cmp);
        grips
    }

    fn paints_texture(shapes: &[egui::Shape], texture: egui::TextureId) -> bool {
        shapes.iter().any(|shape| match shape {
            egui::Shape::Mesh(mesh) => mesh.texture_id == texture,
            _ => false,
        })
    }

    /// Whether egui outlined a widget in its error colour, as it does in a
    /// debug build where a widget takes another one's place or ID.
    fn paints_error_outline(context: &egui::Context, shapes: &[egui::Shape]) -> bool {
        let error_color = context.style_of(egui::Theme::Dark).visuals.error_fg_color;

        shapes.iter().any(|shape| match shape {
            egui::Shape::Rect(rect) => rect.stroke.color == error_color && rect.stroke.width > 0.0,
            _ => false,
        })
    }

    fn paints_text(shapes: &[egui::Shape], text: &str) -> bool {
        shapes.iter().any(|shape| match shape {
            egui::Shape::Text(shape) => shape.galley.text() == text,
            _ => false,
        })
    }

    /// Dragging either rail across the viewer collapses it: one rail with its
    /// grip in the middle stays between the tree and the tags, the image is
    /// no longer painted, and egui outlines no widget for taking another's
    /// place. Dragged back in the same drag, the viewer and its image return
    /// between two rails.
    #[test]
    fn dragging_a_rail_across_the_viewer_leaves_one_grip_between_the_panels() {
        let context = egui::Context::default();
        let path = temporary_file("main-view-collapse");
        write_single_pixel_dicom(&path);
        let mut app = DicronApp {
            dicom_index: Some(crate::dicom::build_for_file(&path).unwrap()),
            ..Default::default()
        };
        // A test does not ask the network for releases.
        app.about_dialog.startup_check_pending = false;
        assert!(
            !app.panel_layout.viewer_collapsed(),
            "a window opens with the viewer"
        );
        assert!(app.load_slice_by_indices(&context, 0, 0, 0, 0));
        let texture = app.loaded_image.as_ref().unwrap().texture.id();

        let shown = show_window(&context, &mut app, Vec::new());
        assert!(paints_texture(&shown, texture));
        assert_eq!(grips(&shown).len(), 2);

        for side in [ResizeSide::Left, ResizeSide::Right] {
            let (rail_x, across_x) = match side {
                ResizeSide::Left => (
                    app.panel_layout.left_width() + theme::SPACE_SM / 2.0,
                    WINDOW.x - 10.0,
                ),
                ResizeSide::Right => (
                    WINDOW.x - app.panel_layout.right_width() - theme::SPACE_SM / 2.0,
                    10.0,
                ),
            };
            let rail = egui::pos2(rail_x, WINDOW.y / 2.0);
            show_window(
                &context,
                &mut app,
                vec![egui::Event::PointerMoved(rail), pointer_button(rail, true)],
            );
            let across = egui::pos2(across_x, rail.y);
            let collapsed =
                show_window(&context, &mut app, vec![egui::Event::PointerMoved(across)]);

            assert_eq!(app.panel_layout.viewer_covered_by, Some(side));
            let tree_width = app.panel_layout.left_width();
            assert_eq!(
                tree_width + theme::SPACE_SM * 2.0 + app.panel_layout.right_width(),
                WINDOW.x
            );
            assert_eq!(
                grips(&collapsed),
                [tree_width + theme::SPACE_SM],
                "{side:?}"
            );
            assert!(!paints_texture(&collapsed, texture));
            assert!(!paints_text(&collapsed, "Open a DICOM file or folder."));
            assert!(paints_text(&collapsed, "DICOM Tags"));
            assert!(!paints_error_outline(&context, &collapsed), "{side:?}");

            let restored = show_window(&context, &mut app, vec![egui::Event::PointerMoved(rail)]);
            show_window(&context, &mut app, vec![pointer_button(rail, false)]);

            assert!(!app.panel_layout.viewer_collapsed());
            assert!(paints_texture(&restored, texture));
            assert_eq!(grips(&restored), grips(&shown), "{side:?}");
            assert!(!paints_error_outline(&context, &restored), "{side:?}");
        }
    }
}

impl DicronApp {
    fn handle_toolbar_action(&mut self, context: &egui::Context, action: ToolbarAction) {
        match action {
            ToolbarAction::OpenDicom => self.open_dicom_file(context),
            ToolbarAction::OpenFolder => self.open_dicom_folder(context),
            ToolbarAction::SetEncoding(text_encoding) => {
                self.reopen_with_encoding(context, text_encoding);
            }
            ToolbarAction::ShowAbout => self.about_dialog.open(context),
            ToolbarAction::SetTheme(theme_preference) => {
                self.set_theme_preference(context, theme_preference);
            }
        }
    }

    fn handle_three_d_control_action(
        &mut self,
        context: &egui::Context,
        action: ThreeDControlAction,
    ) {
        match action {
            ThreeDControlAction::LeaveThreeD => self.leave_three_d(),
            ThreeDControlAction::SetMode(mode) => self.open_three_d_mode(context, mode),
            ThreeDControlAction::ResetView => self.reset_three_d_view(),
            ThreeDControlAction::SetQuality(quality) => self.set_mpr_quality(context, quality),
        }
    }

    fn handle_viewer_control_action(
        &mut self,
        context: &egui::Context,
        action: viewer::ViewerControlAction,
    ) {
        match action {
            viewer::ViewerControlAction::OpenThreeD(mode) => self.open_three_d_mode(context, mode),
            viewer::ViewerControlAction::ResetView => self.reset_view(context),
            viewer::ViewerControlAction::FlipHorizontal => self.flip_viewer_horizontal(),
            viewer::ViewerControlAction::FlipVertical => self.flip_viewer_vertical(),
            viewer::ViewerControlAction::RotateClockwise => self.rotate_viewer_clockwise(),
            viewer::ViewerControlAction::ApplyWindowPreset(preset) => {
                self.apply_window_preset(context, preset);
            }
            viewer::ViewerControlAction::OpenEditWindowing => self.open_edit_windowing_dialog(),
        }
    }
}

mod panel_resize {
    use crate::app::state::{PanelLayout, PanelResizeDrag, ResizeSide, SidePanelLayout};
    use crate::theme;
    use eframe::egui;

    const LEFT_MIN_WIDTH: f32 = 240.0;
    const RIGHT_MIN_WIDTH: f32 = 260.0;
    /// The narrowest the viewer is shown. Dragged narrower than half of it,
    /// it collapses, as a side panel does under half of its minimum width.
    const MIN_VIEWER_WIDTH: f32 = 160.0;
    const HANDLE_WIDTH: f32 = theme::SPACE_SM;
    const RESIZE_GRIP_LENGTH: f32 = 40.0;

    impl PanelLayout {
        pub(super) fn left_width(&self) -> f32 {
            self.effective_width(ResizeSide::Left)
        }

        pub(super) fn right_width(&self) -> f32 {
            self.effective_width(ResizeSide::Right)
        }

        pub(super) fn is_collapsed(&self, side: ResizeSide) -> bool {
            self.panel(side).collapsed
        }

        fn panel(&self, side: ResizeSide) -> &SidePanelLayout {
            match side {
                ResizeSide::Left => &self.left,
                ResizeSide::Right => &self.right,
            }
        }

        fn panel_mut(&mut self, side: ResizeSide) -> &mut SidePanelLayout {
            match side {
                ResizeSide::Left => &mut self.left,
                ResizeSide::Right => &mut self.right,
            }
        }

        fn effective_width(&self, side: ResizeSide) -> f32 {
            let panel = self.panel(side);
            if panel.collapsed { 0.0 } else { panel.width }
        }

        /// Whether the side's rail stands for something collapsed: its own
        /// panel, or the viewer that panel covers.
        fn rail_collapsed(&self, side: ResizeSide) -> bool {
            self.is_collapsed(side) || self.viewer_covered_by == Some(side)
        }
    }

    /// A rail is as wide as a handle, except the one left between the panels
    /// by a collapsed viewer, which takes the place of both rails. Its edges
    /// then match neither rail's, so no widget takes over another's place.
    fn rail_width(layout: &PanelLayout, side: ResizeSide) -> f32 {
        if layout.viewer_covered_by == Some(side) {
            HANDLE_WIDTH * 2.0
        } else {
            HANDLE_WIDTH
        }
    }

    pub(super) fn clamp_panel_widths(ui: &egui::Ui, layout: &mut PanelLayout) {
        clamp_panel_widths_for_content(layout, ui.ctx().content_rect().width());
    }

    pub(super) fn show_resize_rail(ui: &mut egui::Ui, side: ResizeSide, layout: &mut PanelLayout) {
        if layout.viewer_covered_by == Some(side.opposite()) {
            // The rail of the panel covering the viewer stands alone between the two panels.
            // Keep later IDs as the rail panel leaves them.
            ui.skip_ahead_auto_ids(1);
            return;
        }

        let rail_panel = match side {
            ResizeSide::Left => egui::Panel::left("left_panel_resize_rail"),
            ResizeSide::Right => egui::Panel::right("right_panel_resize_rail"),
        };

        rail_panel
            .exact_size(rail_width(layout, side))
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::NONE)
            .show_inside(ui, |ui| {
                show_resize_handle(ui, side, layout);
            });
    }

    fn show_resize_handle(ui: &mut egui::Ui, side: ResizeSide, layout: &mut PanelLayout) {
        let handle_rect = ui.max_rect();
        let handle_id = match side {
            ResizeSide::Left => "left_panel_resize_handle",
            ResizeSide::Right => "right_panel_resize_handle",
        };
        let response = ui.interact(handle_rect, ui.id().with(handle_id), egui::Sense::drag());

        if response.hovered() || response.dragged() {
            show_resize_cursor(ui);
        }

        if response.drag_started()
            || (response.dragged() && layout.panel(side).resize_drag.is_none())
        {
            begin_resize_drag(layout, side);
        }

        if response.dragged()
            && let Some(total_drag_delta) = response.total_drag_delta()
        {
            let signed_drag_delta = side.signed_drag_delta(total_drag_delta.x);
            match update_panel_from_drag(
                layout,
                side,
                signed_drag_delta,
                ui.ctx().content_rect().width(),
            ) {
                PanelTransition::Collapsed => {
                    ui.ctx().request_discard("side panel collapsed");
                }
                PanelTransition::Restored => {
                    ui.ctx().request_discard("side panel restored");
                }
                PanelTransition::ViewerCollapsed => {
                    ui.ctx().request_discard("viewer collapsed");
                }
                PanelTransition::ViewerRestored => {
                    ui.ctx().request_discard("viewer restored");
                }
                PanelTransition::None => {}
            }
        }

        if response.drag_stopped() {
            finish_resize_drag(layout, side);
        }

        paint_resize_handle(
            ui,
            handle_rect,
            side,
            layout.rail_collapsed(side),
            &response,
        );
    }

    fn begin_resize_drag(layout: &mut PanelLayout, side: ResizeSide) {
        let panel = layout.panel_mut(side);
        if panel.resize_drag.is_some() {
            return;
        }

        panel.resize_drag = Some(PanelResizeDrag {
            start_width: if panel.collapsed { 0.0 } else { panel.width },
        });
    }

    fn finish_resize_drag(layout: &mut PanelLayout, side: ResizeSide) {
        layout.panel_mut(side).resize_drag = None;
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum PanelTransition {
        None,
        Collapsed,
        Restored,
        ViewerCollapsed,
        ViewerRestored,
    }

    fn update_panel_from_drag(
        layout: &mut PanelLayout,
        side: ResizeSide,
        signed_drag_delta: f32,
        content_width: f32,
    ) -> PanelTransition {
        let Some(resize_drag) = layout.panel(side).resize_drag else {
            return PanelTransition::None;
        };

        let requested_width = resize_drag.start_width + signed_drag_delta;
        let should_be_collapsed = should_collapse(side, requested_width);

        if should_be_collapsed {
            if layout.is_collapsed(side) {
                PanelTransition::None
            } else {
                collapse_panel(layout, side);
                PanelTransition::Collapsed
            }
        } else {
            let was_collapsed = layout.is_collapsed(side);
            let viewer_was_covered = layout.viewer_covered_by == Some(side);
            let covers_viewer = should_cover_viewer(layout, side, requested_width, content_width);

            if covers_viewer {
                layout.viewer_covered_by = Some(side);
                fill_viewer_width(layout, side, content_width);
            } else {
                if viewer_was_covered {
                    layout.viewer_covered_by = None;
                }
                resize_expanded_panel(layout, side, requested_width, content_width);
            }
            layout.panel_mut(side).collapsed = false;

            if was_collapsed {
                PanelTransition::Restored
            } else if covers_viewer && !viewer_was_covered {
                PanelTransition::ViewerCollapsed
            } else if !covers_viewer && viewer_was_covered {
                PanelTransition::ViewerRestored
            } else {
                PanelTransition::None
            }
        }
    }

    /// Whether a rail dragged to give its panel `requested_width` leaves the
    /// viewer less than half its minimum width, so the panel covers it. Only
    /// a viewer between two shown panels collapses, for them to share its
    /// width.
    fn should_cover_viewer(
        layout: &PanelLayout,
        side: ResizeSide,
        requested_width: f32,
        content_width: f32,
    ) -> bool {
        let opposite = side.opposite();
        let requested_viewer_width =
            content_width - HANDLE_WIDTH * 2.0 - layout.panel(opposite).width - requested_width;

        !layout.is_collapsed(opposite) && requested_viewer_width < MIN_VIEWER_WIDTH / 2.0
    }

    /// Give the panel covering the viewer all the width the other panel and
    /// the rail between them leave.
    fn fill_viewer_width(layout: &mut PanelLayout, side: ResizeSide, content_width: f32) {
        let opposite_width = layout.panel(side.opposite()).width;
        layout.panel_mut(side).width = content_width - rail_width(layout, side) - opposite_width;
    }

    fn clamp_panel_widths_for_content(layout: &mut PanelLayout, content_width: f32) {
        if let Some(side) = layout.viewer_covered_by {
            // The other panel keeps its width, down to what leaves the covering
            // one its minimum, and the covering one takes the rest.
            let opposite = side.opposite();
            let opposite_maximum =
                (content_width - rail_width(layout, side) - side.minimum_width())
                    .max(opposite.minimum_width());
            let opposite_width = layout
                .panel(opposite)
                .width
                .clamp(opposite.minimum_width(), opposite_maximum);
            layout.panel_mut(opposite).width = opposite_width;
            fill_viewer_width(layout, side, content_width);
            return;
        }

        for side in [ResizeSide::Left, ResizeSide::Right] {
            if !layout.is_collapsed(side) {
                let current_width = layout.panel(side).width;
                resize_expanded_panel(layout, side, current_width, content_width);
            }
        }
    }

    fn resize_expanded_panel(
        layout: &mut PanelLayout,
        side: ResizeSide,
        requested_width: f32,
        content_width: f32,
    ) {
        let width = clamp_expanded_width(layout, side, requested_width, content_width);
        layout.panel_mut(side).width = width;
    }

    fn clamp_expanded_width(
        layout: &PanelLayout,
        side: ResizeSide,
        requested_width: f32,
        content_width: f32,
    ) -> f32 {
        requested_width.clamp(
            side.minimum_width(),
            max_panel_width(layout, side, content_width),
        )
    }

    fn max_panel_width(layout: &PanelLayout, side: ResizeSide, content_width: f32) -> f32 {
        let opposite_width = layout.effective_width(side.opposite());
        let resize_rails_width = HANDLE_WIDTH * 2.0;
        (content_width - opposite_width - resize_rails_width - MIN_VIEWER_WIDTH)
            .max(side.minimum_width())
    }

    fn collapse_panel(layout: &mut PanelLayout, side: ResizeSide) {
        layout.panel_mut(side).collapsed = true;
        // The viewer takes the place of a panel that covered it.
        if layout.viewer_covered_by == Some(side) {
            layout.viewer_covered_by = None;
        }
    }

    fn should_collapse(side: ResizeSide, requested_width: f32) -> bool {
        requested_width < side.collapse_threshold()
    }

    fn show_resize_cursor(ui: &mut egui::Ui) {
        ui.output_mut(|output| {
            output.cursor_icon = egui::CursorIcon::ResizeHorizontal;
        });
    }

    fn paint_resize_handle(
        ui: &egui::Ui,
        handle_rect: egui::Rect,
        side: ResizeSide,
        collapsed: bool,
        response: &egui::Response,
    ) {
        let visuals = if response.hovered() || response.dragged() {
            &ui.visuals().widgets.hovered
        } else {
            &ui.visuals().widgets.inactive
        };

        let rail_fill = if response.hovered() || response.dragged() {
            visuals.weak_bg_fill
        } else {
            ui.visuals().panel_fill
        };
        ui.painter().rect_filled(handle_rect, 0.0, rail_fill);

        let divider_x = match side {
            ResizeSide::Left => handle_rect.right() - 0.5,
            ResizeSide::Right => handle_rect.left() + 0.5,
        };
        ui.painter().line_segment(
            [
                egui::pos2(divider_x, handle_rect.top()),
                egui::pos2(divider_x, handle_rect.bottom()),
            ],
            ui.visuals().widgets.noninteractive.bg_stroke,
        );

        let half_grip_length =
            (RESIZE_GRIP_LENGTH / 2.0).min((handle_rect.height() / 2.0 - 2.0).max(0.0));
        let grip_center_x = handle_rect.center().x + side.grip_center_offset(collapsed);
        ui.painter().line_segment(
            [
                egui::pos2(grip_center_x, handle_rect.center().y - half_grip_length),
                egui::pos2(grip_center_x, handle_rect.center().y + half_grip_length),
            ],
            visuals.fg_stroke,
        );
    }

    impl ResizeSide {
        const fn opposite(self) -> Self {
            match self {
                Self::Left => Self::Right,
                Self::Right => Self::Left,
            }
        }

        const fn minimum_width(self) -> f32 {
            match self {
                Self::Left => LEFT_MIN_WIDTH,
                Self::Right => RIGHT_MIN_WIDTH,
            }
        }

        const fn collapse_threshold(self) -> f32 {
            self.minimum_width() / 2.0
        }

        const fn signed_drag_delta(self, horizontal_drag_delta: f32) -> f32 {
            match self {
                Self::Left => horizontal_drag_delta,
                Self::Right => -horizontal_drag_delta,
            }
        }

        const fn grip_center_offset(self, collapsed: bool) -> f32 {
            if collapsed {
                return 0.0;
            }

            match self {
                Self::Left => -0.5,
                Self::Right => 0.5,
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const WIDE_CONTENT: f32 = 2_000.0;

        fn show_test_panel_layout(ui: &mut egui::Ui, layout: &mut PanelLayout) {
            if layout.is_collapsed(ResizeSide::Left) {
                ui.skip_ahead_auto_ids(1);
            } else {
                egui::Panel::left("test_left_panel")
                    .exact_size(layout.left_width())
                    .resizable(false)
                    .show_inside(ui, |_| {});
            }

            show_resize_rail(ui, ResizeSide::Left, layout);

            if layout.is_collapsed(ResizeSide::Right) {
                ui.skip_ahead_auto_ids(1);
            } else {
                egui::Panel::right("test_right_panel")
                    .exact_size(layout.right_width())
                    .resizable(false)
                    .show_inside(ui, |_| {});
            }

            show_resize_rail(ui, ResizeSide::Right, layout);

            if layout.viewer_collapsed() {
                ui.skip_ahead_auto_ids(1);
            } else {
                egui::CentralPanel::default().show_inside(ui, |_| {});
            }
        }

        fn test_input() -> egui::RawInput {
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1_200.0, 700.0),
                )),
                ..Default::default()
            }
        }

        fn contains_outline_color(
            shapes: &[egui::epaint::ClippedShape],
            color: egui::Color32,
        ) -> bool {
            fn shape_contains_color(shape: &egui::Shape, color: egui::Color32) -> bool {
                match shape {
                    egui::Shape::Rect(rect) => {
                        rect.stroke.color == color && rect.stroke.width > 0.0
                    }
                    egui::Shape::Vec(shapes) => shapes
                        .iter()
                        .any(|shape| shape_contains_color(shape, color)),
                    _ => false,
                }
            }

            shapes
                .iter()
                .any(|shape| shape_contains_color(&shape.shape, color))
        }

        /// An expanded panel is at least its minimum width, and at most what
        /// leaves the viewer its minimum width, however wide the window.
        #[test]
        fn expanded_widths_clamp_to_their_minimum_and_the_minimum_viewer_width() {
            let widest = WIDE_CONTENT - HANDLE_WIDTH * 2.0 - MIN_VIEWER_WIDTH;
            let mut layout = PanelLayout::default();
            collapse_panel(&mut layout, ResizeSide::Right);

            resize_expanded_panel(&mut layout, ResizeSide::Left, 10.0, WIDE_CONTENT);
            assert_eq!(layout.left.width, LEFT_MIN_WIDTH);

            resize_expanded_panel(&mut layout, ResizeSide::Left, 10_000.0, WIDE_CONTENT);
            assert_eq!(layout.left.width, widest);

            layout.right.collapsed = false;
            collapse_panel(&mut layout, ResizeSide::Left);

            resize_expanded_panel(&mut layout, ResizeSide::Right, 10.0, WIDE_CONTENT);
            assert_eq!(layout.right.width, RIGHT_MIN_WIDTH);

            resize_expanded_panel(&mut layout, ResizeSide::Right, 10_000.0, WIDE_CONTENT);
            assert_eq!(layout.right.width, widest);
        }

        #[test]
        fn collapse_requires_dragging_into_the_outer_edge_threshold() {
            let left_threshold = LEFT_MIN_WIDTH / 2.0;
            let right_threshold = RIGHT_MIN_WIDTH / 2.0;

            assert!(should_collapse(ResizeSide::Left, left_threshold - 1.0));
            assert!(!should_collapse(ResizeSide::Left, left_threshold));
            assert!(should_collapse(ResizeSide::Right, right_threshold - 1.0));
            assert!(!should_collapse(ResizeSide::Right, right_threshold));
        }

        #[test]
        fn collapsed_grips_use_the_geometric_rail_center() {
            assert_eq!(ResizeSide::Left.grip_center_offset(true), 0.0);
            assert_eq!(ResizeSide::Right.grip_center_offset(true), 0.0);
            assert_eq!(ResizeSide::Left.grip_center_offset(false), -0.5);
            assert_eq!(ResizeSide::Right.grip_center_offset(false), 0.5);
        }

        #[test]
        fn collapsed_panels_survive_clamping_and_use_no_layout_width() {
            let mut layout = PanelLayout::default();
            collapse_panel(&mut layout, ResizeSide::Left);
            collapse_panel(&mut layout, ResizeSide::Right);

            clamp_panel_widths_for_content(&mut layout, 700.0);

            assert!(layout.is_collapsed(ResizeSide::Left));
            assert!(layout.is_collapsed(ResizeSide::Right));
            assert_eq!(layout.left_width(), 0.0);
            assert_eq!(layout.right_width(), 0.0);
        }

        #[test]
        fn a_collapsed_opposite_panel_increases_the_available_maximum() {
            let mut layout = PanelLayout::default();
            let content_width = 900.0;

            assert_eq!(
                max_panel_width(&layout, ResizeSide::Left, content_width),
                384.0
            );

            collapse_panel(&mut layout, ResizeSide::Right);

            assert_eq!(
                max_panel_width(&layout, ResizeSide::Left, content_width),
                724.0
            );
        }

        #[test]
        fn clamping_preserves_the_minimum_viewer_width() {
            let mut layout = PanelLayout::default();
            layout.left.width = 1_000.0;
            layout.right.width = 1_000.0;
            let content_width = 1_200.0;

            clamp_panel_widths_for_content(&mut layout, content_width);

            let viewer_width =
                content_width - layout.left_width() - layout.right_width() - HANDLE_WIDTH * 2.0;
            assert!(viewer_width >= MIN_VIEWER_WIDTH);
        }

        #[test]
        fn one_expanded_drag_can_collapse_and_restore_without_releasing() {
            let mut layout = PanelLayout::default();
            layout.left.width = 350.0;
            begin_resize_drag(&mut layout, ResizeSide::Left);

            assert_eq!(
                update_panel_from_drag(&mut layout, ResizeSide::Left, -250.0, WIDE_CONTENT),
                PanelTransition::Collapsed
            );
            assert!(layout.is_collapsed(ResizeSide::Left));
            assert!(layout.left.resize_drag.is_some());

            assert_eq!(
                update_panel_from_drag(&mut layout, ResizeSide::Left, -200.0, WIDE_CONTENT),
                PanelTransition::Restored
            );
            assert!(!layout.is_collapsed(ResizeSide::Left));
            assert_eq!(layout.left.width, LEFT_MIN_WIDTH);
            assert!(layout.left.resize_drag.is_some());
            clamp_panel_widths_for_content(&mut layout, WIDE_CONTENT);
            assert_eq!(layout.left.width, LEFT_MIN_WIDTH);

            finish_resize_drag(&mut layout, ResizeSide::Left);
            assert_eq!(layout.left.width, LEFT_MIN_WIDTH);
            assert!(layout.left.resize_drag.is_none());
        }

        #[test]
        fn a_drag_started_collapsed_uses_the_same_threshold_and_pointer_origin() {
            let mut layout = PanelLayout::default();
            layout.left.width = 350.0;
            collapse_panel(&mut layout, ResizeSide::Left);
            begin_resize_drag(&mut layout, ResizeSide::Left);
            let threshold = ResizeSide::Left.collapse_threshold();

            assert_eq!(layout.left.resize_drag.unwrap().start_width, 0.0);

            assert_eq!(
                update_panel_from_drag(
                    &mut layout,
                    ResizeSide::Left,
                    threshold - 1.0,
                    WIDE_CONTENT,
                ),
                PanelTransition::None
            );
            assert!(layout.is_collapsed(ResizeSide::Left));

            assert_eq!(
                update_panel_from_drag(&mut layout, ResizeSide::Left, threshold, WIDE_CONTENT,),
                PanelTransition::Restored
            );
            assert_eq!(layout.left.width, LEFT_MIN_WIDTH);
            clamp_panel_widths_for_content(&mut layout, WIDE_CONTENT);
            assert_eq!(layout.left.width, LEFT_MIN_WIDTH);

            assert_eq!(
                update_panel_from_drag(
                    &mut layout,
                    ResizeSide::Left,
                    threshold - 1.0,
                    WIDE_CONTENT,
                ),
                PanelTransition::Collapsed
            );
            assert!(layout.left.resize_drag.is_some());
        }

        #[test]
        fn panels_collapse_and_restore_independently() {
            let mut layout = PanelLayout::default();
            collapse_panel(&mut layout, ResizeSide::Left);
            collapse_panel(&mut layout, ResizeSide::Right);

            begin_resize_drag(&mut layout, ResizeSide::Right);
            assert_eq!(
                update_panel_from_drag(
                    &mut layout,
                    ResizeSide::Right,
                    ResizeSide::Right.collapse_threshold() + 1.0,
                    WIDE_CONTENT,
                ),
                PanelTransition::Restored
            );
            finish_resize_drag(&mut layout, ResizeSide::Right);

            assert!(layout.is_collapsed(ResizeSide::Left));
            assert!(!layout.is_collapsed(ResizeSide::Right));
            assert_eq!(layout.right.width, RIGHT_MIN_WIDTH);

            begin_resize_drag(&mut layout, ResizeSide::Left);
            assert_eq!(
                update_panel_from_drag(
                    &mut layout,
                    ResizeSide::Left,
                    ResizeSide::Left.collapse_threshold() + 1.0,
                    WIDE_CONTENT,
                ),
                PanelTransition::Restored
            );
            finish_resize_drag(&mut layout, ResizeSide::Left);

            assert!(!layout.is_collapsed(ResizeSide::Left));
            assert_eq!(layout.left.width, LEFT_MIN_WIDTH);
        }

        const CONTENT: f32 = 1_200.0;

        fn viewer_width(layout: &PanelLayout) -> f32 {
            CONTENT - layout.left_width() - layout.right_width() - HANDLE_WIDTH * 2.0
        }

        /// Either rail dragged toward the other side shrinks the viewer down
        /// to its minimum width, holds it there until the drag passes half of
        /// it, then collapses it: the dragged panel takes its width, and the
        /// two panels and the one rail between them fill the window. The same
        /// drag, back out, restores it.
        #[test]
        fn dragging_either_rail_shrinks_the_viewer_to_its_minimum_then_collapses_it() {
            for side in [ResizeSide::Left, ResizeSide::Right] {
                let mut layout = PanelLayout::default();
                let opposite_width = layout.panel(side.opposite()).width;
                let initial_viewer_width = viewer_width(&layout);
                let drag_to = |layout: &mut PanelLayout, viewer_width_left: f32| {
                    update_panel_from_drag(
                        layout,
                        side,
                        initial_viewer_width - viewer_width_left,
                        CONTENT,
                    )
                };
                begin_resize_drag(&mut layout, side);

                assert_eq!(
                    drag_to(&mut layout, MIN_VIEWER_WIDTH + 10.0),
                    PanelTransition::None
                );
                assert_eq!(viewer_width(&layout), MIN_VIEWER_WIDTH + 10.0, "{side:?}");
                assert_eq!(
                    drag_to(&mut layout, MIN_VIEWER_WIDTH / 2.0),
                    PanelTransition::None
                );
                assert_eq!(viewer_width(&layout), MIN_VIEWER_WIDTH, "{side:?}");
                assert!(!layout.viewer_collapsed());

                assert_eq!(
                    drag_to(&mut layout, MIN_VIEWER_WIDTH / 2.0 - 1.0),
                    PanelTransition::ViewerCollapsed
                );
                assert_eq!(layout.viewer_covered_by, Some(side));
                assert_eq!(
                    layout.left_width() + HANDLE_WIDTH * 2.0 + layout.right_width(),
                    CONTENT,
                    "{side:?}"
                );
                assert_eq!(layout.panel(side.opposite()).width, opposite_width);
                clamp_panel_widths_for_content(&mut layout, CONTENT);
                assert!(layout.viewer_collapsed());
                assert_eq!(
                    layout.left_width() + HANDLE_WIDTH * 2.0 + layout.right_width(),
                    CONTENT
                );

                assert_eq!(
                    drag_to(&mut layout, MIN_VIEWER_WIDTH / 2.0),
                    PanelTransition::ViewerRestored
                );
                assert!(!layout.viewer_collapsed());
                assert_eq!(viewer_width(&layout), MIN_VIEWER_WIDTH, "{side:?}");
                assert_eq!(
                    drag_to(&mut layout, initial_viewer_width),
                    PanelTransition::None
                );
                assert_eq!(viewer_width(&layout), initial_viewer_width);
                finish_resize_drag(&mut layout, side);
            }
        }

        /// The rail left between the panels restores the viewer when it is
        /// dragged back out, as a collapsed panel's rail does: past half the
        /// viewer's minimum width, the viewer opens at its minimum width and
        /// then follows the drag. Dragged on toward the other panel, it
        /// changes nothing.
        #[test]
        fn a_drag_started_on_the_collapsed_viewer_restores_it_back_out() {
            let mut layout = PanelLayout::default();
            begin_resize_drag(&mut layout, ResizeSide::Left);
            update_panel_from_drag(&mut layout, ResizeSide::Left, CONTENT, CONTENT);
            finish_resize_drag(&mut layout, ResizeSide::Left);
            let filled_width = layout.left.width;
            assert!(layout.viewer_collapsed());

            begin_resize_drag(&mut layout, ResizeSide::Left);
            assert_eq!(layout.left.resize_drag.unwrap().start_width, filled_width);
            assert_eq!(
                update_panel_from_drag(&mut layout, ResizeSide::Left, 100.0, CONTENT),
                PanelTransition::None
            );
            clamp_panel_widths_for_content(&mut layout, CONTENT);
            assert!(layout.viewer_collapsed());
            assert_eq!(layout.left.width, filled_width);

            let reopening_drag = -MIN_VIEWER_WIDTH / 2.0;
            assert_eq!(
                update_panel_from_drag(
                    &mut layout,
                    ResizeSide::Left,
                    reopening_drag + 1.0,
                    CONTENT
                ),
                PanelTransition::None
            );
            assert!(layout.viewer_collapsed());
            assert_eq!(
                update_panel_from_drag(&mut layout, ResizeSide::Left, reopening_drag, CONTENT),
                PanelTransition::ViewerRestored
            );
            assert_eq!(viewer_width(&layout), MIN_VIEWER_WIDTH);
            assert_eq!(
                update_panel_from_drag(&mut layout, ResizeSide::Left, -300.0, CONTENT),
                PanelTransition::None
            );
            assert_eq!(viewer_width(&layout), 300.0);
            assert_eq!(layout.right.width, PanelLayout::default().right.width);
        }

        /// Only a viewer between two shown panels collapses, so the viewer
        /// and both side panels are never collapsed together: beside a
        /// collapsed panel it stops at its minimum width, and a panel that
        /// covers it and is dragged back far enough to collapse gives the
        /// viewer its place.
        #[test]
        fn the_viewer_collapses_only_between_two_shown_panels() {
            for side in [ResizeSide::Left, ResizeSide::Right] {
                let mut layout = PanelLayout::default();
                collapse_panel(&mut layout, side.opposite());
                begin_resize_drag(&mut layout, side);

                assert_eq!(
                    update_panel_from_drag(&mut layout, side, CONTENT, CONTENT),
                    PanelTransition::None
                );
                assert!(!layout.viewer_collapsed());
                assert_eq!(viewer_width(&layout), MIN_VIEWER_WIDTH, "{side:?}");
            }

            let mut layout = PanelLayout::default();
            collapse_panel(&mut layout, ResizeSide::Left);
            collapse_panel(&mut layout, ResizeSide::Right);
            begin_resize_drag(&mut layout, ResizeSide::Left);
            assert_eq!(
                update_panel_from_drag(&mut layout, ResizeSide::Left, CONTENT, CONTENT),
                PanelTransition::Restored
            );
            assert!(!layout.viewer_collapsed());
            assert_eq!(viewer_width(&layout), MIN_VIEWER_WIDTH);

            let mut layout = PanelLayout::default();
            begin_resize_drag(&mut layout, ResizeSide::Right);
            assert_eq!(
                update_panel_from_drag(&mut layout, ResizeSide::Right, CONTENT, CONTENT),
                PanelTransition::ViewerCollapsed
            );
            assert_eq!(
                update_panel_from_drag(&mut layout, ResizeSide::Right, -CONTENT, CONTENT),
                PanelTransition::Collapsed
            );
            assert!(layout.is_collapsed(ResizeSide::Right));
            assert!(!layout.viewer_collapsed());
            assert!(!layout.is_collapsed(ResizeSide::Left));
        }

        /// As the window resizes under a collapsed viewer, the panels keep
        /// filling it: the other panel keeps its width while the covering one
        /// keeps its minimum, and the covering one takes the rest. Narrower
        /// than both minimums, the covering one gives way.
        #[test]
        fn clamping_a_collapsed_viewer_keeps_the_panels_filling_the_width() {
            let mut layout = PanelLayout::default();
            let right_width = layout.right.width;
            begin_resize_drag(&mut layout, ResizeSide::Left);
            update_panel_from_drag(&mut layout, ResizeSide::Left, CONTENT, CONTENT);
            finish_resize_drag(&mut layout, ResizeSide::Left);

            for (content_width, expected_right_width) in [
                (2_400.0, right_width),
                (700.0, right_width),
                (520.0, 520.0 - HANDLE_WIDTH * 2.0 - LEFT_MIN_WIDTH),
                (400.0, RIGHT_MIN_WIDTH),
            ] {
                clamp_panel_widths_for_content(&mut layout, content_width);

                assert_eq!(layout.viewer_covered_by, Some(ResizeSide::Left));
                assert_eq!(layout.right.width, expected_right_width, "{content_width}");
                assert_eq!(
                    layout.left_width() + HANDLE_WIDTH * 2.0 + layout.right_width(),
                    content_width
                );
            }
        }

        /// The grips painted between the left and right edges, by x.
        fn grips_between(shapes: &[egui::epaint::ClippedShape], left: f32, right: f32) -> Vec<f32> {
            fn collect(shape: &egui::Shape, grips: &mut Vec<f32>) {
                match shape {
                    egui::Shape::Vec(shapes) => {
                        for shape in shapes {
                            collect(shape, grips);
                        }
                    }
                    egui::Shape::LineSegment { points, .. }
                        if points[0].x == points[1].x
                            && (points[1].y - points[0].y).abs() == RESIZE_GRIP_LENGTH =>
                    {
                        grips.push(points[0].x);
                    }
                    _ => {}
                }
            }

            let mut grips = Vec::new();
            for shape in shapes {
                collect(&shape.shape, &mut grips);
            }
            grips.retain(|x| (left..=right).contains(x));
            grips
        }

        /// A collapsed viewer leaves one rail between the panels, its grip in
        /// the middle, as a collapsed panel's rail has, and the IDs stay
        /// stable as the other rail and the viewer go.
        #[test]
        fn a_collapsed_viewer_leaves_one_centred_grip_between_the_panels() {
            for side in [ResizeSide::Left, ResizeSide::Right] {
                let context = egui::Context::default();
                let error_color = context.style_of(egui::Theme::Dark).visuals.error_fg_color;
                let mut layout = PanelLayout::default();
                clamp_panel_widths_for_content(&mut layout, CONTENT);
                let shown = context.run_ui(test_input(), |ui| {
                    show_test_panel_layout(ui, &mut layout);
                });
                assert_eq!(grips_between(&shown.shapes, 0.0, CONTENT).len(), 2);

                begin_resize_drag(&mut layout, side);
                update_panel_from_drag(&mut layout, side, CONTENT, CONTENT);
                finish_resize_drag(&mut layout, side);
                let collapsed = context.run_ui(test_input(), |ui| {
                    show_test_panel_layout(ui, &mut layout);
                });

                let rail_left = layout.left_width();
                assert_eq!(
                    grips_between(&collapsed.shapes, 0.0, CONTENT),
                    [rail_left + HANDLE_WIDTH],
                    "{side:?}"
                );
                assert!(
                    !contains_outline_color(&collapsed.shapes, error_color),
                    "{side:?} covering the viewer painted an egui error outline"
                );
            }
        }

        #[test]
        fn collapsing_either_panel_does_not_paint_an_egui_error_outline() {
            for side in [ResizeSide::Left, ResizeSide::Right] {
                let context = egui::Context::default();
                let error_color = context.style_of(egui::Theme::Dark).visuals.error_fg_color;
                let mut layout = PanelLayout::default();

                let _ = context.run_ui(test_input(), |ui| {
                    show_test_panel_layout(ui, &mut layout);
                });

                collapse_panel(&mut layout, side);
                let output = context.run_ui(test_input(), |ui| {
                    show_test_panel_layout(ui, &mut layout);
                });

                assert!(
                    !contains_outline_color(&output.shapes, error_color),
                    "{side:?} collapse painted an egui error outline"
                );
            }
        }
    }
}
