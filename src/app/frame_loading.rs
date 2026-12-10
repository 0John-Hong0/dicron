//! Prepare the initial/reopened image without blocking the UI loop.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::Duration;

use eframe::egui;

use super::DicronApp;
use super::actions::{FrameView, prepare_frame, texture_name};
use super::frame_cache::DecodedCacheEntry;
use super::state::{ReopenViewState, SliceSelection};
use super::ui::ViewerImage;
use crate::dicom::{DicomMetadata, SliceItem, read_dicom_file_with_encoding};

#[derive(Default)]
pub(in crate::app) struct FrameLoadController {
    receiver: Option<Receiver<FrameLoadMessage>>,
    request: Option<FrameLoadRequest>,
    cancel: Option<Arc<AtomicBool>>,
    phase: Option<FrameLoadPhase>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::app) enum FrameLoadPhase {
    Decoding,
    Rendering,
    PreparingDisplay,
}

impl FrameLoadPhase {
    pub(in crate::app) fn progress(self) -> f32 {
        match self {
            Self::Decoding => 0.0,
            Self::Rendering => 1.0 / 3.0,
            Self::PreparingDisplay => 2.0 / 3.0,
        }
    }

    pub(in crate::app) fn label(self) -> &'static str {
        match self {
            Self::Decoding => "Decoding image",
            Self::Rendering => "Rendering image",
            Self::PreparingDisplay => "Preparing display",
        }
    }
}

enum FrameLoadMessage {
    Progress(FrameLoadPhase),
    /// The file's tags, read before its pixels are decoded.
    Tags(Box<DicomMetadata>),
    Finished(Result<Box<ReadyFrame>, String>),
}

struct FrameLoadRequest {
    path: PathBuf,
    frame_index: u32,
    selection: SliceSelection,
    reopen_view_state: Option<ReopenViewState>,
}

struct ReadyFrame {
    entry: DecodedCacheEntry,
    view: FrameView,
}

impl FrameLoadController {
    pub(in crate::app) fn is_active(&self) -> bool {
        self.receiver.is_some()
    }

    pub(in crate::app) fn progress(&self) -> Option<FrameLoadPhase> {
        self.phase
    }

    pub(in crate::app) fn clear(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.receiver = None;
        self.request = None;
        self.phase = None;
    }
}

impl DicronApp {
    pub(in crate::app) fn start_frame_load(
        &mut self,
        context: &egui::Context,
        slice: SliceItem,
        selection: SliceSelection,
        reopen_view_state: Option<ReopenViewState>,
    ) {
        self.frame_load.clear();
        let saved_window = self.window_level_for_selection(Some(selection));
        let text_encoding = self.text_encoding;
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        self.frame_load.receiver = Some(receiver);
        self.frame_load.phase = Some(FrameLoadPhase::Decoding);
        self.frame_load.cancel = Some(Arc::clone(&cancel));
        self.frame_load.request = Some(FrameLoadRequest {
            path: slice.path.clone(),
            frame_index: slice.frame_index,
            selection,
            reopen_view_state,
        });
        let context = context.clone();
        context.request_repaint();

        thread::spawn(move || {
            let result = (|| {
                let file = read_dicom_file_with_encoding(&slice.path, text_encoding)
                    .map_err(|error| format!("Failed to open DICOM: {error:#}"))?;
                if cancel.load(Ordering::Relaxed) {
                    return Err("Image load cancelled.".to_owned());
                }
                // The tags show while the pixels decode, and stay if they cannot be.
                let _ = sender.send(FrameLoadMessage::Tags(Box::new(file.metadata.clone())));
                context.request_repaint();
                let frame = file.decode_frame(slice.frame_index);
                if cancel.load(Ordering::Relaxed) {
                    return Err("Image load cancelled.".to_owned());
                }
                let view = match &frame {
                    Ok(frame) => {
                        let _ = sender.send(FrameLoadMessage::Progress(FrameLoadPhase::Rendering));
                        context.request_repaint();
                        match prepare_frame(frame, saved_window) {
                            Ok((prepared, pixels)) => {
                                if cancel.load(Ordering::Relaxed) {
                                    return Err("Image load cancelled.".to_owned());
                                }
                                let _ = sender.send(FrameLoadMessage::Progress(
                                    FrameLoadPhase::PreparingDisplay,
                                ));
                                context.request_repaint();
                                // ColorImage conversion also scales with the image's pixel count.
                                let image = ViewerImage::upload(
                                    &context,
                                    texture_name(&slice.path),
                                    pixels,
                                );
                                FrameView::Image(prepared, image)
                            }
                            Err(error) => FrameView::render_failed(&error),
                        }
                    }
                    Err(reason) => FrameView::Undisplayable(reason.clone()),
                };
                Ok(Box::new(ReadyFrame {
                    entry: DecodedCacheEntry {
                        path: slice.path,
                        frame_index: slice.frame_index,
                        frame,
                        metadata: file.metadata,
                    },
                    view,
                }))
            })();
            if !cancel.load(Ordering::Relaxed) {
                let _ = sender.send(FrameLoadMessage::Finished(result));
                context.request_repaint();
            }
        });
    }

