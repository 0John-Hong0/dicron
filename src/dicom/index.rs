//! Construction, sorting, and querying of the in-memory DICOM index.

use std::cmp::Ordering;
use std::collections::{HashMap, hash_map::Entry};
use std::path::Path;
use std::str::FromStr;

use dicom_core::{PrimitiveValue, Tag};
use dicom_dictionary_std::tags;

use super::model::{InstanceCreationTime, PatientGroup, SeriesGroup, SliceItem, StudyGroup};
use super::text_encoding::{decode_iso_2022_text, iso_2022_g1_read_as_latin_1};

/// How many frames a file whose pixel data the scan could not measure, such as
/// a deflated data set, may index. Its declared NumberOfFrames is otherwise
/// unchecked, and every frame costs an index entry.
const MAX_UNMEASURED_FRAME_COUNT: u32 = 10_000;

/// How much pixel data a file holds, which bounds how many of its declared
/// frames can exist.
pub(in crate::dicom) enum PixelDataExtent {
    /// Native pixel data with this many bytes present in the file.
    Native { byte_count: u64 },
    /// Encapsulated pixel data with this many fragments after the Basic Offset
    /// Table present in the file. Every frame starts a fragment of its own.
    Encapsulated { fragment_count: u32 },
    /// Pixel data the scan read as a stream and did not measure.
    Unmeasured,
    /// A video stream. With ffmpeg to play it, it holds the frames it
    /// declares, bounded as unmeasured pixel data is: the scan cannot count
    /// a stream's frames. Without ffmpeg, it is one item.
    VideoStream { playable: bool },
}

#[derive(Default)]
pub(in crate::dicom) struct DicomIndexBuilder {
    patients: Vec<PatientGroup>,
    patient_indices: HashMap<String, usize>,
    study_indices: HashMap<(usize, String), usize>,
    series_indices: HashMap<(usize, usize, String), usize>,
}

#[derive(Default)]
pub(in crate::dicom) struct DicomIndexMetadata {
    patient_id: Option<String>,
    patient_name: Option<String>,
    study_instance_uid: Option<String>,
    study_description: Option<String>,
    study_date: Option<String>,
    study_time: Option<String>,
    series_instance_uid: Option<String>,
    series_description: Option<String>,
    series_number: Option<i32>,
    modality: Option<String>,
    instance_number: Option<i32>,
    instance_creation_date: Option<u32>,
    instance_creation_time: Option<u64>,
    image_position_patient: Option<[f64; 3]>,
    image_orientation_patient: Option<[f64; 6]>,
    number_of_frames: Option<u32>,
    rows: Option<u32>,
    columns: Option<u32>,
    samples_per_pixel: Option<u32>,
    bits_allocated: Option<u32>,
    photometric_interpretation: Option<String>,
    /// Whether the parser read ISO 2022 G1 bytes as Latin-1, from SpecificCharacterSet.
    iso_2022_g1_read_as_latin_1: bool,
}

impl DicomIndexMetadata {
    pub(in crate::dicom) fn includes_tag(tag: Tag) -> bool {
        matches!(
            tag,
            tags::SPECIFIC_CHARACTER_SET
                | tags::PATIENT_ID
                | tags::PATIENT_NAME
                | tags::STUDY_INSTANCE_UID
                | tags::STUDY_DESCRIPTION
                | tags::STUDY_DATE
                | tags::STUDY_TIME
                | tags::SERIES_INSTANCE_UID
                | tags::SERIES_DESCRIPTION
                | tags::SERIES_NUMBER
                | tags::MODALITY
                | tags::INSTANCE_NUMBER
                | tags::INSTANCE_CREATION_DATE
                | tags::INSTANCE_CREATION_TIME
                | tags::IMAGE_POSITION_PATIENT
                | tags::IMAGE_ORIENTATION_PATIENT
                | tags::NUMBER_OF_FRAMES
                | tags::ROWS
                | tags::COLUMNS
                | tags::SAMPLES_PER_PIXEL
                | tags::BITS_ALLOCATED
                | tags::PHOTOMETRIC_INTERPRETATION
        )
    }

