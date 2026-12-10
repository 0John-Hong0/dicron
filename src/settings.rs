//! Persisted local settings and remembered filesystem locations.

use std::path::{Path, PathBuf};

use eframe::egui::ThemePreference;

const SETTINGS_FILE_NAME: &str = "settings.txt";
const LEGACY_SETTINGS_FILE_NAME: &str = "dialog-dirs.txt";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DicomTreeViewMode {
    SeriesPreviews,
    FileList,
}

impl DicomTreeViewMode {
    fn from_setting(value: &str) -> Option<Self> {
        match value.trim() {
            "series_previews" => Some(Self::SeriesPreviews),
            "file_list" => Some(Self::FileList),
            _ => None,
        }
    }

    const fn setting_value(self) -> &'static str {
        match self {
            Self::SeriesPreviews => "series_previews",
            Self::FileList => "file_list",
        }
    }
}

pub(crate) struct AppSettings {
    pub(crate) open_dicom_directory: Option<PathBuf>,
    pub(crate) open_folder_directory: Option<PathBuf>,
    pub(crate) save_image_directory: Option<PathBuf>,
    /// Whether newly loaded Patient/Study/Series nodes start expanded.
    pub(crate) expand_tree_by_default: bool,
    /// Which DICOM tree presentation is shown.
    pub(crate) dicom_tree_view_mode: DicomTreeViewMode,
    /// Whether Dicron checks GitHub for a newer release when it starts.
    pub(crate) check_for_updates_on_startup: bool,
    /// Which application theme Dicron follows.
    pub(crate) theme_preference: ThemePreference,
    /// Whether the 2D viewer shows its row of tools under the viewer controls.
    pub(crate) show_viewer_tools: bool,
    /// The file `save` writes; without one, changes stay in memory.
    file_path: Option<PathBuf>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            open_dicom_directory: None,
            open_folder_directory: None,
            save_image_directory: None,
            expand_tree_by_default: true,
            dicom_tree_view_mode: DicomTreeViewMode::SeriesPreviews,
            check_for_updates_on_startup: true,
            theme_preference: ThemePreference::System,
            show_viewer_tools: true,
            file_path: None,
        }
    }
}

impl AppSettings {
    pub(crate) fn load() -> Self {
        let (mut settings, migrate_to_canonical_path) = Self::read_saved();
        settings.file_path = settings_path();
        if migrate_to_canonical_path {
            settings.save();
        }
        settings
    }

    /// The saved settings, and whether they were read from a legacy file that
    /// should move to the canonical one.
    fn read_saved() -> (Self, bool) {
        let Some((load_path, migrate_to_canonical_path)) = settings_load_path() else {
            return (Self::default(), false);
        };

        let Ok(settings_text) = std::fs::read_to_string(load_path) else {
            return (Self::default(), false);
        };

        (Self::from_text(&settings_text), migrate_to_canonical_path)
    }

    /// Settings read from and saved to `file_path`, so tests can exercise
    /// saving without touching the user's settings file.
    #[cfg(test)]
    pub(crate) fn stored_at(file_path: PathBuf) -> Self {
        let settings = std::fs::read_to_string(&file_path)
            .map_or_else(|_| Self::default(), |text| Self::from_text(&text));

        Self {
            file_path: Some(file_path),
            ..settings
        }
    }

    fn from_text(settings_text: &str) -> Self {
        let mut settings = Self::default();

        for settings_line in settings_text.lines() {
            let Some((key, value)) = settings_line.split_once('=') else {
                continue;
            };

            match key {
                "open_dicom_directory" => {
                    let directory = PathBuf::from(value);
                    if directory.is_dir() {
                        settings.open_dicom_directory = Some(directory);
                    }
                }
                "open_folder_directory" => {
                    let directory = PathBuf::from(value);
                    if directory.is_dir() {
                        settings.open_folder_directory = Some(directory);
                    }
                }
                "save_image_directory" => {
                    let directory = PathBuf::from(value);
                    if directory.is_dir() {
                        settings.save_image_directory = Some(directory);
                    }
                }
                "expand_tree_by_default" => {
                    settings.expand_tree_by_default = value.trim() != "false";
                }
                "dicom_tree_view_mode" => {
                    if let Some(view_mode) = DicomTreeViewMode::from_setting(value) {
                        settings.dicom_tree_view_mode = view_mode;
                    }
                }
                "check_for_updates_on_startup" => {
                    settings.check_for_updates_on_startup = value.trim() != "false";
                }
                "theme_preference" => {
                    if let Some(theme_preference) = parse_theme_preference(value) {
                        settings.theme_preference = theme_preference;
                    }
                }
                "show_viewer_tools" => {
                    settings.show_viewer_tools = value.trim() != "false";
                }
                _ => {}
            }
        }

        settings
    }

    pub(crate) fn set_expand_tree_by_default(&mut self, expand_tree_by_default: bool) {
        self.expand_tree_by_default = expand_tree_by_default;
        self.save();
    }

    pub(crate) fn set_dicom_tree_view_mode(&mut self, view_mode: DicomTreeViewMode) {
        self.dicom_tree_view_mode = view_mode;
        self.save();
    }

