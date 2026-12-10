//! Patient/Study/Series/Instance selection tree.

mod filter;
mod hierarchy;
mod series_preview;
mod slice_list;
#[cfg(test)]
mod test_support;

use eframe::egui;

use self::filter::{TreeFilter, normalized_query};
use self::hierarchy::{
    TREE_ROW_GAP, TreeNodeLevel, collapse_from_sticky_header, show_sticky_headers, show_tree_node,
};
use self::series_preview::show_series_preview;
use self::slice_list::show_series_slices;
use crate::app::DicronApp;
use crate::dicom::{PatientGroup, StudyGroup};
use crate::settings::DicomTreeViewMode;

// Large subtrees start collapsed so malformed or unusually large studies do not make every frame
// expensive. The preview view draws one card per series, while the file-list view draws one row
// per slice.
const SERIES_AUTO_COLLAPSE_SLICE_COUNT: usize = 200;
const TREE_AUTO_COLLAPSE_SLICE_COUNT: usize = 1000;
const TREE_AUTO_COLLAPSE_CARD_COUNT: usize = 100;

impl DicronApp {
    pub(in crate::app) fn show_dicom_tree(&mut self, ui: &mut egui::Ui) {
        self.series_thumbnails.poll(ui.ctx());

        let expand_all = self.settings.expand_tree_by_default;
        let view_mode = self.settings.dicom_tree_view_mode;

        ui.horizontal(|ui| {
            ui.label("Search");
            ui.add(
                egui::TextEdit::singleline(&mut self.tree_filter_text)
                    .hint_text(search_hint_text(view_mode))
                    .desired_width(f32::INFINITY),
            );
        });

        let query = normalized_query(&self.tree_filter_text);
        let tree_filter = TreeFilter::new(&query, view_mode);
        let tree_generation = self.tree_view_generation;
        let selected_indices = self.selected_indices();
        let last_slice_by_series = &self.last_slice_by_series;
        let series_thumbnails = &mut self.series_thumbnails;

        let Some(dicom_index) = &self.dicom_index else {
            if self.scan.is_active() {
                ui.label("Scanning folder...");
            } else {
                ui.label("Open a DICOM file or folder to build Patient / Study / Series tree.");
            }

            return;
        };

        ui.label(format!("{} DICOM files", dicom_index.total_file_count));
        ui.separator();

        if !dicom_index
            .patients
            .iter()
            .any(|patient| tree_filter.patient(patient).is_some())
        {
            ui.label("No matches");
            return;
        }

        let mut clicked_selection = None;

        let mut sticky_candidates = Vec::new();
        let scroll_output = egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = TREE_ROW_GAP;

                ui.push_id(tree_generation, |ui| {
                    // Node ids hang off the tree rather than the enclosing body, whose id changes
                    // when the filter forces its node open.
                    let tree_id = ui.id();

                    for (patient_index, patient) in dicom_index.patients.iter().enumerate() {
                        let Some(patient_filter) = tree_filter.patient(patient) else {
                            continue;
                        };
                        let patient_slice_count = patient_total_slice_count(patient);
                        let patient_series_count = patient_total_series_count(patient);

                        show_tree_node(
                            ui,
                            tree_id.with(("patient", patient_index)),
                            patient.display_name.as_str(),
                            patient_filter.node_open(
                                expand_all
                                    || tree_node_default_open(
                                        view_mode,
                                        patient_slice_count,
                                        patient_series_count,
                                    ),
                            ),
                            TreeNodeLevel::Patient,
                            &mut sticky_candidates,
                            |ui, sticky_candidates| {
                                for (study_index, study) in patient.studies.iter().enumerate() {
                                    let Some(study_filter) = patient_filter.study(study) else {
                                        continue;
                                    };
                                    let study_slice_count = study_total_slice_count(study);

                                    show_tree_node(
                                        ui,
                                        tree_id.with(("study", patient_index, study_index)),
                                        study.display_name.as_str(),
                                        study_filter.node_open(
                                            expand_all
                                                || tree_node_default_open(
                                                    view_mode,
                                                    study_slice_count,
                                                    study.series_groups.len(),
                                                ),
                                        ),
                                        TreeNodeLevel::Study,
                                        sticky_candidates,
                                        |ui, sticky_candidates| {
                                            for (series_index, series) in
                                                study.series_groups.iter().enumerate()
                                            {
                                                let Some(series_filter) = study_filter.series(
                                                    &series.search_text,
                                                    &series.slice_file_names,
                                                ) else {
                                                    continue;
                                                };
                                                let series_key = (
                                                    patient_index,
                                                    study_index,
                                                    series_index,
                                                );

                                                match view_mode {
                                                    DicomTreeViewMode::SeriesPreviews => {
                                                        show_series_preview(
                                                            ui,
                                                            series.series_description.as_deref(),
                                                            series.series_number,
                                                            series.modality.as_deref(),
                                                            &series.slices,
                                                            series_key,
                                                            selected_indices,
                                                            last_slice_by_series
                                                                .get(&series_key)
                                                                .copied(),
                                                            series_thumbnails,
                                                            &mut clicked_selection,
                                                        );
                                                    }
                                                    DicomTreeViewMode::FileList => {
                                                        let series_label = format!(
                                                            "{} ({} slices)",
                                                            series.display_name,
                                                            series.slices.len()
                                                        );

                                                        show_tree_node(
                                                            ui,
                                                            tree_id.with((
                                                                "series",
                                                                patient_index,
                                                                study_index,
                                                                series_index,
                                                            )),
                                                            &series_label,
                                                            series_filter.node_open(
                                                                expand_all
                                                                    || series.slices.len()
                                                                        < SERIES_AUTO_COLLAPSE_SLICE_COUNT,
                                                            ),
                                                            TreeNodeLevel::Series,
                                                            sticky_candidates,
                                                            |ui, _| {
                                                                show_series_slices(
                                                                    ui,
                                                                    &series.slices,
                                                                    series_filter
                                                                        .shown_slices(
                                                                            &series
                                                                                .slice_file_names,
                                                                        )
                                                                        .as_deref(),
                                                                    series_key,
                                                                    selected_indices,
                                                                    &mut clicked_selection,
                                                                );
                                                            },
                                                        );
                                                    }
                                                }
                                            }
                                        },
                                    );
                                }
                            },
                        );
                    }
                });

                // Paint the sticky headers inside the scroll area, after every row and before egui
                // paints the scrollbar, so they cover the rows but never the bar. The content clip
                // rect is the viewport grown by `clip_rect_margin` in the scroll direction.
                let clip_margin = ui.visuals().clip_rect_margin;
                let clip_rect = ui.clip_rect();
                let viewport = egui::Rect::from_x_y_ranges(
                    ui.max_rect().x_range(),
                    clip_rect.top() + clip_margin..=clip_rect.bottom() - clip_margin,
                );

                show_sticky_headers(ui, viewport, &sticky_candidates)
            });

        let egui::scroll_area::ScrollAreaOutput {
            inner: sticky_collapse,
            id: scroll_area_id,
            state: scroll_state,
            ..
        } = scroll_output;

        if let Some(collapse) = sticky_collapse {
            collapse_from_sticky_header(ui.ctx(), scroll_area_id, scroll_state, collapse);
        }

        if let Some(selection) = clicked_selection {
            self.load_slice_by_indices(
                ui.ctx(),
                selection.patient_index,
                selection.study_index,
                selection.series_index,
                selection.slice_index,
            );
        }
    }
}

