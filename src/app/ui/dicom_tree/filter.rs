//! Which DICOM tree rows the search field keeps.

use super::hierarchy::NodeOpen;
use crate::dicom::{PatientGroup, StudyGroup};
use crate::settings::DicomTreeViewMode;

/// The search field text as the tree filter matches it: trimmed and lower-case, like the index's
/// search texts.
pub(super) fn normalized_query(text: &str) -> String {
    text.trim().to_lowercase()
}

/// The tree filter as it applies to the children of one row, or of the whole tree.
#[derive(Clone, Copy)]
pub(super) struct TreeFilter<'q> {
    /// What the children have to match, or contain a match for, to be shown. `None` when the
    /// field is empty or a row above matched, so the children show as they would unfiltered.
    query: Option<&'q str>,
    /// File names only count in the file list, the one view that shows them.
    match_file_names: bool,
}

impl<'q> TreeFilter<'q> {
    /// The filter for the patients. `query` comes from [`normalized_query`].
    pub(super) fn new(query: &'q str, view_mode: DicomTreeViewMode) -> Self {
        Self {
            query: (!query.is_empty()).then_some(query),
            match_file_names: view_mode == DicomTreeViewMode::FileList,
        }
    }

    /// The filter for a patient row, or `None` when the row is hidden.
    pub(super) fn patient(self, patient: &PatientGroup) -> Option<Self> {
        self.row(&patient.search_text, |filter| {
            patient
                .studies
                .iter()
                .any(|study| filter.study(study).is_some())
        })
    }

    /// The filter for a study row, or `None` when the row is hidden.
    pub(super) fn study(self, study: &StudyGroup) -> Option<Self> {
        self.row(&study.search_text, |filter| {
            study.series_groups.iter().any(|series| {
                filter
                    .series(&series.search_text, &series.slice_file_names)
                    .is_some()
            })
        })
    }

    /// The filter for the series row with these search texts, or `None` when the row is hidden.
    pub(super) fn series(self, search_text: &str, slice_file_names: &[String]) -> Option<Self> {
        self.row(search_text, |filter| {
            filter.match_file_names
                && slice_file_names
                    .iter()
                    .any(|file_name| filter.matches(file_name))
        })
    }

    /// The indices of the slices a series row with this filter lists, or `None` for all of them.
    pub(super) fn shown_slices(self, slice_file_names: &[String]) -> Option<Vec<usize>> {
        self.query?;

        Some(
            slice_file_names
                .iter()
                .enumerate()
                .filter(|(_, file_name)| self.matches(file_name))
                .map(|(slice_index, _)| slice_index)
                .collect(),
        )
    }

    /// How a row with this filter opens: a row shown only for a match inside it stays open.
    pub(super) fn node_open(self, default_open: bool) -> NodeOpen {
        if self.query.is_some() {
            NodeOpen::Forced
        } else {
            NodeOpen::Stored { default_open }
        }
    }

    /// A row that matches shows all of its children; one that does not is shown only when
    /// `contains_match` finds a child to show.
    fn row(self, search_text: &str, contains_match: impl FnOnce(Self) -> bool) -> Option<Self> {
        if self.query.is_none() {
            return Some(self);
        }
        if self.matches(search_text) {
            return Some(Self {
                query: None,
                ..self
            });
        }

        contains_match(self).then_some(self)
    }

