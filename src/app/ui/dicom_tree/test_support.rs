//! Shared helpers for deterministic DICOM-tree UI tests.

use eframe::egui;

use crate::dicom::{DicomIndex, PatientGroup, SeriesGroup, SliceItem, StudyGroup};

/// Two patients with one study of two series each, with search texts as the index builds them.
pub(super) fn test_index() -> DicomIndex {
    DicomIndex {
        patients: vec![
            test_patient(
                "DOE^JANE (PID-0001)",
                "DOE^JANE\nPID-0001",
                vec![test_study(
                    "20240115 - Head scan",
                    "Head scan\n20240115",
                    vec![
                        test_series(2, "CT", "Routine", &["IM0001.dcm", "IM0002.dcm"]),
                        test_series(
                            3,
                            "CT",
                            "Bone window",
                            &["BONE_01.dcm", "BONE_02.dcm", "BONE_03.dcm"],
                        ),
                    ],
                )],
            ),
            test_patient(
                "ROE^RICHARD (PID-0002)",
                "ROE^RICHARD\nPID-0002",
                vec![test_study(
                    "20240302 - Brain",
                    "Brain\n20240302",
                    vec![
                        test_series(7, "MR", "T1 axial", &["T1_001.dcm", "T1_002.dcm"]),
                        test_series(8, "MR", "Flair", &["FL_001.dcm", "NEEDLE.dcm"]),
                    ],
                )],
            ),
        ],
        total_file_count: 9,
    }
}

/// A uniform tree of `patient_count` patients, each with `study_count` studies of `series_count`
/// series of `file_count` files. File `f` of series `r` in study `s` of patient `p` is named
/// `p{p}-s{s}-r{r}-f{f}.dcm`, and the series is described as `series {r}`.
pub(super) fn synthetic_index(
    patient_count: usize,
    study_count: usize,
    series_count: usize,
    file_count: usize,
) -> DicomIndex {
    let patients = (0..patient_count)
        .map(|patient| {
            let studies = (0..study_count)
                .map(|study| {
                    let series_groups = (0..series_count)
                        .map(|series| {
                            let files: Vec<String> = (0..file_count)
                                .map(|file| format!("p{patient}-s{study}-r{series}-f{file}.dcm"))
                                .collect();
                            let files: Vec<&str> = files.iter().map(String::as_str).collect();
                            let number = i32::try_from(series).unwrap();
                            test_series(number, "CT", &format!("series {series}"), &files)
                        })
                        .collect();
                    test_study(
                        &format!("Study {study}"),
                        &format!("Study {study}\n202401{:02}", study + 1),
                        series_groups,
                    )
                })
                .collect();
            test_patient(
                &format!("Patient {patient}"),
                &format!("Patient {patient}\nPID-{patient}"),
                studies,
            )
        })
        .collect();

    DicomIndex {
        patients,
        total_file_count: patient_count * study_count * series_count * file_count,
    }
}

fn test_patient(display_name: &str, search_text: &str, studies: Vec<StudyGroup>) -> PatientGroup {
    PatientGroup {
        display_name: display_name.to_owned(),
        search_text: search_text.to_lowercase(),
        studies,
    }
}

fn test_study(
    display_name: &str,
    search_text: &str,
    series_groups: Vec<SeriesGroup>,
) -> StudyGroup {
    StudyGroup {
        display_name: display_name.to_owned(),
        study_date: None,
        study_time: None,
        search_text: search_text.to_lowercase(),
        series_groups,
    }
}

fn test_series(number: i32, modality: &str, description: &str, files: &[&str]) -> SeriesGroup {
    SeriesGroup {
        display_name: format!("Series {number} - {description}"),
        series_description: Some(description.to_owned()),
        series_number: Some(number),
        modality: Some(modality.to_owned()),
        search_text: format!("{modality}\n{description}\n{number}").to_lowercase(),
        slices: files
            .iter()
            .map(|file| SliceItem {
                path: std::path::PathBuf::from(file),
                display_name: (*file).to_owned(),
                frame_index: 0,
                instance_number: None,
                instance_creation_time: None,
                sort_position: None,
            })
            .collect(),
        slice_file_names: files.iter().map(|file| file.to_lowercase()).collect(),
    }
}

pub(super) fn test_slices(count: usize) -> Vec<SliceItem> {
    (0..count)
        .map(|index| SliceItem {
            path: std::path::PathBuf::from(format!("slice_{index}.dcm")),
            display_name: format!("#{index}"),
            frame_index: 0,
            instance_number: None,
            instance_creation_time: None,
            sort_position: None,
        })
        .collect()
}

pub(super) fn run_frame(
    context: &egui::Context,
    add_contents: impl FnOnce(&mut egui::Ui),
) -> egui::FullOutput {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(300.0, 400.0),
        )),
        ..Default::default()
    };
    let mut add_contents = Some(add_contents);

    context.run_ui(input, |ui| {
        if let Some(add_contents) = add_contents.take() {
            add_contents(ui);
        }
    })
}

/// Counts the 2px red outlines egui's debug check `warn_if_rect_changes_id` paints when a
/// rect is claimed by a different widget id than in the previous pass.
#[cfg(debug_assertions)]
pub(super) fn id_change_warning_count(shapes: &[egui::epaint::ClippedShape]) -> usize {
    shapes
        .iter()
        .filter(|clipped| clipped.clip_rect == egui::Rect::EVERYTHING)
        .filter(|clipped| {
            matches!(
                &clipped.shape,
                egui::Shape::Rect(rect_shape)
                    if rect_shape.stroke.color == egui::Color32::RED
                        && rect_shape.stroke.width == 2.0
            )
        })
        .count()
}

/// Every text drawn this frame, with the rect it occupies, outermost shapes first.
pub(super) fn painted_texts(shapes: &[egui::epaint::ClippedShape]) -> Vec<(String, egui::Rect)> {
    fn collect(shape: &egui::Shape, texts: &mut Vec<(String, egui::Rect)>) {
        match shape {
            egui::Shape::Text(text) => {
                texts.push((
                    text.galley.text().to_owned(),
                    egui::Rect::from_min_size(text.pos, text.galley.size()),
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
    for clipped in shapes {
        collect(&clipped.shape, &mut texts);
    }
    texts
}

#[cfg(debug_assertions)]
#[test]
fn id_change_warning_detector_sees_egui_warning() {
    // Control: an id that changes at an unchanged rect must be flagged by egui.
    let context = egui::Context::default();
    let rect = egui::Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(100.0, 20.0));

    run_frame(&context, |ui| {
        ui.interact(rect, egui::Id::new("first"), egui::Sense::click());
    });
    let output = run_frame(&context, |ui| {
        ui.interact(rect, egui::Id::new("second"), egui::Sense::click());
    });

    assert_eq!(id_change_warning_count(&output.shapes), 1);
}