fn patient_total_slice_count(patient: &PatientGroup) -> usize {
    patient.studies.iter().map(study_total_slice_count).sum()
}

fn study_total_slice_count(study: &StudyGroup) -> usize {
    study
        .series_groups
        .iter()
        .map(|series| series.slices.len())
        .sum()
}

fn patient_total_series_count(patient: &PatientGroup) -> usize {
    patient
        .studies
        .iter()
        .map(|study| study.series_groups.len())
        .sum()
}

/// Whether a node opens on its own. Auto-collapse exists to bound layout cost, so it measures what
/// the active view actually draws: one row per slice in the file list, one card per series in the
/// preview view.
fn tree_node_default_open(
    view_mode: DicomTreeViewMode,
    slice_count: usize,
    series_count: usize,
) -> bool {
    match view_mode {
        DicomTreeViewMode::SeriesPreviews => series_count < TREE_AUTO_COLLAPSE_CARD_COUNT,
        DicomTreeViewMode::FileList => slice_count < TREE_AUTO_COLLAPSE_SLICE_COUNT,
    }
}

fn search_hint_text(view_mode: DicomTreeViewMode) -> &'static str {
    match view_mode {
        DicomTreeViewMode::SeriesPreviews => "patient, study, or series",
        DicomTreeViewMode::FileList => "patient, study, series, or file",
    }
}