    fn matches(self, search_text: &str) -> bool {
        self.query.is_some_and(|query| search_text.contains(query))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::app::ui::dicom_tree::test_support::{synthetic_index, test_index};
    use crate::dicom::DicomIndex;

    /// The rows the tree draws with `text` in the search field, one line per row, indented by
    /// level. Patient and study rows say whether they keep their stored state or are held open;
    /// series rows in the file list name the slices they list.
    fn shown_rows(index: &DicomIndex, text: &str, view_mode: DicomTreeViewMode) -> Vec<String> {
        let query = normalized_query(text);
        let tree_filter = TreeFilter::new(&query, view_mode);
        let open_text = |filter: TreeFilter<'_>| match filter.node_open(true) {
            NodeOpen::Stored { .. } => "stored",
            NodeOpen::Forced => "forced",
        };
        let mut rows = Vec::new();

        for patient in &index.patients {
            let Some(patient_filter) = tree_filter.patient(patient) else {
                continue;
            };
            rows.push(format!(
                "{} ({})",
                patient.display_name,
                open_text(patient_filter)
            ));

            for study in &patient.studies {
                let Some(study_filter) = patient_filter.study(study) else {
                    continue;
                };
                rows.push(format!(
                    "  {} ({})",
                    study.display_name,
                    open_text(study_filter)
                ));

                for series in &study.series_groups {
                    let Some(series_filter) =
                        study_filter.series(&series.search_text, &series.slice_file_names)
                    else {
                        continue;
                    };
                    let row = match view_mode {
                        DicomTreeViewMode::SeriesPreviews => format!("    {}", series.display_name),
                        DicomTreeViewMode::FileList => {
                            let slices = match series_filter.shown_slices(&series.slice_file_names)
                            {
                                Some(shown) => format!("slices {shown:?}"),
                                None => "all slices".to_owned(),
                            };
                            format!(
                                "    {} ({}, {slices})",
                                series.display_name,
                                open_text(series_filter)
                            )
                        }
                    };
                    rows.push(row);
                }
            }
        }

        rows
    }

    const BOTH_VIEWS: [DicomTreeViewMode; 2] = [
        DicomTreeViewMode::SeriesPreviews,
        DicomTreeViewMode::FileList,
    ];