    pub(in crate::dicom) fn put_primitive(&mut self, tag: Tag, value: &PrimitiveValue) {
        let g1_read_as_latin_1 = self.iso_2022_g1_read_as_latin_1;
        let text_value = |value| text_value(value, g1_read_as_latin_1);
        match tag {
            // (0008,0005) comes before the text values.
            tags::SPECIFIC_CHARACTER_SET => {
                self.iso_2022_g1_read_as_latin_1 = iso_2022_g1_read_as_latin_1(&value.to_str());
            }
            tags::PATIENT_ID => self.patient_id = text_value(value),
            tags::PATIENT_NAME => self.patient_name = text_value(value),
            tags::STUDY_INSTANCE_UID => self.study_instance_uid = text_value(value),
            tags::STUDY_DESCRIPTION => self.study_description = text_value(value),
            tags::STUDY_DATE => self.study_date = text_value(value),
            tags::STUDY_TIME => self.study_time = text_value(value),
            tags::SERIES_INSTANCE_UID => self.series_instance_uid = text_value(value),
            tags::SERIES_DESCRIPTION => self.series_description = text_value(value),
            tags::SERIES_NUMBER => self.series_number = first_parsed_value(value),
            tags::MODALITY => self.modality = text_value(value),
            tags::INSTANCE_NUMBER => self.instance_number = first_parsed_value(value),
            tags::INSTANCE_CREATION_DATE => self.instance_creation_date = date_value(value),
            tags::INSTANCE_CREATION_TIME => self.instance_creation_time = time_value(value),
            tags::IMAGE_POSITION_PATIENT => self.image_position_patient = parsed_array_value(value),
            tags::IMAGE_ORIENTATION_PATIENT => {
                self.image_orientation_patient = parsed_array_value(value)
            }
            tags::NUMBER_OF_FRAMES => self.number_of_frames = first_parsed_value(value),
            tags::ROWS => self.rows = first_parsed_value(value),
            tags::COLUMNS => self.columns = first_parsed_value(value),
            tags::SAMPLES_PER_PIXEL => self.samples_per_pixel = first_parsed_value(value),
            tags::BITS_ALLOCATED => self.bits_allocated = first_parsed_value(value),
            tags::PHOTOMETRIC_INTERPRETATION => self.photometric_interpretation = text_value(value),
            _ => {}
        }
    }

    fn has_image_pixel_metadata(&self) -> bool {
        self.rows.is_some_and(|value| value > 0)
            && self.columns.is_some_and(|value| value > 0)
            && self.samples_per_pixel.is_some_and(|value| value > 0)
            && self.bits_allocated.is_some_and(|value| value > 0)
            && self.photometric_interpretation.is_some()
    }

    /// How many frames `pixel_data` can hold. Callers check
    /// `has_image_pixel_metadata` first, so every frame has a size.
    fn frame_capacity(&self, pixel_data: &PixelDataExtent) -> u32 {
        match *pixel_data {
            PixelDataExtent::Native { byte_count } => {
                // BitsAllocated 1 packs frames bit by bit without padding, so
                // the capacity is counted in bits.
                // Native YBR_FULL_422 stores four samples per pair of pixels.
                let samples_per_pixel = match (
                    self.samples_per_pixel,
                    self.photometric_interpretation.as_deref(),
                ) {
                    (Some(3), Some("YBR_FULL_422")) => Some(2),
                    (samples, _) => samples,
                };
                let bits_per_frame = [
                    self.rows,
                    self.columns,
                    samples_per_pixel,
                    self.bits_allocated,
                ]
                .into_iter()
                .map(|value| u128::from(value.unwrap_or(0)))
                .product::<u128>();
                let frame_count = u128::from(byte_count) * 8 / bits_per_frame;
                u32::try_from(frame_count).unwrap_or(u32::MAX)
            }
            PixelDataExtent::Encapsulated { fragment_count } => fragment_count,
            PixelDataExtent::Unmeasured | PixelDataExtent::VideoStream { playable: true } => {
                MAX_UNMEASURED_FRAME_COUNT
            }
            PixelDataExtent::VideoStream { playable: false } => 1,
        }
    }
}

pub(in crate::dicom) struct DicomIndexEntry {
    patient_key: String,
    patient_display_name: String,
    patient_search_text: String,
    study_key: String,
    study_display_name: String,
    study_date: Option<String>,
    study_time: Option<String>,
    study_search_text: String,
    series_key: String,
    series_display_name: String,
    series_description: Option<String>,
    series_number: Option<i32>,
    modality: Option<String>,
    series_search_text: String,
    file_path: std::path::PathBuf,
    instance_number: Option<i32>,
    instance_creation_time: Option<InstanceCreationTime>,
    sort_position: Option<f64>,
    number_of_frames: u32,
}

struct SeriesDisplayMetadata {
    display_name: String,
    description: Option<String>,
    number: Option<i32>,
    modality: Option<String>,
    search_text: String,
}