    pub(crate) fn set_check_for_updates_on_startup(&mut self, check_for_updates_on_startup: bool) {
        self.check_for_updates_on_startup = check_for_updates_on_startup;
        self.save();
    }

    pub(crate) fn set_theme_preference(&mut self, theme_preference: ThemePreference) {
        self.theme_preference = theme_preference;
        self.save();
    }

    pub(crate) fn set_show_viewer_tools(&mut self, show_viewer_tools: bool) {
        self.show_viewer_tools = show_viewer_tools;
        self.save();
    }

    pub(crate) fn remember_open_dicom_path(&mut self, selected_dicom_path: &Path) {
        if let Some(directory) = selected_dicom_path.parent().filter(|path| path.is_dir()) {
            self.open_dicom_directory = Some(directory.to_path_buf());
            self.save();
        }
    }

    pub(crate) fn remember_open_folder_path(&mut self, selected_folder_path: &Path) {
        if let Some(directory) = selected_folder_path.parent().filter(|path| path.is_dir()) {
            self.open_folder_directory = Some(directory.to_path_buf());
            self.save();
        }
    }

    pub(crate) fn remember_save_image_path(&mut self, saved_image_path: &Path) {
        if let Some(directory) = saved_image_path.parent().filter(|path| path.is_dir()) {
            self.save_image_directory = Some(directory.to_path_buf());
            self.save();
        }
    }

    fn save(&self) {
        let Some(settings_path) = &self.file_path else {
            return;
        };

        let Some(settings_directory) = settings_path.parent() else {
            return;
        };

        if std::fs::create_dir_all(settings_directory).is_err() {
            return;
        }

        let _ = std::fs::write(settings_path, self.to_text());
    }

    fn to_text(&self) -> String {
        let mut settings_text = String::new();

        push_setting_line(
            &mut settings_text,
            "open_dicom_directory",
            self.open_dicom_directory.as_deref(),
        );
        push_setting_line(
            &mut settings_text,
            "open_folder_directory",
            self.open_folder_directory.as_deref(),
        );
        push_setting_line(
            &mut settings_text,
            "save_image_directory",
            self.save_image_directory.as_deref(),
        );

        settings_text.push_str("expand_tree_by_default=");
        settings_text.push_str(if self.expand_tree_by_default {
            "true"
        } else {
            "false"
        });
        settings_text.push('\n');

        settings_text.push_str("dicom_tree_view_mode=");
        settings_text.push_str(self.dicom_tree_view_mode.setting_value());
        settings_text.push('\n');

        settings_text.push_str("check_for_updates_on_startup=");
        settings_text.push_str(if self.check_for_updates_on_startup {
            "true"
        } else {
            "false"
        });
        settings_text.push('\n');

        settings_text.push_str("theme_preference=");
        settings_text.push_str(theme_preference_value(self.theme_preference));
        settings_text.push('\n');

        settings_text.push_str("show_viewer_tools=");
        settings_text.push_str(if self.show_viewer_tools {
            "true"
        } else {
            "false"
        });
        settings_text.push('\n');

        settings_text
    }
}

fn parse_theme_preference(value: &str) -> Option<ThemePreference> {
    match value.trim() {
        "system" => Some(ThemePreference::System),
        "light" => Some(ThemePreference::Light),
        "dark" => Some(ThemePreference::Dark),
        _ => None,
    }
}

fn theme_preference_value(theme_preference: ThemePreference) -> &'static str {
    match theme_preference {
        ThemePreference::System => "system",
        ThemePreference::Light => "light",
        ThemePreference::Dark => "dark",
    }
}

/// Write a `key=value` line, but only for paths that round-trip safely through
/// this line-based, unescaped format: valid UTF-8 with no embedded newline.
/// `to_string_lossy` would silently corrupt non-UTF-8 paths, so we skip them.
fn push_setting_line(settings_text: &mut String, key: &str, directory: Option<&Path>) {
    let Some(directory) = directory else {
        return;
    };

    let Some(directory) = directory.to_str() else {
        return;
    };

    if directory.contains(['\n', '\r']) {
        return;
    }

    settings_text.push_str(key);
    settings_text.push('=');
    settings_text.push_str(directory);
    settings_text.push('\n');
}

fn settings_path() -> Option<PathBuf> {
    dirs_next::config_dir()
        .map(|config_directory| config_directory.join("dicron").join(SETTINGS_FILE_NAME))
}

fn settings_load_path() -> Option<(PathBuf, bool)> {
    let canonical_path = settings_path()?;
    select_settings_load_path(canonical_path, previous_settings_path())
}

fn select_settings_load_path(
    canonical_path: PathBuf,
    previous_path: Option<PathBuf>,
) -> Option<(PathBuf, bool)> {
    if canonical_path.is_file() {
        return Some((canonical_path, false));
    }

    let legacy_in_canonical_directory = canonical_path.with_file_name(LEGACY_SETTINGS_FILE_NAME);
    if legacy_in_canonical_directory.is_file() {
        return Some((legacy_in_canonical_directory, true));
    }

    if let Some(previous_path) = previous_path
        && previous_path.is_file()
    {
        return Some((previous_path, true));
    }

    None
}