    pub(in crate::app) fn receive_frame_load(&mut self, context: &egui::Context) {
        let Some(receiver) = self.frame_load.receiver.take() else {
            return;
        };
        let result = loop {
            match receiver.try_recv() {
                Ok(FrameLoadMessage::Progress(phase)) => self.frame_load.phase = Some(phase),
                Ok(FrameLoadMessage::Tags(metadata)) => self.metadata.replace(*metadata),
                Ok(FrameLoadMessage::Finished(result)) => break result,
                Err(TryRecvError::Empty) => {
                    self.frame_load.receiver = Some(receiver);
                    context.request_repaint_after(Duration::from_millis(16));
                    return;
                }
                Err(TryRecvError::Disconnected) => {
                    break Err("Image load stopped unexpectedly.".to_owned());
                }
            }
        };
        let request = self.frame_load.request.take();
        self.frame_load.clear();
        let Some(request) = request else {
            return;
        };
        match result {
            Ok(ready) => {
                self.decoded_cache.insert(ready.entry);
                self.display_frame(
                    request.path,
                    request.frame_index,
                    Some(request.selection),
                    ready.view,
                );
                if let Some(state) = request.reopen_view_state {
                    self.viewport_transform = state.viewport_transform;
                }
            }
            Err(error) => {
                self.window_level
                    .by_series
                    .remove(&request.selection.series_key());
                // Nothing is selected: tags the load showed before it failed go too.
                self.metadata.clear();
                self.error_message = Some(error);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use dicom_core::{DataElement, PrimitiveValue, VR};
    use dicom_dictionary_std::{tags, uids};

    use super::*;
    use crate::app::actions::loading_tests::{
        HSV_MESSAGE, shown_detail, shown_patient_name, shown_reason, temporary_file,
        write_single_pixel_dicom, write_undecodable_dicom, write_undrawable_dicom,
    };
    use crate::dicom::build_for_file;

    #[test]
    fn pending_image_load_keeps_the_ui_poll_nonblocking_and_cancels_stale_results() {
        let context = egui::Context::default();
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut app = DicronApp {
            frame_load: FrameLoadController {
                receiver: Some(receiver),
                request: Some(FrameLoadRequest {
                    path: PathBuf::from("pending.dcm"),
                    frame_index: 0,
                    selection: SliceSelection::new(0, 0, 0, 0),
                    reopen_view_state: None,
                }),
                cancel: Some(Arc::clone(&cancel)),
                phase: Some(FrameLoadPhase::Decoding),
            },
            ..Default::default()
        };

        // No completion is available: polling must return so another UI frame can paint.
        app.receive_frame_load(&context);
        assert!(app.frame_load.is_active());
        assert_eq!(app.frame_load.progress(), Some(FrameLoadPhase::Decoding));
        assert!(app.error_message.is_none());

        sender
            .send(FrameLoadMessage::Progress(FrameLoadPhase::Rendering))
            .unwrap();
        app.receive_frame_load(&context);
        assert!(app.frame_load.is_active());
        assert_eq!(app.frame_load.progress(), Some(FrameLoadPhase::Rendering));

        app.clear_loaded_dicom_state();
        assert!(cancel.load(Ordering::Relaxed));
        assert!(!app.frame_load.is_active());
        assert_eq!(app.frame_load.progress(), None);
        assert!(
            sender
                .send(FrameLoadMessage::Finished(Err("stale failure".to_owned())))
                .is_err()
        );
        app.receive_frame_load(&context);
        assert!(app.error_message.is_none());
        assert!(app.selected_dicom_path.is_none());
    }

    fn message_kind(message: &FrameLoadMessage) -> &'static str {
        match message {
            FrameLoadMessage::Tags(_) => "tags",
            FrameLoadMessage::Progress(FrameLoadPhase::Decoding) => "decoding",
            FrameLoadMessage::Progress(FrameLoadPhase::Rendering) => "rendering",
            FrameLoadMessage::Progress(FrameLoadPhase::PreparingDisplay) => "preparing display",
            FrameLoadMessage::Finished(Ok(_)) => "finished",
            FrameLoadMessage::Finished(Err(_)) => "failed",
        }
    }

    /// The image load reads the file's tags and sends them before it decodes
    /// the pixels, and the panel shows them while the image is still on its
    /// way; the finished image then shows beside the same tags.
    #[test]
    fn the_tags_show_before_the_pixels_are_decoded() {
        let path = temporary_file("tags-first");
        write_single_pixel_dicom(&path);
        let mut object = dicom_object::open_file(&*path).unwrap();
        object.put_element(DataElement::new(
            tags::PATIENT_NAME,
            VR::PN,
            PrimitiveValue::from("Tags^First"),
        ));
        object.write_to_file(&*path).unwrap();
        let context = egui::Context::default();
        let mut app = DicronApp {
            dicom_index: Some(build_for_file(&path).unwrap()),
            ..Default::default()
        };

        app.load_preferred_slice(&context, None);
        // Stand between the load and the app, to hand it one message at a time.
        let (forward, forwarded) = mpsc::channel();
        let load = app.frame_load.receiver.replace(forwarded).unwrap();
        let first = load.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(message_kind(&first), "tags");
        forward.send(first).unwrap();
        app.receive_frame_load(&context);

        assert!(app.frame_load.is_active());
        assert_eq!(shown_patient_name(&app), Some("Tags^First"));
        assert!(app.loaded_image.is_none());

        let mut rest = Vec::new();
        loop {
            let message = load.recv_timeout(Duration::from_secs(5)).unwrap();
            rest.push(message_kind(&message));
            forward.send(message).unwrap();
            if rest.last() == Some(&"finished") {
                break;
            }
        }
        app.receive_frame_load(&context);

        assert_eq!(rest, ["rendering", "preparing display", "finished"]);
        assert!(!app.frame_load.is_active());
        assert!(app.loaded_image.is_some());
        assert_eq!(shown_patient_name(&app), Some("Tags^First"));
        assert_eq!(app.error_message, None);
    }

    /// A file opened whose pixels cannot be decoded is selected with its
    /// tags, and the viewer says why it shows no image instead of an error.
    #[test]
    fn an_opened_file_that_cannot_be_decoded_shows_its_tags_and_why() {
        let path = temporary_file("opened-hevc");
        write_undecodable_dicom(&path, uids::HEVCMP51, "Hevc^Video");
        let context = egui::Context::default();
        let mut app = DicronApp {
            dicom_index: Some(build_for_file(&path).unwrap()),
            ..Default::default()
        };

        app.load_preferred_slice(&context, None);
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.frame_load.is_active() {
            assert!(Instant::now() < deadline, "the load did not finish");
            app.receive_frame_load(&context);
            thread::sleep(Duration::from_millis(1));
        }

        assert_eq!(app.error_message, None);
        assert_eq!(app.selected_slice, Some(SliceSelection::new(0, 0, 0, 0)));
        assert_eq!(app.selected_dicom_path.as_deref(), Some(path.as_path()));
        assert_eq!(shown_patient_name(&app), Some("Hevc^Video"));
        assert_eq!(
            shown_reason(&app).as_deref(),
            Some(
                "HEVC video needs FFmpeg to play. Install FFmpeg to see it; \
                 Dicron shows its tags meanwhile."
            )
        );
        assert!(app.loaded_image.is_none());
    }

    fn finish_load(app: &mut DicronApp, context: &egui::Context) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.frame_load.is_active() {
            assert!(Instant::now() < deadline, "the load did not finish");
            app.receive_frame_load(context);
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// An opened file that decodes but cannot be drawn keeps its selection
    /// and the tags the load showed, and says why it has no image, without
    /// an error.
    #[test]
    fn an_opened_file_that_cannot_be_drawn_keeps_its_tags_and_says_why() {
        let path = temporary_file("opened-undrawable");
        write_undrawable_dicom(&path, "Hsv^Patient");
        let context = egui::Context::default();
        let mut app = DicronApp {
            dicom_index: Some(build_for_file(&path).unwrap()),
            ..Default::default()
        };

        app.load_preferred_slice(&context, None);
        finish_load(&mut app, &context);

        assert_eq!(app.error_message, None);
        assert_eq!(app.selected_slice, Some(SliceSelection::new(0, 0, 0, 0)));
        assert_eq!(app.selected_dicom_path.as_deref(), Some(path.as_path()));
        assert_eq!(shown_patient_name(&app), Some("Hsv^Patient"));
        assert!(app.loaded_image.is_none());
        assert_eq!(shown_reason(&app).as_deref(), Some(HSV_MESSAGE));
        assert!(shown_detail(&app).unwrap().contains("HSV"));
    }

    /// A file opened while the viewer is collapsed is selected with its tags
    /// at once: no image load starts and nothing is decoded. Reopened in
    /// another encoding, it keeps its selection and the view it had.
    #[test]
    fn a_file_opened_while_the_viewer_is_collapsed_shows_only_its_tags() {
        use crate::app::state::{OpenSource, ResizeSide, ViewportTransform};
        use crate::dicom::TextEncoding;

        let path = temporary_file("opened-collapsed");
        write_single_pixel_dicom(&path);
        let mut object = dicom_object::open_file(&*path).unwrap();
        object.put_element(DataElement::new(
            tags::PATIENT_NAME,
            VR::PN,
            PrimitiveValue::from("Collapsed^Open"),
        ));
        object.write_to_file(&*path).unwrap();
        let context = egui::Context::default();
        let mut app = DicronApp {
            dicom_index: Some(build_for_file(&path).unwrap()),
            open_source: Some(OpenSource::File(path.to_path_buf())),
            ..Default::default()
        };
        app.panel_layout.viewer_covered_by = Some(ResizeSide::Right);

        app.load_preferred_slice(&context, None);

        assert!(!app.frame_load.is_active());
        assert_eq!(app.selected_slice, Some(SliceSelection::new(0, 0, 0, 0)));
        assert_eq!(shown_patient_name(&app), Some("Collapsed^Open"));
        assert!(app.loaded_image.is_none());
        assert!(app.decoded_cache.peek(&path, 0).is_none());
        assert_eq!(app.error_message, None);

        let viewport = ViewportTransform {
            zoom: 2.0,
            flip_horizontal: true,
            ..Default::default()
        };
        app.viewport_transform = viewport;
        app.reopen_with_encoding(&context, TextEncoding::Auto);

        assert!(!app.frame_load.is_active());
        assert_eq!(app.selected_dicom_path.as_deref(), Some(path.as_path()));
        assert_eq!(shown_patient_name(&app), Some("Collapsed^Open"));
        assert_eq!(app.viewport_transform, viewport);
        assert!(app.loaded_image.is_none());
        assert!(app.decoded_cache.peek(&path, 0).is_none());
    }

    /// A load that stops after it showed the file's tags, its worker gone,
    /// reports the error and takes the tags away, as nothing is selected.
    #[test]
    fn a_load_that_stops_after_its_tags_takes_them_away() {
        let path = temporary_file("stopped-after-tags");
        write_single_pixel_dicom(&path);
        let mut object = dicom_object::open_file(&*path).unwrap();
        object.put_element(DataElement::new(
            tags::PATIENT_NAME,
            VR::PN,
            PrimitiveValue::from("Stopped^Load"),
        ));
        object.write_to_file(&*path).unwrap();
        let context = egui::Context::default();
        let mut app = DicronApp {
            dicom_index: Some(build_for_file(&path).unwrap()),
            ..Default::default()
        };

        app.load_preferred_slice(&context, None);
        let (forward, forwarded) = mpsc::channel();
        let load = app.frame_load.receiver.replace(forwarded).unwrap();
        forward
            .send(load.recv_timeout(Duration::from_secs(5)).unwrap())
            .unwrap();
        app.receive_frame_load(&context);
        assert_eq!(shown_patient_name(&app), Some("Stopped^Load"));
        drop(forward);
        app.receive_frame_load(&context);

        assert_eq!(
            app.error_message.as_deref(),
            Some("Image load stopped unexpectedly.")
        );
        assert!(!app.frame_load.is_active());
        assert_eq!(shown_patient_name(&app), None);
        assert!(app.metadata.curated_items.is_empty());
        assert_eq!(app.selected_dicom_path, None);
    }
}