impl DicomIndexEntry {
    pub(in crate::dicom) fn from_metadata(
        file_path: &Path,
        metadata: DicomIndexMetadata,
        pixel_data: Option<PixelDataExtent>,
    ) -> Option<Self> {
        let pixel_data = pixel_data?;
        if !metadata.has_image_pixel_metadata() {
            return None;
        }
        let frame_capacity = metadata.frame_capacity(&pixel_data);

        let DicomIndexMetadata {
            patient_id,
            patient_name,
            study_instance_uid,
            study_description,
            study_date,
            study_time,
            series_instance_uid,
            series_description,
            series_number,
            modality,
            instance_number,
            instance_creation_date,
            instance_creation_time,
            image_position_patient,
            image_orientation_patient,
            number_of_frames,
            ..
        } = metadata;
        let instance_creation_time =
            instance_creation_time.map(|time_of_day| InstanceCreationTime {
                date: instance_creation_date,
                time_of_day,
            });
        let sort_position = compute_slice_sort_position_from_values(
            image_position_patient,
            image_orientation_patient,
        );
        // A frame the pixel data cannot hold is not indexed: a corrupt
        // NumberOfFrames would otherwise add millions of entries. One frame
        // stays, so a file too short for any frame still shows its error when
        // it is opened.
        let number_of_frames = number_of_frames.unwrap_or(1).min(frame_capacity).max(1);

        let patient_key = patient_id.clone().unwrap_or_else(|| {
            synthetic_patient_key(
                file_path,
                study_instance_uid.as_deref(),
                series_instance_uid.as_deref(),
            )
        });
        let study_key = study_instance_uid.clone().unwrap_or_else(|| {
            synthetic_hierarchy_key("study", file_path, series_instance_uid.as_deref())
        });
        let series_key = series_instance_uid
            .clone()
            .unwrap_or_else(|| synthetic_hierarchy_key("series", file_path, None));
        let patient_display_name =
            build_patient_display_name(patient_name.as_deref(), patient_id.as_deref());
        let study_display_name = build_study_display_name(
            study_description.as_deref(),
            study_date.as_deref(),
            study_time.as_deref(),
            study_instance_uid.as_deref(),
        );
        let series_display_name =
            build_series_display_name(series_number, series_description.as_deref());
        let patient_search_text = search_text([patient_name.as_deref(), patient_id.as_deref()]);
        let study_search_text = search_text([study_description.as_deref(), study_date.as_deref()]);
        let series_number_text = series_number.map(|series_number| series_number.to_string());
        let series_search_text = search_text([
            modality.as_deref(),
            series_description.as_deref(),
            series_number_text.as_deref(),
        ]);

        Some(Self {
            patient_key,
            patient_display_name,
            patient_search_text,
            study_key,
            study_display_name,
            study_date,
            study_time,
            study_search_text,
            series_key,
            series_display_name,
            series_description,
            series_number,
            modality,
            series_search_text,
            file_path: file_path.to_path_buf(),
            instance_number,
            instance_creation_time,
            sort_position,
            number_of_frames,
        })
    }
}

impl DicomIndexBuilder {
    pub(in crate::dicom) fn add_entry(&mut self, entry: DicomIndexEntry) {
        let DicomIndexEntry {
            patient_key,
            patient_display_name,
            patient_search_text,
            study_key,
            study_display_name,
            study_date,
            study_time,
            study_search_text,
            series_key,
            series_display_name,
            series_description,
            series_number,
            modality,
            series_search_text,
            file_path,
            instance_number,
            instance_creation_time,
            sort_position,
            number_of_frames,
        } = entry;
        let patient_index =
            self.get_or_insert_patient(patient_key, patient_display_name, patient_search_text);
        let study_index = self.get_or_insert_study(
            patient_index,
            study_key,
            study_display_name,
            study_date,
            study_time,
            study_search_text,
        );
        let series_index = self.get_or_insert_series(
            patient_index,
            study_index,
            series_key,
            SeriesDisplayMetadata {
                display_name: series_display_name,
                description: series_description,
                number: series_number,
                modality,
                search_text: series_search_text,
            },
        );

        for frame_index in 0..number_of_frames {
            let slice_display_name = build_slice_display_name(
                &file_path,
                instance_number,
                frame_index,
                number_of_frames,
            );

            self.patients[patient_index].studies[study_index].series_groups[series_index]
                .slices
                .push(SliceItem {
                    path: file_path.clone(),
                    display_name: slice_display_name,
                    frame_index,
                    instance_number,
                    instance_creation_time,
                    sort_position,
                });
        }
    }

    pub(in crate::dicom) fn into_patients(mut self) -> Vec<PatientGroup> {
        sort_index(&mut self.patients);

        // After sorting, so that each name lines up with its slice.
        for patient in &mut self.patients {
            for study in &mut patient.studies {
                for series in &mut study.series_groups {
                    series.slice_file_names = series
                        .slices
                        .iter()
                        .map(|slice| file_name_search_text(&slice.path))
                        .collect();
                }
            }
        }

        self.patients
    }