fn previous_settings_path() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .map(|home_directory| home_directory.join(".config"))
        })
        .map(|config_directory| {
            config_directory
                .join("dicron")
                .join(LEGACY_SETTINGS_FILE_NAME)
        })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    static NEXT_TEMP_DIRECTORY: AtomicUsize = AtomicUsize::new(0);

    fn temporary_directory(label: &str) -> PathBuf {
        let sequence = NEXT_TEMP_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "dicron-settings-{label}-{}-{sequence}",
            std::process::id()
        ))
    }

    #[test]
    fn theme_preferences_round_trip_through_settings_text() {
        for theme_preference in [
            ThemePreference::System,
            ThemePreference::Light,
            ThemePreference::Dark,
        ] {
            let settings = AppSettings {
                theme_preference,
                ..Default::default()
            };
            let loaded_settings = AppSettings::from_text(&settings.to_text());

            assert_eq!(loaded_settings.theme_preference, theme_preference);
        }
    }

    #[test]
    fn missing_or_unknown_theme_preference_uses_system() {
        let missing_setting = AppSettings::from_text("expand_tree_by_default=false\n");
        let unknown_setting = AppSettings::from_text("theme_preference=sepia\n");

        assert_eq!(missing_setting.theme_preference, ThemePreference::System);
        assert_eq!(unknown_setting.theme_preference, ThemePreference::System);
    }

    #[test]
    fn dicom_tree_view_modes_round_trip_through_settings_text() {
        for dicom_tree_view_mode in [
            DicomTreeViewMode::SeriesPreviews,
            DicomTreeViewMode::FileList,
        ] {
            let settings = AppSettings {
                dicom_tree_view_mode,
                ..Default::default()
            };
            let loaded_settings = AppSettings::from_text(&settings.to_text());

            assert_eq!(loaded_settings.dicom_tree_view_mode, dicom_tree_view_mode);
        }
    }

    #[test]
    fn missing_or_unknown_dicom_tree_view_mode_uses_series_previews() {
        let missing_setting = AppSettings::from_text("expand_tree_by_default=false\n");
        let unknown_setting = AppSettings::from_text("dicom_tree_view_mode=contact_sheet\n");

        assert_eq!(
            missing_setting.dicom_tree_view_mode,
            DicomTreeViewMode::SeriesPreviews
        );
        assert_eq!(
            unknown_setting.dicom_tree_view_mode,
            DicomTreeViewMode::SeriesPreviews
        );
    }

    #[test]
    fn viewer_tools_visibility_round_trips_through_settings_text() {
        for show_viewer_tools in [true, false] {
            let settings = AppSettings {
                show_viewer_tools,
                ..Default::default()
            };
            let loaded_settings = AppSettings::from_text(&settings.to_text());

            assert_eq!(loaded_settings.show_viewer_tools, show_viewer_tools);
        }
    }

    /// Settings saved before the tools row existed show it.
    #[test]
    fn missing_viewer_tools_setting_shows_the_tools_row() {
        let missing_setting = AppSettings::from_text("theme_preference=dark\n");

        assert!(missing_setting.show_viewer_tools);
    }

    #[test]
    fn the_save_image_directory_round_trips_through_settings_text() {
        let directory = temporary_directory("save-image");
        std::fs::create_dir_all(&directory).unwrap();
        let settings = AppSettings {
            save_image_directory: Some(directory.clone()),
            ..Default::default()
        };

        let loaded_settings = AppSettings::from_text(&settings.to_text());
        assert_eq!(
            loaded_settings.save_image_directory,
            Some(directory.clone())
        );
        assert_eq!(loaded_settings.open_dicom_directory, None);
        assert_eq!(loaded_settings.open_folder_directory, None);

        std::fs::remove_dir_all(&directory).unwrap();
        let missing_directory_settings = AppSettings::from_text(&settings.to_text());
        assert_eq!(missing_directory_settings.save_image_directory, None);
    }

    #[test]
    fn canonical_settings_file_is_preferred_over_legacy_files() {
        let directory = temporary_directory("canonical");
        std::fs::create_dir_all(&directory).unwrap();
        let canonical = directory.join(SETTINGS_FILE_NAME);
        let legacy = directory.join(LEGACY_SETTINGS_FILE_NAME);
        std::fs::write(&canonical, "theme_preference=dark\n").unwrap();
        std::fs::write(&legacy, "theme_preference=light\n").unwrap();

        assert_eq!(
            select_settings_load_path(canonical.clone(), Some(legacy)),
            Some((canonical, false))
        );

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn legacy_settings_filename_is_selected_for_migration() {
        let directory = temporary_directory("legacy");
        std::fs::create_dir_all(&directory).unwrap();
        let canonical = directory.join(SETTINGS_FILE_NAME);
        let legacy = directory.join(LEGACY_SETTINGS_FILE_NAME);
        std::fs::write(&legacy, "theme_preference=light\n").unwrap();

        assert_eq!(
            select_settings_load_path(canonical, None),
            Some((legacy, true))
        );

        std::fs::remove_dir_all(directory).unwrap();
    }
}
