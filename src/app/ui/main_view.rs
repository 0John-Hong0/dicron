//! Composition of the application's major visible regions.

use eframe::egui;

use super::three_d::ThreeDControlAction;
use super::toolbar::ToolbarAction;
use super::{metadata_panel, status_bar as status, three_d, toolbar, viewer};
use crate::app::DicronApp;
use crate::app::export::ExportContent;
use crate::app::state::{ResizeSide, ViewerTool};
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
    app.advance_export(ui.ctx());
    app.receive_video_frames(ui.ctx());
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
                app.can_export_view(),
                app.can_export_image(),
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
                } else {
                    if let Some(action) = viewer::show_controls(app, ui) {
                        app.handle_viewer_control_action(ui.ctx(), action);
                    }

                    // The tools act on the 2D image only, so the 3D control row
                    // replaces them along with the 2D controls.
                    if app.settings.show_viewer_tools {
                        ui.add(egui::Separator::default().spacing(theme::SPACE_XXS));
                        viewer::show_tools(app, ui);
                    }
                }
            }

            let image_phase = app
                .frame_load
                .progress()
                .or_else(|| app.video_loading_phase());
            let _ = status::show_loading_status(ui, app.scan.progress(), image_phase);
            // In 3D, 2D and Escape already leave a preparation behind.
            if status::show_volume_build_status(ui, app.three_d.job.progress(), !in_three_d) {
                app.cancel_volume_build();
            }

            if status::show_notice_status(ui, app.export.notice()) {
                app.export.dismiss_notice();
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
        app.export.view_rect = egui::Rect::NOTHING;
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
    use crate::app::export::ExportTarget;
    use crate::app::export::tests::{colours, load_test_image};
    use crate::app::frame_loading::FrameLoadPhase;
    use crate::app::state::ViewportTransform;
    use crate::dicom::render_frame;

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

    /// Every text a frame painted, with where it was painted.
    fn painted_texts(output: &egui::FullOutput) -> Vec<(String, egui::Rect)> {
        fn collect(shape: &egui::Shape, texts: &mut Vec<(String, egui::Rect)>) {
            match shape {
                egui::Shape::Text(text) => texts.push((
                    text.galley.text().to_owned(),
                    egui::Rect::from_min_size(text.pos, text.galley.size()),
                )),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, texts)),
                _ => {}
            }
        }

        let mut texts = Vec::new();
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut texts);
        }
        texts
    }

    fn painted_text_center(output: &egui::FullOutput, wanted: &str) -> Option<egui::Pos2> {
        painted_texts(output)
            .into_iter()
            .find(|(text, _)| text == wanted)
            .map(|(_, rect)| rect.center())
    }

    fn screenshot_requests(output: &egui::FullOutput) -> Vec<egui::UserData> {
        output.viewport_output[&egui::ViewportId::ROOT]
            .commands
            .iter()
            .filter_map(|command| match command {
                egui::ViewportCommand::Screenshot(user_data) => Some(user_data.clone()),
                _ => None,
            })
            .collect()
    }

    /// The events of a primary click at `point`, for two frames.
    fn press_and_release(point: egui::Pos2) -> [Vec<egui::Event>; 2] {
        let button = |pressed| egui::Event::PointerButton {
            pos: point,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        [
            vec![egui::Event::PointerMoved(point), button(true)],
            vec![button(false)],
        ]
    }

    /// Choosing Copy view captures a later frame than the one that painted
    /// the open menu, and copies the viewer's part of that capture.
    #[test]
    fn copying_the_view_captures_a_frame_without_the_menu() {
        const PIXELS_PER_POINT: f32 = 1.5;
        let screen_size = egui::vec2(1_200.0, 700.0);
        let context = egui::Context::default();
        context.set_pixels_per_point(PIXELS_PER_POINT);
        let mut app = DicronApp::default();
        // No release check goes to the network from a test.
        app.about_dialog.startup_check_pending = false;
        app.loaded_image = Some(crate::app::ui::ViewerImage::upload(
            &context,
            "export-flow",
            crate::dicom::DisplayPixels {
                width: 2,
                height: 2,
                rgba: vec![255; 16],
            },
        ));
        let mut frame = |events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, screen_size)),
                events,
                ..Default::default()
            };
            let output = context.run_ui(input, |ui| {
                show(&mut app, ui, &mut eframe::Frame::_new_kittest());
            });
            (
                output,
                app.export.view_rect,
                app.export.notice().map(str::to_owned),
            )
        };
        let (output, ..) = frame(Vec::new());
        let open_folder = painted_text_center(&output, "Open Folder").unwrap();
        let export = painted_text_center(&output, "Export").unwrap();
        assert!(open_folder.x < export.x && open_folder.y == export.y);

        let [press, release] = press_and_release(export);
        let _ = frame(press);
        let _ = frame(release);
        let (output, ..) = frame(Vec::new());
        let copy_view = painted_text_center(&output, "Copy view").expect("the menu opened");

        let [press, release] = press_and_release(copy_view);
        let _ = frame(press);
        let (click_frame, ..) = frame(release);
        assert!(
            screenshot_requests(&click_frame).is_empty(),
            "the frame that chose Copy view painted the menu"
        );

        let (request_frame, ..) = frame(Vec::new());
        let requests = screenshot_requests(&request_frame);
        assert_eq!(requests.len(), 1);
        assert_eq!(painted_text_center(&request_frame, "Copy view"), None);

        // eframe captures the frame after the one that asked.
        let (captured_frame, view_rect, _) = frame(Vec::new());
        assert_eq!(painted_text_center(&captured_frame, "Copy view"), None);
        assert!(screenshot_requests(&captured_frame).is_empty());

        // A screenshot whose pixels name their own column and row.
        let screenshot_size = [
            (screen_size.x * PIXELS_PER_POINT) as usize,
            (screen_size.y * PIXELS_PER_POINT) as usize,
        ];
        let pixels = (0..screenshot_size[1])
            .flat_map(|row| (0..screenshot_size[0]).map(move |column| (column, row)))
            .map(|(column, row)| {
                egui::Color32::from_rgb((column % 256) as u8, (row % 256) as u8, 255)
            })
            .collect();
        let screenshot = std::sync::Arc::new(egui::ColorImage::new(screenshot_size, pixels));
        let (answered_frame, _, notice) = frame(vec![egui::Event::Screenshot {
            viewport_id: egui::ViewportId::ROOT,
            user_data: requests[0].clone(),
            image: screenshot,
        }]);

        let copied = copied_images(&answered_frame);
        let pixel_min = (view_rect.min.to_vec2() * PIXELS_PER_POINT).round();
        let pixel_size = (view_rect.max.to_vec2() * PIXELS_PER_POINT).round() - pixel_min;
        assert_eq!(copied.len(), 1);
        assert_eq!(
            copied[0].size,
            [pixel_size.x as usize, pixel_size.y as usize]
        );
        assert_eq!(
            (copied[0].pixels[0].r(), copied[0].pixels[0].g()),
            (
                (pixel_min.x as usize % 256) as u8,
                (pixel_min.y as usize % 256) as u8
            )
        );
        let expected_notice = format!(
            "Copied the view to the clipboard ({} × {} px).",
            pixel_size.x, pixel_size.y
        );
        assert_eq!(notice.as_deref(), Some(expected_notice.as_str()));
        assert!(painted_text_center(&answered_frame, &expected_notice).is_some());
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

    /// One frame of the whole window at `time`, in seconds.
    fn window_frame(
        context: &egui::Context,
        app: &mut DicronApp,
        events: Vec<egui::Event>,
        time: f64,
    ) -> egui::FullOutput {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1_200.0, 700.0),
            )),
            events,
            time: Some(time),
            ..Default::default()
        };
        context.run_ui(input, |ui| {
            show(app, ui, &mut eframe::Frame::_new_kittest());
        })
    }

    /// An app showing the export test image, which it returns decoded on its
    /// own.
    fn app_showing_the_test_image(
        context: &egui::Context,
        pixel_spacing: Option<&str>,
    ) -> (DicronApp, crate::dicom::DecodedFrame) {
        let mut app = DicronApp::default();
        // No release check goes to the network from a test.
        app.about_dialog.startup_check_pending = false;
        let frame = load_test_image(context, &mut app, pixel_spacing);
        (app, frame)
    }

    /// Open Export and click `label`, starting at `time` and spending half a
    /// second; returns the frame of the click.
    fn choose_export_item(
        context: &egui::Context,
        app: &mut DicronApp,
        label: &str,
        time: f64,
    ) -> egui::FullOutput {
        let output = window_frame(context, app, Vec::new(), time);
        let export = painted_text_center(&output, "Export").unwrap();
        let [press, release] = press_and_release(export);
        let _ = window_frame(context, app, press, time + 0.1);
        let _ = window_frame(context, app, release, time + 0.2);
        let output = window_frame(context, app, Vec::new(), time + 0.3);
        let item = painted_text_center(&output, label).expect("the menu opened");
        let [press, release] = press_and_release(item);
        let _ = window_frame(context, app, press, time + 0.4);
        window_frame(context, app, release, time + 0.5)
    }

    fn painted_text_rect(output: &egui::FullOutput, wanted: &str) -> Option<egui::Rect> {
        painted_texts(output)
            .into_iter()
            .find(|(text, _)| text == wanted)
            .map(|(_, rect)| rect)
    }

    /// Copy image renders the frame on the frame that chose it, with no
    /// screenshot. Its confirmation names its size and stays four seconds,
    /// unless dismissed sooner.
    #[test]
    fn copying_the_image_confirms_its_size_until_dismissed_or_expired() {
        let context = egui::Context::default();
        let (mut app, frame) = app_showing_the_test_image(&context, None);
        app.viewport_transform.zoom = 2.0;
        let notice = "Copied the image to the clipboard (3 × 2 px).";

        // Chosen at 1.5 s.
        let chosen = choose_export_item(&context, &mut app, "Copy image", 1.0);

        assert!(screenshot_requests(&chosen).is_empty());
        let copied = copied_images(&chosen);
        assert_eq!(copied.len(), 1);
        assert_eq!(copied[0].size, [3, 2]);
        assert_eq!(
            copied[0].pixels,
            colours(&render_frame(&frame, None).unwrap())
        );
        assert!(painted_text_rect(&chosen, notice).is_some());
        let before_expiry = window_frame(&context, &mut app, Vec::new(), 5.4);
        assert!(painted_text_rect(&before_expiry, notice).is_some());
        let expired = window_frame(&context, &mut app, Vec::new(), 5.5);
        assert_eq!(painted_text_rect(&expired, notice), None);

        // Chosen at 10.5 s, dismissed at once with the button left of it.
        let chosen = choose_export_item(&context, &mut app, "Copy image", 10.0);
        let notice_rect = painted_text_rect(&chosen, notice).expect("a new confirmation");
        let gap = context.global_style().spacing.item_spacing.x;
        let dismiss = egui::pos2(notice_rect.left() - gap - 3.0, notice_rect.center().y);
        let [press, release] = press_and_release(dismiss);
        let _ = window_frame(&context, &mut app, press, 10.6);
        let _ = window_frame(&context, &mut app, release, 10.7);
        let dismissed = window_frame(&context, &mut app, Vec::new(), 10.8);
        assert_eq!(painted_text_rect(&dismissed, notice), None);
        assert_eq!(app.export.notice(), None);
    }

    /// The image the viewer paints, as the mesh that maps its texture.
    fn image_mesh(
        output: &egui::FullOutput,
        texture_id: egui::TextureId,
    ) -> Option<std::sync::Arc<egui::Mesh>> {
        fn find(
            shape: &egui::Shape,
            texture_id: egui::TextureId,
        ) -> Option<std::sync::Arc<egui::Mesh>> {
            match shape {
                egui::Shape::Mesh(mesh) if mesh.texture_id == texture_id => Some(mesh.clone()),
                egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| find(shape, texture_id)),
                _ => None,
            }
        }

        output
            .shapes
            .iter()
            .find_map(|clipped| find(&clipped.shape, texture_id))
    }

    /// For every flip and quarter turn, each corner of the copied image holds
    /// the source pixel the viewer paints at that corner of the screen, and
    /// the copy has the proportions the viewer gives the image, also when
    /// its pixels are not square.
    #[test]
    fn the_copied_image_has_the_corners_and_proportions_the_viewer_paints() {
        let context = egui::Context::default();

        for pixel_spacing in [None, Some("1\\0.5")] {
            let (mut app, frame) = app_showing_the_test_image(&context, pixel_spacing);
            let source = colours(&render_frame(&frame, None).unwrap());
            let texture_id = app.loaded_image.as_ref().unwrap().texture.id();

            for (flip_horizontal, flip_vertical, rotation_quarters) in [false, true]
                .into_iter()
                .flat_map(|horizontal| [false, true].map(|vertical| (horizontal, vertical)))
                .flat_map(|(horizontal, vertical)| {
                    (0..4).map(move |quarters| (horizontal, vertical, quarters))
                })
            {
                let transform = ViewportTransform {
                    zoom: 1.7,
                    pan: egui::vec2(30.0, -20.0),
                    flip_horizontal,
                    flip_vertical,
                    rotation_quarters,
                };
                let case = format!("{pixel_spacing:?}, {transform:?}");
                app.viewport_transform = transform;
                let painted = window_frame(&context, &mut app, Vec::new(), 1.0);
                let mesh = image_mesh(&painted, texture_id).expect("the viewer paints the image");
                let copied = copied_images(&context.run_ui(egui::RawInput::default(), |ui| {
                    app.export_image(ui.ctx(), ExportTarget::Clipboard);
                }))
                .remove(0);

                let painted_rect = egui::Rect::from_points(
                    &mesh
                        .vertices
                        .iter()
                        .map(|vertex| vertex.pos)
                        .collect::<Vec<_>>(),
                );
                let [width, height] = copied.size;
                let copied_aspect = width as f32 / height as f32;
                assert!(
                    (copied_aspect / painted_rect.aspect_ratio() - 1.0).abs() < 0.01,
                    "{case}: {:?} against {painted_rect:?}",
                    copied.size
                );
                for vertex in &mesh.vertices {
                    let x = if vertex.pos.x > painted_rect.center().x {
                        width - 1
                    } else {
                        0
                    };
                    let y = if vertex.pos.y > painted_rect.center().y {
                        height - 1
                    } else {
                        0
                    };
                    let column = if vertex.uv.x > 0.5 { 2 } else { 0 };
                    let row = if vertex.uv.y > 0.5 { 1 } else { 0 };
                    assert_eq!(
                        copied.pixels[y * width + x],
                        source[row * 3 + column],
                        "{case}: corner ({x}, {y})"
                    );
                }
            }
        }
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

#[cfg(test)]
mod viewer_tools_tests {
    use std::path::PathBuf;

    use super::*;
    use crate::app::frame_cache::DecodedCacheEntry;
    use crate::app::state::{ThreeDMode, ViewMode, ViewportTransform, WindowLevel};
    use crate::app::ui::overlay::VIEWER_ZOOM_DRAG_SENSITIVITY;
    use crate::dicom::{DicomMetadata, DicomOverlayMetadata, monochrome_test_frame};
    use crate::settings::AppSettings;

    const TOOL_LABELS: [&str; 5] = ["W/L", "Pan", "Zoom", "Length", "Angle"];

    /// The whole window, one frame, the way eframe shows the app.
    fn show_window(
        context: &egui::Context,
        app: &mut DicronApp,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1_600.0, 900.0),
            )),
            events,
            ..Default::default()
        };
        context.run_ui(input, |ui| {
            show(app, ui, &mut eframe::Frame::_new_kittest());
        })
    }

    /// The app showing a 1 x 2 frame whose values span 0 to 61,440, so a
    /// window/level drag moves 15 value units per point. `settings` replaces
    /// the user's, and no update check starts.
    fn app_showing_image(context: &egui::Context, settings: AppSettings) -> DicronApp {
        let path = PathBuf::from("viewer-tools.dcm");
        let mut app = DicronApp {
            settings,
            ..Default::default()
        };
        app.about_dialog.startup_check_pending = false;
        app.decoded_cache.insert(DecodedCacheEntry {
            path: path.clone(),
            frame_index: 0,
            frame: Ok(monochrome_test_frame(1, 2, &[0, 61_440])),
            metadata: DicomMetadata {
                curated_items: Vec::new(),
                all_items: Vec::new(),
                overlay: Default::default(),
            },
        });
        assert!(app.load_dicom_path(context, path, 0, None));
        // Lays the toolbar out at its final height.
        show_window(context, &mut app, Vec::new());
        show_window(context, &mut app, Vec::new());
        app
    }

    /// Every text the frame painted, with where it was painted.
    fn painted_texts(output: &egui::FullOutput) -> Vec<(String, egui::Rect)> {
        fn collect(shape: &egui::Shape, texts: &mut Vec<(String, egui::Rect)>) {
            match shape {
                egui::Shape::Text(text) => {
                    texts.push((
                        text.galley.text().to_owned(),
                        text.galley.rect.translate(text.pos.to_vec2()),
                    ));
                }
                egui::Shape::Vec(shapes) => {
                    for shape in shapes {
                        collect(shape, texts);
                    }
                }
                _ => {}
            }
        }

        let mut texts = Vec::new();
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut texts);
        }
        texts
    }

    /// Where each text equal to `label` was painted, top to bottom.
    fn text_rects(output: &egui::FullOutput, label: &str) -> Vec<egui::Rect> {
        let mut rects: Vec<_> = painted_texts(output)
            .into_iter()
            .filter(|(text, _)| text == label)
            .map(|(_, rect)| rect)
            .collect();
        rects.sort_by(|a, b| a.top().total_cmp(&b.top()));
        rects
    }

    fn text_rect(output: &egui::FullOutput, label: &str) -> egui::Rect {
        let rects = text_rects(output, label);
        assert_eq!(rects.len(), 1, "{label}: {rects:?}");
        rects[0]
    }

    /// Where the image on screen was painted.
    fn image_rect(output: &egui::FullOutput, app: &DicronApp) -> egui::Rect {
        let texture = app.loaded_image.as_ref().unwrap().texture.id();
        output
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                egui::Shape::Mesh(mesh) if mesh.texture_id == texture => Some(mesh.calc_bounds()),
                _ => None,
            })
            .expect("the image is painted")
    }

    fn pointer_button(pos: egui::Pos2, button: egui::PointerButton, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn click(context: &egui::Context, app: &mut DicronApp, pos: egui::Pos2) {
        let press = pointer_button(pos, egui::PointerButton::Primary, true);
        show_window(context, app, vec![egui::Event::PointerMoved(pos), press]);
        let release = pointer_button(pos, egui::PointerButton::Primary, false);
        show_window(context, app, vec![release]);
    }

    /// Clicks the tools row's button labelled `label`.
    fn click_tool(context: &egui::Context, app: &mut DicronApp, label: &str) {
        let output = show_window(context, app, Vec::new());
        click(context, app, text_rect(&output, label).center());
    }

    /// Clicks the `Tools` toggle at the end of the viewer controls row.
    fn click_tools_toggle(context: &egui::Context, app: &mut DicronApp) {
        let output = show_window(context, app, Vec::new());
        let reset_display = text_rect(&output, "Reset Display");
        let toggle = text_rects(&output, "Tools")
            .into_iter()
            .find(|rect| (rect.center().y - reset_display.center().y).abs() < 1.0)
            .expect("the Tools toggle sits in the controls row");
        click(context, app, toggle.center());
    }

    /// Drags across the image with `button` from `offset` off its centre by
    /// `motion` points.
    fn drag_image(
        context: &egui::Context,
        app: &mut DicronApp,
        button: egui::PointerButton,
        offset: egui::Vec2,
        motion: egui::Vec2,
    ) {
        let output = show_window(context, app, Vec::new());
        let start = image_rect(&output, app).center() + offset;
        let press = pointer_button(start, button, true);
        show_window(context, app, vec![egui::Event::PointerMoved(start), press]);
        show_window(
            context,
            app,
            vec![egui::Event::PointerMoved(start + motion)],
        );
        let release = pointer_button(start + motion, button, false);
        show_window(context, app, vec![release]);
    }

    fn assert_rows_are_level(rects: &[egui::Rect]) {
        for rect in rects {
            assert!(
                (rect.center().y - rects[0].center().y).abs() < 1.0,
                "{rects:?}"
            );
        }
    }

    /// The tools row is the next row under the viewer controls, above the
    /// image, and lists its label then W/L, Pan, Zoom, Length and Angle from
    /// the left edge the controls row starts at.
    #[test]
    fn the_tools_row_sits_under_the_viewer_controls() {
        let context = egui::Context::default();
        let mut app = app_showing_image(&context, AppSettings::default());
        let output = show_window(&context, &mut app, Vec::new());

        let controls =
            ["3D", "Reset Display", "Rotate 90°", "Loop"].map(|label| text_rect(&output, label));
        let tools_labels = text_rects(&output, "Tools");
        assert_eq!(tools_labels.len(), 2, "the toggle and the row label");
        let row = [tools_labels[1]]
            .into_iter()
            .chain(TOOL_LABELS.map(|label| text_rect(&output, label)))
            .collect::<Vec<_>>();

        assert_rows_are_level(&controls);
        assert_rows_are_level(&[controls[0], tools_labels[0]]);
        assert_rows_are_level(&row);
        assert!(
            row.windows(2).all(|pair| pair[0].right() < pair[1].left()),
            "{row:?}"
        );
        assert!(
            (row[0].left() - controls[0].left()).abs() <= theme::SPACE_XS + 1.0,
            "{row:?} {controls:?}"
        );

        let controls_bottom = controls
            .iter()
            .map(|rect| rect.bottom())
            .fold(f32::MIN, f32::max);
        let row_top = row.iter().map(|rect| rect.top()).fold(f32::MAX, f32::min);
        assert!(controls_bottom < row_top, "{controls:?} {row:?}");
        assert!(row[0].bottom() < image_rect(&output, &app).top());
        let between = painted_texts(&output)
            .into_iter()
            .filter(|(_, rect)| rect.center().y > controls_bottom && rect.center().y < row_top)
            .collect::<Vec<_>>();
        assert!(between.is_empty(), "{between:?}");
    }

    /// W/L is selected at start, and a left-drag follows the tool clicked in
    /// the row: Pan moves the image by the drag, Zoom zooms as a right-drag
    /// does around the same point, and W/L moves the window by the drag step
    /// of the frame's range, 15 units per point here.
    #[test]
    fn a_left_drag_on_the_image_follows_the_selected_tool() {
        let context = egui::Context::default();
        let mut app = app_showing_image(&context, AppSettings::default());
        assert_eq!(app.viewer_tool, ViewerTool::WindowLevel);
        let window = app.window_level.current();
        let offset = egui::vec2(40.0, -30.0);

        click_tool(&context, &mut app, "Pan");
        drag_image(
            &context,
            &mut app,
            egui::PointerButton::Primary,
            offset,
            egui::vec2(30.0, 20.0),
        );
        assert_eq!(app.viewer_tool, ViewerTool::Pan);
        assert_eq!(
            app.viewport_transform,
            ViewportTransform {
                pan: egui::vec2(30.0, 20.0),
                ..Default::default()
            }
        );
        assert_eq!(app.window_level.current(), window);

        // From 1x zoom to 2x.
        let zoom_motion = egui::vec2(0.0, std::f32::consts::LN_2 / VIEWER_ZOOM_DRAG_SENSITIVITY);
        let mut right_dragged = app_showing_image(&context, AppSettings::default());
        drag_image(
            &context,
            &mut right_dragged,
            egui::PointerButton::Secondary,
            offset,
            zoom_motion,
        );
        assert!((right_dragged.viewport_transform.zoom - 2.0).abs() < 0.001);

        app.viewport_transform = ViewportTransform::default();
        click_tool(&context, &mut app, "Zoom");
        drag_image(
            &context,
            &mut app,
            egui::PointerButton::Primary,
            offset,
            zoom_motion,
        );
        assert_eq!(app.viewer_tool, ViewerTool::Zoom);
        assert_eq!(app.viewport_transform, right_dragged.viewport_transform);
        assert_eq!(app.window_level.current(), window);

        let transform = app.viewport_transform;
        click_tool(&context, &mut app, "W/L");
        drag_image(
            &context,
            &mut app,
            egui::PointerButton::Primary,
            offset,
            egui::vec2(10.0, 4.0),
        );
        assert_eq!(app.viewer_tool, ViewerTool::WindowLevel);
        assert_eq!(app.viewport_transform, transform);
        assert_eq!(
            app.window_level.current(),
            WindowLevel {
                center: window.center + 4.0 * 15.0,
                width: window.width + 10.0 * 15.0,
            }
        );
    }

    /// The Tools toggle removes the row and returns left-drag to W/L. The
    /// choice is saved, here to a test file, and a start reading that file
    /// leaves the row hidden until the toggle shows it again.
    #[test]
    fn hiding_the_tools_row_resets_left_drag_and_is_saved() {
        let settings_path = std::env::temp_dir().join(format!(
            "dicron-viewer-tools-settings-{}.txt",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&settings_path);
        let context = egui::Context::default();
        let mut app = app_showing_image(&context, AppSettings::stored_at(settings_path.clone()));

        click_tool(&context, &mut app, "Pan");
        assert_eq!(app.viewer_tool, ViewerTool::Pan);
        click_tools_toggle(&context, &mut app);

        let output = show_window(&context, &mut app, Vec::new());
        assert_eq!(app.viewer_tool, ViewerTool::WindowLevel);
        assert_eq!(text_rects(&output, "Tools").len(), 1, "only the toggle");
        for label in TOOL_LABELS {
            assert!(
                text_rects(&output, label).is_empty(),
                "{label} is still shown"
            );
        }
        let window = app.window_level.current();
        drag_image(
            &context,
            &mut app,
            egui::PointerButton::Primary,
            egui::Vec2::ZERO,
            egui::vec2(10.0, 4.0),
        );
        assert_eq!(app.viewport_transform, ViewportTransform::default());
        assert_eq!(
            app.window_level.current(),
            WindowLevel {
                center: window.center + 4.0 * 15.0,
                width: window.width + 10.0 * 15.0,
            }
        );

        let mut restarted =
            app_showing_image(&context, AppSettings::stored_at(settings_path.clone()));
        assert!(!restarted.settings.show_viewer_tools);
        let output = show_window(&context, &mut restarted, Vec::new());
        assert!(text_rects(&output, "Pan").is_empty());

        click_tools_toggle(&context, &mut restarted);
        let output = show_window(&context, &mut restarted, Vec::new());
        for label in TOOL_LABELS {
            text_rect(&output, label);
        }
        assert!(AppSettings::stored_at(settings_path.clone()).show_viewer_tools);

        std::fs::remove_file(settings_path).unwrap();
    }

    /// With no image on screen the tool buttons are shown but cannot be
    /// chosen.
    #[test]
    fn the_tool_buttons_are_disabled_without_an_image() {
        let context = egui::Context::default();
        let mut app = DicronApp {
            settings: AppSettings::default(),
            selected_dicom_path: Some(PathBuf::from("not-loaded.dcm")),
            ..Default::default()
        };
        app.about_dialog.startup_check_pending = false;
        show_window(&context, &mut app, Vec::new());

        for label in ["Pan", "Zoom", "Length", "Angle"] {
            click_tool(&context, &mut app, label);
            assert_eq!(app.viewer_tool, ViewerTool::WindowLevel, "{label}");
        }
    }

    /// 3D views replace the 2D control row, and the tools row with it.
    #[test]
    fn the_tools_row_is_not_shown_in_3d() {
        let context = egui::Context::default();
        let mut app = app_showing_image(&context, AppSettings::default());
        app.three_d.view_mode = ViewMode::ThreeD(ThreeDMode::Mpr);

        let output = show_window(&context, &mut app, Vec::new());

        text_rect(&output, "2D");
        for label in ["Tools", "Clear measurements"]
            .into_iter()
            .chain(TOOL_LABELS)
        {
            assert!(text_rects(&output, label).is_empty(), "{label} is shown");
        }
    }

    /// The app showing the first of two 40 x 40 slices, of 0.5 mm square
    /// pixels, of a series held in memory. No update check starts.
    fn app_showing_series(context: &egui::Context) -> DicronApp {
        let mut app = DicronApp {
            settings: AppSettings::default(),
            ..Default::default()
        };
        app.about_dialog.startup_check_pending = false;
        show_series(context, &mut app);
        app
    }

    /// Indexes the series held in memory and shows its first slice.
    fn show_series(context: &egui::Context, app: &mut DicronApp) {
        app.index_in_memory_series(1);
        for slice_index in 0..2 {
            app.decoded_cache.insert(DecodedCacheEntry {
                path: PathBuf::from(format!("in-memory-0-{slice_index}.dcm")),
                frame_index: 0,
                frame: Ok(monochrome_test_frame(40, 40, &[0, 4_000])),
                metadata: DicomMetadata {
                    curated_items: Vec::new(),
                    all_items: Vec::new(),
                    overlay: DicomOverlayMetadata {
                        pixel_spacing_mm: Some([0.5, 0.5]),
                        ..Default::default()
                    },
                },
            });
        }
        assert!(app.load_slice_by_indices(context, 0, 0, 0, 0));
        show_window(context, app, Vec::new());
        show_window(context, app, Vec::new());
    }

    fn press_key(context: &egui::Context, app: &mut DicronApp, key: egui::Key) {
        let press = egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        show_window(context, app, vec![press]);
    }

    /// Every shape the frame painted, outside any group.
    fn painted_shapes(output: &egui::FullOutput) -> Vec<egui::Shape> {
        fn flatten(shape: &egui::Shape, shapes: &mut Vec<egui::Shape>) {
            match shape {
                egui::Shape::Vec(nested) => {
                    for shape in nested {
                        flatten(shape, shapes);
                    }
                }
                shape => shapes.push(shape.clone()),
            }
        }

        let mut shapes = Vec::new();
        for clipped in &output.shapes {
            flatten(&clipped.shape, &mut shapes);
        }
        shapes
    }

    /// The opacity of the text `label` where it was painted. Button labels
    /// take their colour from the text shape.
    fn text_alpha(output: &egui::FullOutput, label: &str) -> u8 {
        painted_shapes(output)
            .iter()
            .find_map(|shape| match shape {
                egui::Shape::Text(text) if text.galley.text() == label => {
                    Some(text.fallback_color.a())
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("{label} is painted"))
    }

    /// Whether the tools row's Clear measurements button is enabled: a
    /// disabled button's label fades next to the enabled Pan button's.
    fn clear_enabled(output: &egui::FullOutput) -> bool {
        text_alpha(output, "Clear measurements") == text_alpha(output, "Pan")
    }

    /// The measurement labels painted, each once and in text order: a number
    /// with one decimal, then mm, px or the degree sign.
    fn measurement_labels(output: &egui::FullOutput) -> Vec<String> {
        let mut labels: Vec<_> = painted_texts(output)
            .into_iter()
            .map(|(text, _)| text)
            .filter(|text| {
                [" mm", " px", "°"].iter().any(|unit| {
                    text.strip_suffix(unit)
                        .and_then(|number| number.split_once('.'))
                        .is_some_and(|(whole, tenths)| {
                            whole.parse::<u32>().is_ok()
                                && tenths.len() == 1
                                && tenths.parse::<u8>().is_ok()
                        })
                })
            })
            .collect();
        labels.sort();
        labels.dedup();
        labels
    }

    /// Chooses Length and drags `motion` points from the centre of the image.
    fn measure_length(context: &egui::Context, app: &mut DicronApp, motion: egui::Vec2) {
        click_tool(context, app, "Length");
        drag_image(
            context,
            app,
            egui::PointerButton::Primary,
            egui::Vec2::ZERO,
            motion,
        );
    }

    /// After Angle comes a separator, then Clear measurements, which can be
    /// clicked only while the image shown has measurements.
    #[test]
    fn clear_measurements_follows_the_measuring_tools_after_a_separator() {
        let context = egui::Context::default();
        let mut app = app_showing_series(&context);
        let output = show_window(&context, &mut app, Vec::new());

        let row = ["Angle", "Clear measurements"].map(|label| text_rect(&output, label));
        assert_rows_are_level(&row);
        let [angle, clear] = row;
        assert!(angle.right() < clear.left(), "{row:?}");
        let separators = painted_shapes(&output)
            .into_iter()
            .filter(|shape| match shape {
                egui::Shape::LineSegment {
                    points: [top, bottom],
                    ..
                } => {
                    top.x == bottom.x
                        && angle.right() < top.x
                        && top.x < clear.left()
                        && top.y.min(bottom.y) < clear.center().y
                        && clear.center().y < top.y.max(bottom.y)
                }
                _ => false,
            })
            .count();
        assert_eq!(separators, 1);
        assert!(!clear_enabled(&output));

        measure_length(&context, &mut app, egui::vec2(100.0, 0.0));
        let output = show_window(&context, &mut app, Vec::new());
        assert_eq!(measurement_labels(&output).len(), 1);
        assert!(clear_enabled(&output));
    }

    /// Each slice shows only the measurements drawn on it, and shows them
    /// again when the viewer comes back to it.
    #[test]
    fn each_slice_keeps_its_own_measurements() {
        let context = egui::Context::default();
        let mut app = app_showing_series(&context);

        measure_length(&context, &mut app, egui::vec2(100.0, 0.0));
        let first = measurement_labels(&show_window(&context, &mut app, Vec::new()));
        assert_eq!(first.len(), 1, "{first:?}");

        press_key(&context, &mut app, egui::Key::ArrowDown);
        let output = show_window(&context, &mut app, Vec::new());
        assert!(!text_rects(&output, "Images: 2/2").is_empty());
        assert!(measurement_labels(&output).is_empty());

        drag_image(
            &context,
            &mut app,
            egui::PointerButton::Primary,
            egui::Vec2::ZERO,
            egui::vec2(0.0, 150.0),
        );
        let second = measurement_labels(&show_window(&context, &mut app, Vec::new()));
        assert_eq!(second.len(), 1, "{second:?}");
        assert_ne!(second, first);

        press_key(&context, &mut app, egui::Key::ArrowUp);
        let output = show_window(&context, &mut app, Vec::new());
        assert!(!text_rects(&output, "Images: 1/2").is_empty());
        assert_eq!(measurement_labels(&output), first);

        press_key(&context, &mut app, egui::Key::ArrowDown);
        let output = show_window(&context, &mut app, Vec::new());
        assert_eq!(measurement_labels(&output), second);
    }

    /// Clear measurements removes the measurements of the slice shown and
    /// keeps the other slice's.
    #[test]
    fn clear_measurements_removes_only_the_shown_images_measurements() {
        let context = egui::Context::default();
        let mut app = app_showing_series(&context);
        measure_length(&context, &mut app, egui::vec2(100.0, 0.0));
        let first = measurement_labels(&show_window(&context, &mut app, Vec::new()));
        press_key(&context, &mut app, egui::Key::ArrowDown);
        measure_length(&context, &mut app, egui::vec2(0.0, 150.0));
        measure_length(&context, &mut app, egui::vec2(-120.0, 0.0));
        assert_eq!(
            measurement_labels(&show_window(&context, &mut app, Vec::new())).len(),
            2
        );

        click_tool(&context, &mut app, "Clear measurements");

        let output = show_window(&context, &mut app, Vec::new());
        assert!(measurement_labels(&output).is_empty());
        assert!(!clear_enabled(&output));
        press_key(&context, &mut app, egui::Key::ArrowUp);
        let output = show_window(&context, &mut app, Vec::new());
        assert_eq!(measurement_labels(&output), first);
        assert!(clear_enabled(&output));
    }

    /// An angle with fewer than three points is dropped when another tool is
    /// chosen or another slice is shown, so the next click with Angle starts
    /// a new one.
    #[test]
    fn leaving_the_tool_or_the_slice_drops_an_unfinished_angle() {
        type Leave = fn(&egui::Context, &mut DicronApp);
        let change_tool: Leave = |context, app| {
            click_tool(context, app, "Pan");
            click_tool(context, app, "Angle");
        };
        let change_slice: Leave = |context, app| press_key(context, app, egui::Key::ArrowDown);

        for (leave, description) in [(change_tool, "tool"), (change_slice, "slice")] {
            let context = egui::Context::default();
            let mut app = app_showing_series(&context);
            click_tool(&context, &mut app, "Angle");
            let output = show_window(&context, &mut app, Vec::new());
            let vertex = image_rect(&output, &app).center();
            let above = vertex + egui::vec2(0.0, -100.0);

            click(&context, &mut app, vertex + egui::vec2(-100.0, 0.0));
            click(&context, &mut app, vertex);
            let output = show_window(&context, &mut app, vec![egui::Event::PointerMoved(above)]);
            assert_eq!(measurement_labels(&output), ["90.0°"], "{description}");

            leave(&context, &mut app);
            click(&context, &mut app, above);

            let output = show_window(
                &context,
                &mut app,
                vec![egui::Event::PointerMoved(vertex + egui::vec2(100.0, 0.0))],
            );
            assert!(measurement_labels(&output).is_empty(), "{description}");
            assert!(clear_enabled(&output), "{description}");
        }
    }

    /// Hiding the tools row leaves the measurements on the image, and a
    /// left-drag changes the window again instead of measuring.
    #[test]
    fn hiding_the_tools_row_keeps_the_measurements_shown() {
        let context = egui::Context::default();
        let mut app = app_showing_series(&context);
        measure_length(&context, &mut app, egui::vec2(100.0, 0.0));
        let labels = measurement_labels(&show_window(&context, &mut app, Vec::new()));
        let window = app.window_level.current();

        click_tools_toggle(&context, &mut app);
        drag_image(
            &context,
            &mut app,
            egui::PointerButton::Primary,
            egui::vec2(0.0, 40.0),
            egui::vec2(0.0, 120.0),
        );

        let output = show_window(&context, &mut app, Vec::new());
        assert!(text_rects(&output, "Length").is_empty());
        assert_eq!(measurement_labels(&output), labels);
        assert_ne!(app.window_level.current(), window);
    }

    /// Opening a file drops the measurements of every image, so none come
    /// back with the same images.
    #[test]
    fn opening_a_file_clears_every_measurement() {
        let context = egui::Context::default();
        let mut app = app_showing_series(&context);
        measure_length(&context, &mut app, egui::vec2(100.0, 0.0));
        press_key(&context, &mut app, egui::Key::ArrowDown);
        measure_length(&context, &mut app, egui::vec2(0.0, 150.0));
        assert_eq!(
            measurement_labels(&show_window(&context, &mut app, Vec::new())).len(),
            1
        );

        let other_file = std::env::temp_dir().join(format!(
            "dicron-measurements-other-{}.dcm",
            std::process::id()
        ));
        app.open_dicom_file_path(&context, other_file);
        show_series(&context, &mut app);

        for key in [None, Some(egui::Key::ArrowDown)] {
            if let Some(key) = key {
                press_key(&context, &mut app, key);
            }
            let output = show_window(&context, &mut app, Vec::new());
            assert!(measurement_labels(&output).is_empty(), "{key:?}");
            assert!(!clear_enabled(&output), "{key:?}");
        }
    }

    /// 3D views show no 2D measurements and take none; back in 2D the
    /// image's measurements are there as before.
    #[test]
    fn measurements_stay_out_of_3d() {
        let context = egui::Context::default();
        let mut app = app_showing_image(&context, AppSettings::default());
        measure_length(&context, &mut app, egui::vec2(100.0, 0.0));
        let output = show_window(&context, &mut app, Vec::new());
        let labels = measurement_labels(&output);
        assert_eq!(labels.len(), 1, "{labels:?}");
        let center = image_rect(&output, &app).center();

        app.three_d.view_mode = ViewMode::ThreeD(ThreeDMode::Mpr);
        let output = show_window(&context, &mut app, Vec::new());
        assert!(measurement_labels(&output).is_empty());
        let press = pointer_button(center, egui::PointerButton::Primary, true);
        show_window(
            &context,
            &mut app,
            vec![egui::Event::PointerMoved(center), press],
        );
        let end = center + egui::vec2(0.0, 150.0);
        show_window(&context, &mut app, vec![egui::Event::PointerMoved(end)]);
        let release = pointer_button(end, egui::PointerButton::Primary, false);
        show_window(&context, &mut app, vec![release]);

        app.three_d.view_mode = ViewMode::TwoD;
        let output = show_window(&context, &mut app, Vec::new());
        assert_eq!(measurement_labels(&output), labels);
    }
}

impl DicronApp {
    fn handle_toolbar_action(&mut self, context: &egui::Context, action: ToolbarAction) {
        match action {
            ToolbarAction::OpenDicom => self.open_dicom_file(context),
            ToolbarAction::OpenFolder => self.open_dicom_folder(context),
            ToolbarAction::Export(ExportContent::View, target) => {
                self.choose_view_export(context, target);
            }
            ToolbarAction::Export(ExportContent::Image, target) => {
                self.export_image(context, target);
            }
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
            viewer::ViewerControlAction::ShowTools(shown) => {
                self.settings.set_show_viewer_tools(shown);
                // Without the row, nothing could switch left-drag back.
                if !shown {
                    self.viewer_tool = ViewerTool::WindowLevel;
                }
            }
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