    fn get_or_insert_patient(
        &mut self,
        patient_key: String,
        display_name: String,
        search_text: String,
    ) -> usize {
        match self.patient_indices.entry(patient_key) {
            Entry::Occupied(entry) => *entry.get(),
            Entry::Vacant(entry) => {
                let index = self.patients.len();
                entry.insert(index);
                self.patients.push(PatientGroup {
                    display_name,
                    search_text,
                    studies: Vec::new(),
                });
                index
            }
        }
    }

    fn get_or_insert_study(
        &mut self,
        patient_index: usize,
        study_key: String,
        display_name: String,
        study_date: Option<String>,
        study_time: Option<String>,
        search_text: String,
    ) -> usize {
        match self.study_indices.entry((patient_index, study_key)) {
            Entry::Occupied(entry) => *entry.get(),
            Entry::Vacant(entry) => {
                let index = self.patients[patient_index].studies.len();
                entry.insert(index);
                self.patients[patient_index].studies.push(StudyGroup {
                    display_name,
                    study_date,
                    study_time,
                    search_text,
                    series_groups: Vec::new(),
                });
                index
            }
        }
    }

    fn get_or_insert_series(
        &mut self,
        patient_index: usize,
        study_index: usize,
        series_key: String,
        series_metadata: SeriesDisplayMetadata,
    ) -> usize {
        match self
            .series_indices
            .entry((patient_index, study_index, series_key))
        {
            Entry::Occupied(entry) => *entry.get(),
            Entry::Vacant(entry) => {
                let SeriesDisplayMetadata {
                    display_name,
                    description,
                    number,
                    modality,
                    search_text,
                } = series_metadata;
                let series_groups =
                    &mut self.patients[patient_index].studies[study_index].series_groups;
                let index = series_groups.len();
                entry.insert(index);
                series_groups.push(SeriesGroup {
                    display_name,
                    series_description: description,
                    series_number: number,
                    modality,
                    search_text,
                    slices: Vec::new(),
                    slice_file_names: Vec::new(),
                });
                index
            }
        }
    }
}

fn synthetic_patient_key(
    file_path: &Path,
    study_instance_uid: Option<&str>,
    series_instance_uid: Option<&str>,
) -> String {
    if let Some(study_instance_uid) = study_instance_uid {
        return synthetic_hierarchy_key("patient-study", file_path, Some(study_instance_uid));
    }
    if let Some(series_instance_uid) = series_instance_uid {
        return synthetic_hierarchy_key("patient-series", file_path, Some(series_instance_uid));
    }

    synthetic_hierarchy_key("patient", file_path, None)
}

fn synthetic_hierarchy_key(kind: &str, file_path: &Path, uid: Option<&str>) -> String {
    match uid {
        Some(uid) => format!("\u{1f}dicron-{kind}-uid:{uid}"),
        None => format!("\u{1f}dicron-{kind}-path:{}", file_path.display()),
    }
}

fn build_patient_display_name(patient_name: Option<&str>, patient_id: Option<&str>) -> String {
    match (patient_name, patient_id) {
        (Some(patient_name), Some(patient_id)) => format!("{patient_name} ({patient_id})"),
        (Some(patient_name), None) => patient_name.to_owned(),
        (None, Some(patient_id)) => patient_id.to_owned(),
        (None, None) => "Unknown Patient".to_owned(),
    }
}

fn build_study_display_name(
    study_description: Option<&str>,
    study_date: Option<&str>,
    study_time: Option<&str>,
    study_instance_uid: Option<&str>,
) -> String {
    let description = study_description.unwrap_or("Unknown Study");

    match (study_date, study_time) {
        (Some(study_date), Some(study_time)) => {
            format!("{study_date} {study_time} - {description}")
        }
        (Some(study_date), None) => format!("{study_date} - {description}"),
        _ if description == "Unknown Study" => study_instance_uid.unwrap_or(description).to_owned(),
        _ => description.to_owned(),
    }
}

fn build_series_display_name(
    series_number: Option<i32>,
    series_description: Option<&str>,
) -> String {
    let description = series_description.unwrap_or("Unknown Series");

    match series_number {
        Some(series_number) => format!("Series {series_number} - {description}"),
        None => description.to_owned(),
    }
}

/// Lower-case `fields` on separate lines. A single-line query cannot contain a line break, so it
/// never matches across two fields.
fn search_text<'a>(fields: impl IntoIterator<Item = Option<&'a str>>) -> String {
    let fields: Vec<&str> = fields.into_iter().flatten().collect();
    fields.join("\n").to_lowercase()
}

fn file_name_search_text(file_path: &Path) -> String {
    let file_name = file_path
        .file_name()
        .map(|file_name| file_name.to_string_lossy());
    search_text([file_name.as_deref()])
}

