//! Scan/image-loading progress and dismissible notice, warning and error status rendering.

use std::time::{Duration, Instant};

use eframe::egui;

use crate::app::background_tasks::ScanProgress;
use crate::app::frame_loading::FrameLoadPhase;
use crate::app::volume_job::{PREPARING_GPU_MESSAGE, VolumeJobProgress, VolumeJobStage};

pub(super) fn show_loading_status(
    ui: &mut egui::Ui,
    scan_state: Option<&ScanProgress>,
    image_phase: Option<FrameLoadPhase>,
) -> Option<egui::Response> {
    let (source, progress, text) = if let Some(scan_state) = scan_state {
        let progress = if scan_state.total_file_count == 0 {
            0.0
        } else {
            scan_state.processed_file_count as f32 / scan_state.total_file_count as f32
        };
        let eta_text = estimate_scan_eta(scan_state)
            .map(format_duration)
            .unwrap_or_else(|| "calculating...".to_owned());
        (
            format!("Scanning: {}", scan_state.source_label),
            progress,
            format!(
                "Scanning {} / {} files | {} DICOM | ETA {}",
                scan_state.processed_file_count,
                scan_state.total_file_count,
                scan_state.readable_dicom_count,
                eta_text
            ),
        )
    } else if let Some(phase) = image_phase {
        (
            "Loading image".to_owned(),
            phase.progress(),
            format!("Loading image | {}…", phase.label()),
        )
    } else {
        return None;
    };

    ui.separator();
    ui.add(egui::Label::new(&source).truncate())
        .on_hover_text(source);
    Some(ui.add(egui::ProgressBar::new(progress).animate(false).text(text)))
}

/// The progress of a 3D preparation, with a Cancel button when `cancellable`.
/// Returns whether it was clicked.
pub(super) fn show_volume_build_status(
    ui: &mut egui::Ui,
    job_state: Option<&VolumeJobProgress>,
    cancellable: bool,
) -> bool {
    let Some(job_state) = job_state else {
        return false;
    };

    ui.separator();

    let (progress, text) = match job_state.stage {
        VolumeJobStage::Decoding => {
            let progress = if job_state.total_slice_count == 0 {
                0.0
            } else {
                job_state.decoded_slice_count as f32 / job_state.total_slice_count as f32
            };
            let eta_text = format_eta(estimate_eta(
                job_state.started_at,
                job_state.decoded_slice_count,
                job_state.total_slice_count,
            ));

            (
                progress,
                format!(
                    "Preparing 3D  {} / {} slices | ETA {}",
                    job_state.decoded_slice_count, job_state.total_slice_count, eta_text
                ),
            )
        }
        VolumeJobStage::Resampling => (1.0, "Preparing 3D  resampling…".to_owned()),
        VolumeJobStage::PreparingGpu => (1.0, PREPARING_GPU_MESSAGE.to_owned()),
    };

    ui.add(egui::ProgressBar::new(progress).text(text));

    cancellable
        && ui
            .button("Cancel")
            .on_hover_text("Stop preparing the 3D view")
            .clicked()
}

pub(super) fn show_error_status(ui: &mut egui::Ui, error_message: Option<&str>) -> bool {
    show_dismissible_status(ui, error_message, egui::Color32::RED, "Dismiss error")
}

/// The confirmation of a finished action, such as an export. Returns whether
/// it was dismissed.
pub(super) fn show_notice_status(ui: &mut egui::Ui, notice: Option<&str>) -> bool {
    let color = if ui.visuals().dark_mode {
        egui::Color32::LIGHT_GREEN
    } else {
        egui::Color32::DARK_GREEN
    };
    show_dismissible_status(ui, notice, color, "Dismiss")
}

fn show_dismissible_status(
    ui: &mut egui::Ui,
    message: Option<&str>,
    color: egui::Color32,
    dismiss_help: &str,
) -> bool {
    let Some(message) = message else {
        return false;
    };

    ui.separator();
    let mut dismiss = false;
    ui.horizontal(|ui| {
        if ui.button("×").on_hover_text(dismiss_help).clicked() {
            dismiss = true;
        }

        if !dismiss {
            ui.colored_label(color, message);
        }
    });

    dismiss
}

fn estimate_scan_eta(scan_state: &ScanProgress) -> Option<Duration> {
    if scan_state.processed_file_count == 0 || scan_state.total_file_count == 0 {
        return None;
    }

    let elapsed_seconds = scan_state.started_at.elapsed().as_secs_f64();
    let seconds_per_file = elapsed_seconds / scan_state.processed_file_count as f64;
    let remaining_file_count = scan_state
        .total_file_count
        .saturating_sub(scan_state.processed_file_count);

    Some(Duration::from_secs_f64(
        seconds_per_file * remaining_file_count as f64,
    ))
}

/// The time the remaining work should take at the rate observed so far.
fn estimate_eta(started_at: Instant, processed: usize, total: usize) -> Option<Duration> {
    if processed == 0 || total == 0 {
        return None;
    }

    let seconds_per_item = started_at.elapsed().as_secs_f64() / processed as f64;
    let remaining = total.saturating_sub(processed);

    Some(Duration::from_secs_f64(seconds_per_item * remaining as f64))
}

fn format_eta(eta: Option<Duration>) -> String {
    eta.map_or_else(|| "calculating...".to_owned(), format_duration)
}

fn format_duration(duration: Duration) -> String {
    let total_seconds = duration.as_secs();
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    let seconds = total_seconds % 60;

    if hours > 0 {
        format!("{hours}h {minutes}m {seconds}s")
    } else if minutes > 0 {
        format!("{minutes}m {seconds}s")
    } else {
        format!("{seconds}s")
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use eframe::egui;

    use super::{format_duration, show_error_status};

    #[test]
    fn clicking_the_error_dismiss_button_dismisses_the_error() {
        let context = egui::Context::default();
        let show = |events| {
            let mut dismissed = false;
            let output = context.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| dismissed = show_error_status(ui, Some("Could not open the file.")),
            );
            (output, dismissed)
        };

        let (output, dismissed) = show(Vec::new());
        assert!(!dismissed);
        let button = output
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) if text.galley.text() == "×" => {
                    Some(text.visual_bounding_rect().center())
                }
                _ => None,
            })
            .expect("the dismiss button is labelled ×");
        let press = |pressed| egui::Event::PointerButton {
            pos: button,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };

        assert!(!show(vec![egui::Event::PointerMoved(button), press(true)]).1);
        assert!(show(vec![press(false)]).1);
    }

    #[test]
    fn format_duration_rolls_over_to_hours() {
        assert_eq!(format_duration(Duration::from_secs(0)), "0s");
        assert_eq!(format_duration(Duration::from_secs(45)), "45s");
        assert_eq!(format_duration(Duration::from_secs(90)), "1m 30s");
        assert_eq!(format_duration(Duration::from_secs(3661)), "1h 1m 1s");
        assert_eq!(format_duration(Duration::from_secs(7200)), "2h 0m 0s");
    }
}
