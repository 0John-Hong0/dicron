//! Toolbar actions and the loaded DICOM path.

use std::path::Path;

use eframe::egui;

use crate::app::export::{ExportContent, ExportTarget};
use crate::dicom::TextEncoding;
use crate::theme;

const AUTO_ENCODING_HELP: &str = "Uses the DICOM-declared character set when present. If SpecificCharacterSet is missing, attempts strict UTF-8, Korean, and Japanese detection. Ambiguous text uses DICOM default.";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ToolbarAction {
    OpenDicom,
    OpenFolder,
    Export(ExportContent, ExportTarget),
    SetEncoding(TextEncoding),
    ShowAbout,
    SetTheme(egui::ThemePreference),
}

pub(super) fn show_actions(
    ui: &mut egui::Ui,
    theme_preference: egui::ThemePreference,
    can_reopen: bool,
    can_export_view: bool,
    can_export_image: bool,
    text_encoding: TextEncoding,
) -> Option<ToolbarAction> {
    let mut action = None;

    theme::toolbar_row(ui, |ui| {
        if ui.button("Open DICOM").clicked() {
            action = Some(ToolbarAction::OpenDicom);
        }

        if ui.button("Open Folder").clicked() {
            action = Some(ToolbarAction::OpenFolder);
        }

        if let Some((content, target)) = show_export_menu(ui, can_export_view, can_export_image) {
            action = Some(ToolbarAction::Export(content, target));
        }

        let button_label = encoding_button_label(text_encoding);
        if can_reopen {
            let mut selected_text_encoding = text_encoding;
            let (response, _) =
                egui::containers::menu::MenuButton::from_button(egui::Button::new(button_label))
                    .config(
                        egui::containers::menu::MenuConfig::new().style(theme::popup_menu_style),
                    )
                    .ui(ui, |ui| {
                        ui.selectable_value(
                            &mut selected_text_encoding,
                            TextEncoding::Auto,
                            "Auto",
                        )
                        .on_hover_text(AUTO_ENCODING_HELP);
                        ui.selectable_value(
                            &mut selected_text_encoding,
                            TextEncoding::DicomDefault,
                            "DICOM default",
                        );
                        ui.selectable_value(
                            &mut selected_text_encoding,
                            TextEncoding::Utf8,
                            "UTF-8",
                        );
                        ui.selectable_value(
                            &mut selected_text_encoding,
                            TextEncoding::KoreanEucKr,
                            "Korean (EUC-KR)",
                        );
                        ui.selectable_value(
                            &mut selected_text_encoding,
                            TextEncoding::JapaneseShiftJis,
                            "Japanese (Shift-JIS)",
                        );
                    });
            if text_encoding == TextEncoding::Auto {
                response.on_hover_text(AUTO_ENCODING_HELP);
            }
            if selected_text_encoding != text_encoding {
                action = Some(ToolbarAction::SetEncoding(selected_text_encoding));
            }
        } else {
            ui.add_enabled(false, egui::Button::new(button_label))
                .on_hover_text(AUTO_ENCODING_HELP);
        }

        let mut selected_theme_preference = theme_preference;

        let theme_button = egui::Button::new(format!(
            "Theme: {}",
            theme_preference_label(theme_preference)
        ));

        egui::containers::menu::MenuButton::from_button(theme_button)
            .config(egui::containers::menu::MenuConfig::new().style(theme::popup_menu_style))
            .ui(ui, |ui| {
                ui.selectable_value(
                    &mut selected_theme_preference,
                    egui::ThemePreference::System,
                    "System",
                );
                ui.selectable_value(
                    &mut selected_theme_preference,
                    egui::ThemePreference::Light,
                    "Light",
                );
                ui.selectable_value(
                    &mut selected_theme_preference,
                    egui::ThemePreference::Dark,
                    "Dark",
                );
            });

        if selected_theme_preference != theme_preference {
            action = Some(ToolbarAction::SetTheme(selected_theme_preference));
        }

        if ui.button("About").clicked() {
            action = Some(ToolbarAction::ShowAbout);
        }
    });

    action
}

/// Copy or save the viewer as shown, or the 2D image at its own size;
/// available while the viewer shows something to export.
fn show_export_menu(
    ui: &mut egui::Ui,
    can_export_view: bool,
    can_export_image: bool,
) -> Option<(ExportContent, ExportTarget)> {
    if !can_export_view && !can_export_image {
        ui.add_enabled(false, egui::Button::new("Export"));
        return None;
    }

    let mut chosen = None;

    egui::containers::menu::MenuButton::from_button(egui::Button::new("Export"))
        .config(egui::containers::menu::MenuConfig::new().style(theme::popup_menu_style))
        .ui(ui, |ui| {
            let view = show_export_items(
                ui,
                ExportContent::View,
                can_export_view,
                ["Copy view", "Save view..."],
            );
            ui.separator();
            let image = show_export_items(
                ui,
                ExportContent::Image,
                can_export_image,
                ["Copy image", "Save image..."],
            );
            chosen = view.or(image);
        });

    chosen
}