fn build_slice_display_name(
    file_path: &Path,
    instance_number: Option<i32>,
    frame_index: u32,
    number_of_frames: u32,
) -> String {
    let file_name = file_path
        .file_name()
        .and_then(|file_name| file_name.to_str())
        .unwrap_or("unknown");

    let file_label = match instance_number {
        Some(instance_number) => format!("#{instance_number} - {file_name}"),
        None => file_name.to_owned(),
    };

    if number_of_frames > 1 {
        format!(
            "{file_label} [frame {} / {number_of_frames}]",
            frame_index + 1
        )
    } else {
        file_label
    }
}

pub(in crate::dicom) fn sort_index(patients: &mut [PatientGroup]) {
    patients.sort_by(|left, right| left.display_name.cmp(&right.display_name));

    for patient in patients {
        patient.studies.sort_by(|left, right| {
            left.study_date
                .cmp(&right.study_date)
                .then_with(|| left.study_time.cmp(&right.study_time))
                .then_with(|| left.display_name.cmp(&right.display_name))
        });

        for study in &mut patient.studies {
            study.series_groups.sort_by(|left, right| {
                left.series_number
                    .unwrap_or(i32::MAX)
                    .cmp(&right.series_number.unwrap_or(i32::MAX))
                    .then_with(|| left.display_name.cmp(&right.display_name))
            });

            for series in &mut study.series_groups {
                sort_slices(&mut series.slices);
            }
        }
    }
}

fn sort_slices(slices: &mut [SliceItem]) {
    // Creation dates order the series only when every slice ordered by its
    // creation time has one. Comparing dates just where both slices carry one
    // is not a consistent order: day one 23:59 < day two 00:00 by date, but an
    // undated 12:00 would sort after the first and before the second by time.
    let compare_creation_dates = slices
        .iter()
        .filter(|slice| slice.instance_number.is_none())
        .filter_map(|slice| slice.instance_creation_time)
        .all(|creation_time| creation_time.date.is_some());
    slices.sort_by(|left, right| compare_slice_items(left, right, compare_creation_dates));
}

fn compare_slice_items(
    left: &SliceItem,
    right: &SliceItem,
    compare_creation_dates: bool,
) -> Ordering {
    let instance_order = match (left.instance_number, right.instance_number) {
        (Some(left), Some(right)) => left.cmp(&right),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => creation_order(left, compare_creation_dates)
            .cmp(&creation_order(right, compare_creation_dates)),
    };

    instance_order
        .then_with(|| compare_optional_f64(left.sort_position, right.sort_position))
        .then_with(|| left.path.cmp(&right.path))
        .then_with(|| left.frame_index.cmp(&right.frame_index))
}

/// The creation date and time a slice sorts by; slices without a creation
/// time sort after the others.
fn creation_order(slice: &SliceItem, compare_creation_dates: bool) -> (u32, u64) {
    match slice.instance_creation_time {
        Some(creation_time) => {
            let date = creation_time.date.filter(|_| compare_creation_dates);
            (date.unwrap_or(0), creation_time.time_of_day)
        }
        None => (u32::MAX, u64::MAX),
    }
}