pub(super) fn auto_collapse_help_text(view_mode: DicomTreeViewMode) -> String {
    match view_mode {
        DicomTreeViewMode::SeriesPreviews => format!(
            "Off: patients or studies with {TREE_AUTO_COLLAPSE_CARD_COUNT}+ series start collapsed for performance."
        ),
        DicomTreeViewMode::FileList => format!(
            "Off: patients or studies with {TREE_AUTO_COLLAPSE_SLICE_COUNT}+ slices, and series with {SERIES_AUTO_COLLAPSE_SLICE_COUNT}+ slices, start collapsed for performance."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(debug_assertions)]
    use crate::app::ui::dicom_tree::test_support::id_change_warning_count;
    use crate::app::ui::dicom_tree::test_support::{painted_texts, synthetic_index, test_index};
    use crate::dicom::DicomIndex;

    /// The DICOM tree of `test_index` on its own, driven by raw input.
    struct TreeHarness {
        context: egui::Context,
        app: DicronApp,
    }

    impl TreeHarness {
        fn new(view_mode: DicomTreeViewMode) -> Self {
            Self::with_index(view_mode, test_index())
        }

        fn with_index(view_mode: DicomTreeViewMode, dicom_index: DicomIndex) -> Self {
            let context = egui::Context::default();
            // Collapsing and expanding finish within the frame that asks for them.
            context.all_styles_mut(|style| style.animation_time = 0.0);
            let mut app = DicronApp {
                dicom_index: Some(dicom_index),
                ..Default::default()
            };
            // Set directly: the setters would write the user's settings file.
            app.settings.expand_tree_by_default = true;
            app.settings.dicom_tree_view_mode = view_mode;

            Self { context, app }
        }

        /// Runs one frame and returns every text it painted.
        fn frame(&mut self, events: Vec<egui::Event>) -> Vec<(String, egui::Rect)> {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 800.0),
                )),
                events,
                ..Default::default()
            };
            let output = self
                .context
                .run_ui(input, |ui| self.app.show_dicom_tree(ui));

            #[cfg(debug_assertions)]
            assert_eq!(id_change_warning_count(&output.shapes), 0);
            painted_texts(&output.shapes)
        }

        /// Presses and releases the primary button over the painted `text`.
        fn click_text(&mut self, texts: &[(String, egui::Rect)], text: &str) {
            self.click(text_rect(texts, text).center());
        }

        /// Focuses the search field with the cursor after its text, by clicking on its empty
        /// right end level with the "Search" label.
        fn click_search_field_end(&mut self, texts: &[(String, egui::Rect)]) {
            self.click(egui::pos2(380.0, text_rect(texts, "Search").center().y));
        }

        fn click(&mut self, position: egui::Pos2) {
            let button = |pressed| egui::Event::PointerButton {
                pos: position,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };

            // Rest the pointer for longer than egui measures its velocity over (0.1 s at the
            // default 1/60 s per frame), so that releasing it does not fling the tree like a
            // drag would.
            self.frame(vec![egui::Event::PointerMoved(position)]);
            for _ in 0..8 {
                self.frame(Vec::new());
            }
            self.frame(vec![button(true)]);
            self.frame(vec![button(false)]);
        }
    }

    fn text_rect(texts: &[(String, egui::Rect)], text: &str) -> egui::Rect {
        texts
            .iter()
            .find(|(painted, _)| painted == text)
            .unwrap_or_else(|| panic!("{text:?} is not painted in {texts:?}"))
            .1
    }

    fn painted(texts: &[(String, egui::Rect)], text: &str) -> bool {
        texts.iter().any(|(painted, _)| painted == text)
    }

    fn backspaces(count: usize) -> Vec<egui::Event> {
        (0..count)
            .map(|_| egui::Event::Key {
                key: egui::Key::Backspace,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            })
            .collect()
    }

    #[test]
    fn typing_in_the_search_field_filters_the_tree_until_it_is_cleared() {
        for view_mode in [
            DicomTreeViewMode::SeriesPreviews,
            DicomTreeViewMode::FileList,
        ] {
            // What each view paints for the two series of Richard's "Brain" study.
            let (t1_series, flair_series) = match view_mode {
                DicomTreeViewMode::SeriesPreviews => ("MR - T1 axial", "MR - Flair"),
                DicomTreeViewMode::FileList => (
                    "Series 7 - T1 axial (2 slices)",
                    "Series 8 - Flair (2 slices)",
                ),
            };
            let mut tree = TreeHarness::new(view_mode);

            let texts = tree.frame(Vec::new());
            for text in ["DOE^JANE (PID-0001)", t1_series, flair_series] {
                assert!(
                    painted(&texts, text),
                    "{view_mode:?}: {text:?} in {texts:?}"
                );
            }

            // Collapse the study, so the filter has a stored state to leave alone.
            tree.click_text(&texts, "20240302 - Brain");
            let collapsed = tree.frame(Vec::new());
            assert!(!painted(&collapsed, flair_series), "{view_mode:?}");

            assert!(
                painted(&collapsed, search_hint_text(view_mode)),
                "{collapsed:?}"
            );
            tree.click_search_field_end(&collapsed);
            let texts = tree.frame(vec![egui::Event::Text("FLair".to_owned())]);
            assert_eq!(tree.app.tree_filter_text, "FLair");
            assert!(painted(&texts, "ROE^RICHARD (PID-0002)"), "{texts:?}");
            assert!(painted(&texts, "20240302 - Brain"), "{texts:?}");
            assert!(painted(&texts, flair_series), "{view_mode:?}: {texts:?}");
            assert!(!painted(&texts, t1_series), "{view_mode:?}: {texts:?}");
            assert!(!painted(&texts, "DOE^JANE (PID-0001)"), "{texts:?}");
            assert!(!painted(&texts, "No matches"), "{texts:?}");

            // A row held open for a match ignores clicks.
            tree.click_text(&texts, "20240302 - Brain");
            let texts = tree.frame(Vec::new());
            assert!(painted(&texts, flair_series), "{view_mode:?}: {texts:?}");

            tree.click_search_field_end(&texts);
            let texts = tree.frame(vec![egui::Event::Text("zzz".to_owned())]);
            assert!(painted(&texts, "No matches"), "{view_mode:?}: {texts:?}");
            for text in [
                "DOE^JANE (PID-0001)",
                "ROE^RICHARD (PID-0002)",
                flair_series,
            ] {
                assert!(
                    !painted(&texts, text),
                    "{view_mode:?}: {text:?} in {texts:?}"
                );
            }

            // Clearing the field brings back every row in the state it had before.
            let texts = tree.frame(backspaces("FLairzzz".len()));
            assert_eq!(tree.app.tree_filter_text, "");
            assert!(painted(&texts, "DOE^JANE (PID-0001)"), "{texts:?}");
            assert!(painted(&texts, "20240302 - Brain"), "{texts:?}");
            assert!(!painted(&texts, flair_series), "{view_mode:?}: {texts:?}");
            assert!(!painted(&texts, "No matches"), "{texts:?}");
        }
    }

    #[test]
    fn a_matching_row_keeps_the_state_it_was_left_in() {
        for view_mode in [
            DicomTreeViewMode::SeriesPreviews,
            DicomTreeViewMode::FileList,
        ] {
            let routine_series = match view_mode {
                DicomTreeViewMode::SeriesPreviews => "CT - Routine",
                DicomTreeViewMode::FileList => "Series 2 - Routine (2 slices)",
            };
            let mut tree = TreeHarness::new(view_mode);
            let texts = tree.frame(Vec::new());
            tree.click_text(&texts, "20240115 - Head scan");
            let texts = tree.frame(Vec::new());
            tree.click_search_field_end(&texts);

            // The study matches: its patient is held open for it, but the study stays collapsed.
            let texts = tree.frame(vec![egui::Event::Text("head".to_owned())]);
            assert!(painted(&texts, "DOE^JANE (PID-0001)"), "{texts:?}");
            assert!(painted(&texts, "20240115 - Head scan"), "{texts:?}");
            assert!(!painted(&texts, routine_series), "{view_mode:?}: {texts:?}");
            assert!(!painted(&texts, "ROE^RICHARD (PID-0002)"), "{texts:?}");

            // Expanding it there is the user's own change, kept after the field is cleared.
            tree.click_text(&texts, "20240115 - Head scan");
            let texts = tree.frame(Vec::new());
            assert!(painted(&texts, routine_series), "{view_mode:?}: {texts:?}");
            tree.click_search_field_end(&texts);
            let texts = tree.frame(backspaces("head".len()));
            assert_eq!(tree.app.tree_filter_text, "");
            assert!(painted(&texts, routine_series), "{view_mode:?}: {texts:?}");
            assert!(painted(&texts, "ROE^RICHARD (PID-0002)"), "{texts:?}");
        }
    }

    #[test]
    fn the_file_list_lists_only_the_matching_files_of_a_series() {
        let mut tree = TreeHarness::new(DicomTreeViewMode::FileList);
        let texts = tree.frame(Vec::new());
        tree.click_search_field_end(&texts);

        let texts = tree.frame(vec![egui::Event::Text("needle".to_owned())]);
        assert!(painted(&texts, "Series 8 - Flair (2 slices)"), "{texts:?}");
        assert!(painted(&texts, "NEEDLE.dcm"), "{texts:?}");
        assert!(!painted(&texts, "FL_001.dcm"), "{texts:?}");
    }

    #[test]
    fn a_pinned_header_held_open_by_the_filter_ignores_clicks() {
        // One patient whose 200 files all match, so the filtered tree is long enough to scroll.
        let mut tree =
            TreeHarness::with_index(DicomTreeViewMode::FileList, synthetic_index(1, 2, 10, 10));
        let texts = tree.frame(Vec::new());
        tree.click_search_field_end(&texts);
        tree.frame(vec![egui::Event::Text("p0-".to_owned())]);

        let wheel = |phase, delta| egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, delta),
            modifiers: egui::Modifiers::NONE,
            phase,
        };
        tree.frame(vec![
            egui::Event::PointerMoved(egui::pos2(200.0, 400.0)),
            wheel(egui::TouchPhase::Start, 0.0),
            wheel(egui::TouchPhase::Move, -600.0),
        ]);
        let pinned = tree.frame(vec![wheel(egui::TouchPhase::End, 0.0)]);
        assert!(
            !painted(&pinned, "p0-s0-r0-f0.dcm"),
            "the tree did not scroll: {pinned:?}"
        );

        // Nothing collapses and the rows in view stay where they are.
        tree.click_text(&pinned, "Patient 0");
        let after_click = tree.frame(Vec::new());
        assert_eq!(after_click, pinned);

        // The patient is still open once the field is cleared.
        tree.click_search_field_end(&after_click);
        let cleared = tree.frame(backspaces("p0-".len()));
        assert_eq!(tree.app.tree_filter_text, "");
        assert!(
            cleared.iter().any(|(text, _)| text.ends_with(".dcm")),
            "{cleared:?}"
        );
    }

    #[test]
    fn opening_another_file_or_folder_clears_the_search_text() {
        let mut tree = TreeHarness::new(DicomTreeViewMode::FileList);
        tree.app.tree_filter_text = "flair".to_owned();

        tree.app.clear_loaded_dicom_state();

        assert_eq!(tree.app.tree_filter_text, "");
    }

    #[test]
    fn auto_collapse_counts_what_each_view_draws() {
        // One 1200-slice study is a handful of cards in the preview view but 1200 rows in the
        // file list, so only the file list collapses it.
        assert!(tree_node_default_open(
            DicomTreeViewMode::SeriesPreviews,
            1_200,
            3
        ));
        assert!(!tree_node_default_open(
            DicomTreeViewMode::FileList,
            1_200,
            3
        ));

        // A study with more cards than the preview threshold collapses in the preview view even
        // though its slices are few.
        assert!(!tree_node_default_open(
            DicomTreeViewMode::SeriesPreviews,
            300,
            TREE_AUTO_COLLAPSE_CARD_COUNT,
        ));
        assert!(tree_node_default_open(
            DicomTreeViewMode::FileList,
            300,
            TREE_AUTO_COLLAPSE_CARD_COUNT,
        ));
    }

    #[test]
    fn auto_collapse_help_matches_the_active_view_thresholds() {
        let previews = auto_collapse_help_text(DicomTreeViewMode::SeriesPreviews);
        let file_list = auto_collapse_help_text(DicomTreeViewMode::FileList);

        assert!(previews.contains("100+ series"), "{previews}");
        assert!(file_list.contains("1000+ slices"), "{file_list}");
        assert!(file_list.contains("200+ slices"), "{file_list}");
    }
}