    #[test]
    fn an_empty_field_shows_every_row_in_its_stored_state() {
        let index = test_index();

        for text in ["", "   "] {
            assert_eq!(
                shown_rows(&index, text, DicomTreeViewMode::FileList),
                [
                    "DOE^JANE (PID-0001) (stored)",
                    "  20240115 - Head scan (stored)",
                    "    Series 2 - Routine (stored, all slices)",
                    "    Series 3 - Bone window (stored, all slices)",
                    "ROE^RICHARD (PID-0002) (stored)",
                    "  20240302 - Brain (stored)",
                    "    Series 7 - T1 axial (stored, all slices)",
                    "    Series 8 - Flair (stored, all slices)",
                ],
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_matching_patient_name_or_id_shows_the_whole_patient() {
        let index = test_index();
        let jane = [
            "DOE^JANE (PID-0001) (stored)",
            "  20240115 - Head scan (stored)",
            "    Series 2 - Routine (stored, all slices)",
            "    Series 3 - Bone window (stored, all slices)",
        ];

        assert_eq!(
            shown_rows(&index, "jane", DicomTreeViewMode::FileList),
            jane
        );
        assert_eq!(
            shown_rows(&index, "pid-0001", DicomTreeViewMode::FileList),
            jane
        );
        assert_eq!(
            shown_rows(&index, "PID-0002", DicomTreeViewMode::SeriesPreviews),
            [
                "ROE^RICHARD (PID-0002) (stored)",
                "  20240302 - Brain (stored)",
                "    Series 7 - T1 axial",
                "    Series 8 - Flair",
            ]
        );
    }

    #[test]
    fn a_matching_study_description_or_date_opens_its_patient() {
        let index = test_index();

        assert_eq!(
            shown_rows(&index, "head", DicomTreeViewMode::FileList),
            [
                "DOE^JANE (PID-0001) (forced)",
                "  20240115 - Head scan (stored)",
                "    Series 2 - Routine (stored, all slices)",
                "    Series 3 - Bone window (stored, all slices)",
            ]
        );
        assert_eq!(
            shown_rows(&index, "20240302", DicomTreeViewMode::SeriesPreviews),
            [
                "ROE^RICHARD (PID-0002) (forced)",
                "  20240302 - Brain (stored)",
                "    Series 7 - T1 axial",
                "    Series 8 - Flair",
            ]
        );
    }

    #[test]
    fn a_matching_series_description_number_or_modality_opens_its_ancestors() {
        let index = test_index();

        for view_mode in BOTH_VIEWS {
            let flair = shown_rows(&index, "flair", view_mode);
            assert_eq!(flair.len(), 3, "{flair:?}");
            assert_eq!(flair[0], "ROE^RICHARD (PID-0002) (forced)");
            assert_eq!(flair[1], "  20240302 - Brain (forced)");
            assert!(flair[2].starts_with("    Series 8 - Flair"), "{flair:?}");

            let by_number = shown_rows(&index, "7", view_mode);
            assert_eq!(by_number.len(), 3, "{by_number:?}");
            assert!(by_number[2].starts_with("    Series 7 - T1 axial"));

            let by_modality = shown_rows(&index, "mr", view_mode);
            assert_eq!(by_modality.len(), 4, "{by_modality:?}");
            assert!(by_modality[2].starts_with("    Series 7 - T1 axial"));
            assert!(by_modality[3].starts_with("    Series 8 - Flair"));
        }
    }

    #[test]
    fn a_matching_series_lists_all_of_its_slices() {
        // No file name of the Routine series contains "routine".
        assert_eq!(
            shown_rows(&test_index(), "routine", DicomTreeViewMode::FileList),
            [
                "DOE^JANE (PID-0001) (forced)",
                "  20240115 - Head scan (forced)",
                "    Series 2 - Routine (stored, all slices)",
            ]
        );
    }

    #[test]
    fn file_names_match_only_in_the_file_list() {
        let index = test_index();

        assert_eq!(
            shown_rows(&index, "needle", DicomTreeViewMode::FileList),
            [
                "ROE^RICHARD (PID-0002) (forced)",
                "  20240302 - Brain (forced)",
                "    Series 8 - Flair (forced, slices [1])",
            ]
        );
        assert_eq!(
            shown_rows(&index, "bone_0", DicomTreeViewMode::FileList),
            [
                "DOE^JANE (PID-0001) (forced)",
                "  20240115 - Head scan (forced)",
                "    Series 3 - Bone window (forced, slices [0, 1, 2])",
            ]
        );
        assert!(shown_rows(&index, "needle", DicomTreeViewMode::SeriesPreviews).is_empty());
    }

    #[test]
    fn matching_ignores_case_and_surrounding_spaces() {
        let index = test_index();

        for view_mode in BOTH_VIEWS {
            assert_eq!(
                shown_rows(&index, "  FlAiR ", view_mode),
                shown_rows(&index, "flair", view_mode)
            );
            assert_eq!(
                shown_rows(&index, "Doe^Jane", view_mode),
                shown_rows(&index, "doe^jane", view_mode)
            );
        }
        assert_eq!(
            shown_rows(&index, "NEEDLE", DicomTreeViewMode::FileList),
            shown_rows(&index, "needle", DicomTreeViewMode::FileList)
        );
    }

    #[test]
    fn nothing_is_shown_when_nothing_matches() {
        let index = test_index();

        for view_mode in BOTH_VIEWS {
            assert!(shown_rows(&index, "no such row", view_mode).is_empty());
            // Fields are matched one at a time, never across their boundary.
            assert!(shown_rows(&index, "jane pid", view_mode).is_empty());
            assert!(
                TreeFilter::new("zzz", view_mode)
                    .patient(&index.patients[0])
                    .is_none()
            );
        }
    }

    /// Prints how long filtering a 2000-file tree takes, as the tree does on every frame, for
    /// the slowest case: one file name deep inside the last series, so every row is searched.
    #[test]
    fn filtering_a_large_tree_once_per_frame_stays_cheap() {
        // 10 patients x 2 studies x 10 series x 10 files.
        let index = synthetic_index(10, 2, 10, 10);
        let file_count: usize = index
            .patients
            .iter()
            .flat_map(|patient| &patient.studies)
            .flat_map(|study| &study.series_groups)
            .map(|series| series.slices.len())
            .sum();
        assert_eq!(file_count, 2_000);

        // The last file: its patient, study and series. Nothing. Series 5 of every study, with
        // all 10 patients and 20 studies above them.
        for (text, expected_rows) in [("p9-s1-r9-f9.dcm", 3), ("no such row", 0), ("series 5", 50)]
        {
            let start = Instant::now();
            let rows = shown_rows(&index, text, DicomTreeViewMode::FileList);
            let elapsed = start.elapsed();

            eprintln!("filtering {file_count} files for {text:?}: {elapsed:?}");
            assert_eq!(rows.len(), expected_rows, "{text:?}: {rows:?}");
        }
    }
}