fn compare_optional_f64(left: Option<f64>, right: Option<f64>) -> Ordering {
    match (left, right) {
        // A total order: the standard sort panics on a comparison that is not
        // one, and the scan thread with it.
        (Some(left), Some(right)) => left.total_cmp(&right),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// Where a slice sorts along its stack, or `None` when its position does not
/// give a usable number, such as `NaN` or an overflowing value; such slices
/// sort after the others, like slices without a position.
fn compute_slice_sort_position_from_values(
    position: Option<[f64; 3]>,
    orientation: Option<[f64; 6]>,
) -> Option<f64> {
    let position = position?;
    let sort_position = match orientation {
        Some(orientation) => project_onto_slice_normal(position, orientation),
        None => position[2],
    };

    sort_position.is_finite().then_some(sort_position)
}

/// Projection of an `ImagePositionPatient` point onto the slice normal
/// (`row x column` of `ImageOrientationPatient`). For axial orientation this
/// equals the raw Z; for sagittal/coronal/oblique it is the true through-plane
/// coordinate.
fn project_onto_slice_normal(position: [f64; 3], orientation: [f64; 6]) -> f64 {
    let row = [orientation[0], orientation[1], orientation[2]];
    let column = [orientation[3], orientation[4], orientation[5]];
    let normal = [
        row[1] * column[2] - row[2] * column[1],
        row[2] * column[0] - row[0] * column[2],
        row[0] * column[1] - row[1] * column[0],
    ];

    position[0] * normal[0] + position[1] * normal[1] + position[2] * normal[2]
}

fn text_value(value: &PrimitiveValue, g1_read_as_latin_1: bool) -> Option<String> {
    let raw = value.to_str();
    let value = decode_iso_2022_text(&raw, g1_read_as_latin_1)
        .trim()
        .trim_matches('\0')
        .replace('\\', ", ");
    (!value.is_empty()).then_some(value)
}

fn first_parsed_value<T>(value: &PrimitiveValue) -> Option<T>
where
    T: FromStr,
{
    value
        .to_str()
        .trim()
        .trim_matches('\0')
        .split('\\')
        .next()?
        .trim()
        .parse()
        .ok()
}

/// A date as the number `YYYYMMDD`, so that dates compare in calendar order.
/// Omitted month or day components are zero.
fn date_value(value: &PrimitiveValue) -> Option<u32> {
    let date = value.to_date().ok()?;
    Some(
        u32::from(*date.year()) * 10_000
            + u32::from(date.month().copied().unwrap_or(0)) * 100
            + u32::from(date.day().copied().unwrap_or(0)),
    )
}

fn time_value(value: &PrimitiveValue) -> Option<u64> {
    let time = value.to_time().ok()?;
    let seconds = u64::from(*time.hour()) * 3600
        + u64::from(time.minute().copied().unwrap_or(0)) * 60
        + u64::from(time.second().copied().unwrap_or(0));
    Some(seconds * 1_000_000 + u64::from(time.fraction_micro().unwrap_or(0)))
}

fn parsed_array_value<const N: usize>(value: &PrimitiveValue) -> Option<[f64; N]> {
    let raw = value.to_str();
    let mut parsed_values = raw.trim().trim_matches('\0').split('\\');
    let mut values = [0.0; N];
    for slot in &mut values {
        *slot = parsed_values.next()?.trim().parse().ok()?;
    }
    Some(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AXIAL: [f64; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    const SAGITTAL: [f64; 6] = [0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
    const CORONAL: [f64; 6] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0];

    /// Slices whose positions are not numbers must not break the sort order;
    /// mixed with instance numbers that run against the positions they used
    /// to make the standard sort panic and the folder fail to open.
    #[test]
    fn unusable_slice_positions_preserve_instance_order_and_sort_last_without_instances() {
        let slice = |index: usize, position: [f64; 3]| SliceItem {
            path: std::path::PathBuf::from(format!("{index:02}.dcm")),
            display_name: String::new(),
            frame_index: 0,
            instance_number: Some(40 - index as i32),
            instance_creation_time: None,
            sort_position: compute_slice_sort_position_from_values(Some(position), Some(AXIAL)),
        };
        let slices: Vec<SliceItem> = (0..40)
            .map(|index| {
                if index % 10 == 3 {
                    slice(index, [f64::NAN; 3])
                } else if index == 17 {
                    slice(index, [0.0, 0.0, f64::INFINITY])
                } else {
                    slice(index, [0.0, 0.0, index as f64])
                }
            })
            .collect();

        for rotation in 0..slices.len() {
            let mut sorted = slices.clone();
            sorted.rotate_left(rotation);
            sort_slices(&mut sorted);

            let names: Vec<_> = sorted
                .iter()
                .map(|slice| slice.path.to_str().unwrap().to_owned())
                .collect();
            let expected: Vec<_> = (0..40)
                .rev()
                .map(|index| format!("{index:02}.dcm"))
                .collect();
            assert_eq!(names, expected, "instance order, rotation {rotation}");

            for slice in &mut sorted {
                slice.instance_number = None;
            }
            sort_slices(&mut sorted);
            let names: Vec<_> = sorted
                .iter()
                .map(|slice| slice.path.to_str().unwrap())
                .collect();
            let unusable = ["03.dcm", "13.dcm", "17.dcm", "23.dcm", "33.dcm"];
            assert_eq!(names[35..], unusable, "spatial order, rotation {rotation}");
            assert!(names[..35].is_sorted(), "rotation {rotation}");
        }
    }

    #[test]
    fn axial_projection_is_raw_z() {
        assert_eq!(project_onto_slice_normal([10.0, 20.0, 30.0], AXIAL), 30.0);
    }

    #[test]
    fn sagittal_projection_follows_x() {
        // Sagittal slices progress along X, which raw-Z ordering would miss.
        assert_eq!(project_onto_slice_normal([5.0, 99.0, 99.0], SAGITTAL), 5.0);
    }

    #[test]
    fn coronal_projection_follows_y() {
        // Coronal normal is (0,-1,0); ordering is monotonic in Y.
        assert_eq!(project_onto_slice_normal([99.0, 7.0, 99.0], CORONAL), -7.0);
    }

    fn image_metadata() -> DicomIndexMetadata {
        DicomIndexMetadata {
            rows: Some(16),
            columns: Some(16),
            samples_per_pixel: Some(1),
            bits_allocated: Some(16),
            photometric_interpretation: Some("MONOCHROME2".to_owned()),
            ..Default::default()
        }
    }

    /// Native pixel data holding one frame of `image_metadata`.
    fn one_native_frame() -> Option<PixelDataExtent> {
        Some(PixelDataExtent::Native {
            byte_count: 16 * 16 * 2,
        })
    }

    fn add_metadata(
        index_builder: &mut DicomIndexBuilder,
        path: &Path,
        metadata: DicomIndexMetadata,
        pixel_data: Option<PixelDataExtent>,
    ) -> bool {
        let Some(entry) = DicomIndexEntry::from_metadata(path, metadata, pixel_data) else {
            return false;
        };
        index_builder.add_entry(entry);
        true
    }

    #[test]
    fn non_image_objects_do_not_become_slices() {
        let mut index_builder = DicomIndexBuilder::default();

        assert!(!add_metadata(
            &mut index_builder,
            Path::new("structure-set"),
            DicomIndexMetadata::default(),
            None,
        ));
        let patients = index_builder.into_patients();
        assert!(patients.is_empty());
    }

    #[test]
    fn compressed_multiframe_image_headers_become_slices_without_pixel_decoding() {
        let mut metadata = image_metadata();
        metadata.number_of_frames = Some(3);
        let mut index_builder = DicomIndexBuilder::default();

        assert!(add_metadata(
            &mut index_builder,
            Path::new("compressed-image"),
            metadata,
            Some(PixelDataExtent::Encapsulated { fragment_count: 3 }),
        ));
        let patients = index_builder.into_patients();
        assert_eq!(patients[0].studies[0].series_groups[0].slices.len(), 3);
    }

    /// Single-bit frames are packed without padding, so 16x16 frames take 32
    /// bytes each and a frame cut short is not indexed.
    #[test]
    fn single_bit_frames_are_bounded_by_their_packed_size() {
        let indexed_frames = |byte_count| {
            let mut metadata = image_metadata();
            metadata.bits_allocated = Some(1);
            metadata.number_of_frames = Some(3);
            let mut index_builder = DicomIndexBuilder::default();
            assert!(add_metadata(
                &mut index_builder,
                Path::new("segmentation"),
                metadata,
                Some(PixelDataExtent::Native { byte_count }),
            ));
            index_builder.into_patients()[0].studies[0].series_groups[0]
                .slices
                .len()
        };

        assert_eq!(indexed_frames(96), 3);
        assert_eq!(indexed_frames(95), 2);
    }

    /// Single-bit frames whose size is not a whole number of bytes still pack
    /// without padding: three 3x3 frames, 27 bits, fit in four bytes.
    #[test]
    fn single_bit_frames_are_not_padded_to_whole_bytes() {
        let mut metadata = image_metadata();
        metadata.rows = Some(3);
        metadata.columns = Some(3);
        metadata.bits_allocated = Some(1);
        metadata.number_of_frames = Some(3);
        let mut index_builder = DicomIndexBuilder::default();
        assert!(add_metadata(
            &mut index_builder,
            Path::new("odd-segmentation"),
            metadata,
            Some(PixelDataExtent::Native { byte_count: 4 }),
        ));

        let patients = index_builder.into_patients();

        assert_eq!(patients[0].studies[0].series_groups[0].slices.len(), 3);
    }

    /// Native 4:2:2 needs two stored bytes per pixel at eight bits per sample.
    #[test]
    fn native_ybr_full_422_frame_capacity_uses_subsampled_size() {
        let indexed_frames = |photometric: &str, byte_count| {
            let mut metadata = image_metadata();
            metadata.samples_per_pixel = Some(3);
            metadata.bits_allocated = Some(8);
            metadata.photometric_interpretation = Some(photometric.to_owned());
            metadata.number_of_frames = Some(3);
            let mut index_builder = DicomIndexBuilder::default();
            assert!(add_metadata(
                &mut index_builder,
                Path::new("color"),
                metadata,
                Some(PixelDataExtent::Native { byte_count }),
            ));
            index_builder.into_patients()[0].studies[0].series_groups[0]
                .slices
                .len()
        };

        assert_eq!(indexed_frames("YBR_FULL_422", 3 * 512), 3);
        assert_eq!(indexed_frames("YBR_FULL_422", 3 * 512 - 1), 2);
        assert_eq!(indexed_frames("YBR_FULL", 3 * 512), 2);
    }

    #[test]
    fn objects_missing_all_hierarchy_ids_do_not_merge() {
        let mut index_builder = DicomIndexBuilder::default();

        assert!(add_metadata(
            &mut index_builder,
            Path::new("first/image"),
            image_metadata(),
            one_native_frame(),
        ));
        assert!(add_metadata(
            &mut index_builder,
            Path::new("second/image"),
            image_metadata(),
            one_native_frame(),
        ));
        let patients = index_builder.into_patients();

        assert_eq!(patients.len(), 2);
        assert!(
            patients
                .iter()
                .all(|patient| patient.display_name == "Unknown Patient")
        );
        assert!(
            patients
                .iter()
                .all(|patient| patient.studies[0].display_name == "Unknown Study")
        );
        assert!(patients.iter().all(|patient| {
            patient.studies[0].series_groups[0].display_name == "Unknown Series"
        }));
    }

    #[test]
    fn complete_hierarchy_ids_keep_normal_grouping_behavior() {
        let mut index_builder = DicomIndexBuilder::default();
        let metadata = || DicomIndexMetadata {
            patient_id: Some("patient-1".to_owned()),
            study_instance_uid: Some("2.25.301".to_owned()),
            series_instance_uid: Some("2.25.302".to_owned()),
            ..image_metadata()
        };

        assert!(add_metadata(
            &mut index_builder,
            Path::new("first-image"),
            metadata(),
            one_native_frame(),
        ));
        assert!(add_metadata(
            &mut index_builder,
            Path::new("second-image"),
            metadata(),
            one_native_frame(),
        ));
        let patients = index_builder.into_patients();

        assert_eq!(patients.len(), 1);
        assert_eq!(patients[0].studies.len(), 1);
        assert_eq!(patients[0].studies[0].series_groups.len(), 1);
        assert_eq!(patients[0].studies[0].series_groups[0].slices.len(), 2);
    }

    #[test]
    fn series_without_instance_numbers_keeps_physical_slice_order() {
        let mut index_builder = DicomIndexBuilder::default();
        for (path, position) in [("a", 30.0), ("b", 10.0), ("c", 20.0)] {
            assert!(add_metadata(
                &mut index_builder,
                Path::new(path),
                DicomIndexMetadata {
                    patient_id: Some("patient-1".to_owned()),
                    study_instance_uid: Some("2.25.301".to_owned()),
                    series_instance_uid: Some("2.25.302".to_owned()),
                    image_position_patient: Some([0.0, 0.0, position]),
                    image_orientation_patient: Some(AXIAL),
                    ..image_metadata()
                },
                one_native_frame(),
            ));
        }
        let patients = index_builder.into_patients();
        let slices = &patients[0].studies[0].series_groups[0].slices;
        assert_eq!(
            slices
                .iter()
                .map(|slice| slice.path.as_path())
                .collect::<Vec<_>>(),
            [Path::new("b"), Path::new("c"), Path::new("a")]
        );
    }

    #[test]
    fn tree_search_texts_hold_the_filtered_fields_in_lower_case() {
        let mut index_builder = DicomIndexBuilder::default();
        // Added out of order, so the file names must follow the slices through sorting.
        for (path, instance_number) in [
            ("Scans/IM0003.dcm", 3),
            ("Scans/IM0001.dcm", 1),
            ("Scans/Im0002.DCM", 2),
        ] {
            assert!(add_metadata(
                &mut index_builder,
                Path::new(path),
                DicomIndexMetadata {
                    patient_id: Some("PID-0001".to_owned()),
                    patient_name: Some("DOE^Jane".to_owned()),
                    study_instance_uid: Some("2.25.301".to_owned()),
                    study_description: Some("Head CT".to_owned()),
                    study_date: Some("20240115".to_owned()),
                    study_time: Some("103000".to_owned()),
                    series_instance_uid: Some("2.25.302".to_owned()),
                    series_description: Some("Bone Window".to_owned()),
                    series_number: Some(37),
                    modality: Some("CT".to_owned()),
                    instance_number: Some(instance_number),
                    ..image_metadata()
                },
                one_native_frame(),
            ));
        }
        let patients = index_builder.into_patients();
        let patient = &patients[0];
        let study = &patient.studies[0];
        let series = &study.series_groups[0];

        for field in ["doe^jane", "pid-0001"] {
            assert!(patient.search_text.contains(field), "{field}");
        }
        for field in ["head ct", "20240115"] {
            assert!(study.search_text.contains(field), "{field}");
        }
        for field in ["ct", "bone window", "37"] {
            assert!(series.search_text.contains(field), "{field}");
        }
        assert_eq!(
            series
                .slices
                .iter()
                .map(|slice| slice.instance_number)
                .collect::<Vec<_>>(),
            [Some(1), Some(2), Some(3)]
        );
        assert_eq!(
            series.slice_file_names,
            ["im0001.dcm", "im0002.dcm", "im0003.dcm"]
        );
    }
}