/// The copy and save items of `content`, returning the one clicked.
fn show_export_items(
    ui: &mut egui::Ui,
    content: ExportContent,
    enabled: bool,
    [copy_label, save_label]: [&str; 2],
) -> Option<(ExportContent, ExportTarget)> {
    let mut chosen = None;

    for (label, target) in [
        (copy_label, ExportTarget::Clipboard),
        (save_label, ExportTarget::File),
    ] {
        if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
            chosen = Some((content, target));
            ui.close();
        }
    }

    chosen
}

fn encoding_button_label(text_encoding: TextEncoding) -> &'static str {
    match text_encoding {
        TextEncoding::Auto => "Encoding: Auto",
        TextEncoding::DicomDefault => "Encoding: DICOM",
        TextEncoding::KoreanEucKr => "Encoding: Korean",
        TextEncoding::Utf8 => "Encoding: UTF-8",
        TextEncoding::JapaneseShiftJis => "Encoding: Japanese",
    }
}

fn theme_preference_label(theme_preference: egui::ThemePreference) -> &'static str {
    match theme_preference {
        egui::ThemePreference::System => "System",
        egui::ThemePreference::Light => "Light",
        egui::ThemePreference::Dark => "Dark",
    }
}

pub(super) fn show_loaded_dicom_status(
    ui: &mut egui::Ui,
    selected_dicom_path: Option<&Path>,
) -> bool {
    let Some(selected_dicom_path) = selected_dicom_path else {
        return false;
    };

    ui.add(
        egui::Label::new(selected_dicom_path.display().to_string())
            .selectable(true)
            .truncate(),
    );
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_theme_preference_has_a_label() {
        assert_eq!(
            theme_preference_label(egui::ThemePreference::System),
            "System"
        );
        assert_eq!(
            theme_preference_label(egui::ThemePreference::Light),
            "Light"
        );
        assert_eq!(theme_preference_label(egui::ThemePreference::Dark), "Dark");
    }

    /// What the viewer shows, as the Export menu is told it.
    #[derive(Clone, Copy, Debug)]
    struct Shown {
        view: bool,
        image: bool,
    }

    const NOTHING: Shown = Shown {
        view: false,
        image: false,
    };
    const TWO_D_IMAGE: Shown = Shown {
        view: true,
        image: true,
    };
    /// The panes of a 3D view, which hold no 2D image.
    const THREE_D_VIEW: Shown = Shown {
        view: true,
        image: false,
    };

    /// The Export menu's items in the order they are listed, with what each
    /// exports.
    const EXPORT_ITEMS: [(&str, ExportContent, ExportTarget); 4] = [
        ("Copy view", ExportContent::View, ExportTarget::Clipboard),
        ("Save view...", ExportContent::View, ExportTarget::File),
        ("Copy image", ExportContent::Image, ExportTarget::Clipboard),
        ("Save image...", ExportContent::Image, ExportTarget::File),
    ];

    /// One toolbar frame, returning the action it reported and its output.
    fn toolbar_frame(
        context: &egui::Context,
        shown: Shown,
        events: Vec<egui::Event>,
    ) -> (Option<ToolbarAction>, egui::FullOutput) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1_200.0, 700.0),
            )),
            events,
            ..Default::default()
        };
        let mut action = None;
        let output = context.run_ui(input, |ui| {
            action = show_actions(
                ui,
                egui::ThemePreference::Dark,
                true,
                shown.view,
                shown.image,
                TextEncoding::Auto,
            );
        });
        (action, output)
    }

    /// Every shape a frame painted, with nested shapes flattened.
    fn painted_shapes(output: &egui::FullOutput) -> Vec<egui::Shape> {
        fn collect(shape: &egui::Shape, shapes: &mut Vec<egui::Shape>) {
            match shape {
                egui::Shape::Vec(nested) => nested.iter().for_each(|shape| collect(shape, shapes)),
                shape => shapes.push(shape.clone()),
            }
        }

        let mut shapes = Vec::new();
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut shapes);
        }
        shapes
    }

    /// Every text a frame painted, with where it was painted.
    fn painted_texts(output: &egui::FullOutput) -> Vec<(String, egui::Rect)> {
        painted_shapes(output)
            .into_iter()
            .filter_map(|shape| match shape {
                egui::Shape::Text(text) => Some((
                    text.galley.text().to_owned(),
                    egui::Rect::from_min_size(text.pos, text.galley.size()),
                )),
                _ => None,
            })
            .collect()
    }

    /// The height of every horizontal line a frame painted.
    fn horizontal_line_heights(output: &egui::FullOutput) -> Vec<f32> {
        painted_shapes(output)
            .into_iter()
            .filter_map(|shape| match shape {
                egui::Shape::LineSegment {
                    points: [start, end],
                    ..
                } if start.y == end.y => Some(start.y),
                _ => None,
            })
            .collect()
    }

    fn text_rect(texts: &[(String, egui::Rect)], wanted: &str) -> Option<egui::Rect> {
        texts
            .iter()
            .find(|(text, _)| text == wanted)
            .map(|(_, rect)| *rect)
    }

    /// Press and release at `point`, returning the release frame's result.
    fn click(
        context: &egui::Context,
        shown: Shown,
        point: egui::Pos2,
    ) -> (Option<ToolbarAction>, egui::FullOutput) {
        let button = |pressed| egui::Event::PointerButton {
            pos: point,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let _ = toolbar_frame(
            context,
            shown,
            vec![egui::Event::PointerMoved(point), button(true)],
        );
        toolbar_frame(context, shown, vec![button(false)])
    }

    /// Click Export, returning the action of that click and the next frame.
    fn open_export_menu(
        context: &egui::Context,
        shown: Shown,
    ) -> (Option<ToolbarAction>, egui::FullOutput) {
        let (_, output) = toolbar_frame(context, shown, Vec::new());
        let export = text_rect(&painted_texts(&output), "Export")
            .unwrap()
            .center();
        let (action, _) = click(context, shown, export);
        (action, toolbar_frame(context, shown, Vec::new()).1)
    }

    #[test]
    fn the_export_menu_follows_open_folder() {
        for shown in [NOTHING, TWO_D_IMAGE, THREE_D_VIEW] {
            let context = egui::Context::default();
            let (_, output) = toolbar_frame(&context, shown, Vec::new());
            let texts = painted_texts(&output);
            let labels: Vec<&str> = texts.iter().map(|(text, _)| text.as_str()).collect();

            assert_eq!(
                labels[..4],
                ["Open DICOM", "Open Folder", "Export", "Encoding: Auto"]
            );
            let open_folder = text_rect(&texts, "Open Folder").unwrap();
            let export = text_rect(&texts, "Export").unwrap();
            assert!(open_folder.right() < export.left());
            assert_eq!(open_folder.center().y, export.center().y);
        }
    }

    /// Copy view and Save view..., a separator, then Copy image and Save
    /// image..., in one column; with nothing shown, Export opens nothing.
    #[test]
    fn the_export_menu_lists_the_view_items_then_the_image_items() {
        for shown in [TWO_D_IMAGE, THREE_D_VIEW] {
            let context = egui::Context::default();
            let (action, menu) = open_export_menu(&context, shown);
            let texts = painted_texts(&menu);
            let items: Vec<egui::Rect> = EXPORT_ITEMS
                .iter()
                .map(|(label, ..)| {
                    text_rect(&texts, label).unwrap_or_else(|| panic!("{label}, {shown:?}"))
                })
                .collect();

            assert_eq!(action, None);
            assert!(
                items
                    .windows(2)
                    .all(|pair| pair[0].bottom() <= pair[1].top()
                        && pair[0].left() == pair[1].left()),
                "{shown:?}: {items:?}"
            );
            let (save_view, copy_image) = (items[1], items[2]);
            assert!(
                horizontal_line_heights(&menu)
                    .into_iter()
                    .any(|y| save_view.bottom() < y && y < copy_image.top()),
                "no separator between the view and the image items, {shown:?}"
            );
        }

        let context = egui::Context::default();
        let (action, menu) = open_export_menu(&context, NOTHING);
        let texts = painted_texts(&menu);
        assert_eq!(action, None);
        for (label, ..) in EXPORT_ITEMS {
            assert_eq!(text_rect(&texts, label), None, "{label}");
        }
    }

    /// The view items act whenever the viewer shows something; the image
    /// items only while it shows a 2D image. An item that acts closes the
    /// menu.
    #[test]
    fn each_export_item_reports_what_it_exports_while_it_is_enabled() {
        for (shown, enabled) in [
            (TWO_D_IMAGE, [true, true, true, true]),
            (THREE_D_VIEW, [true, true, false, false]),
        ] {
            for ((label, content, target), enabled) in EXPORT_ITEMS.into_iter().zip(enabled) {
                let context = egui::Context::default();
                let (_, menu) = open_export_menu(&context, shown);
                let item = text_rect(&painted_texts(&menu), label).unwrap().center();

                let (action, _) = click(&context, shown, item);
                let (_, after) = toolbar_frame(&context, shown, Vec::new());

                if enabled {
                    assert_eq!(
                        action,
                        Some(ToolbarAction::Export(content, target)),
                        "{label}, {shown:?}"
                    );
                    assert_eq!(
                        text_rect(&painted_texts(&after), label),
                        None,
                        "{label} left the menu open"
                    );
                } else {
                    assert_eq!(action, None, "{label}, {shown:?}");
                }
            }
        }
    }
}
