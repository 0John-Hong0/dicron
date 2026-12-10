//! Video playback: the frames of the selected DICOM video, decoded by one
//! ffmpeg in the background and streamed into the decoded-frame cache a few
//! frames ahead of the one shown, for stepping forward and cine playback.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui;

use super::DicronApp;
use super::frame_cache::{DecodedCache, DecodedCacheEntry};
use super::frame_loading::FrameLoadPhase;
use super::state::{PLAYBACK_MAX_FPS, PLAYBACK_MIN_FPS, ReopenViewState, SliceSelection};
use crate::dicom::{
    DecodedFrame, DicomMetadata, FfmpegProcess, TextEncoding, UndisplayableFrame, VideoStream,
    ffmpeg_to_play, read_dicom_file_with_encoding,
};

/// How many frames past the one shown are decoded ahead of time.
const FRAMES_AHEAD: u32 = 8;
/// How far past the next frame of the running ffmpeg a wanted frame may be
/// and still be reached by decoding on; a frame farther ahead or behind
/// starts ffmpeg again at it.
const MAX_FRAMES_DECODED_ON: u32 = 16;
/// How long a new ffmpeg run has to write its first frame before a request
/// for another frame replaces it, so dragging the scrollbar across a video
/// does not start a run on every pass.
const MIN_RUN_TIME: Duration = Duration::from_millis(100);

/// A frame of a video the viewer waits for, and how to show it.
pub(in crate::app) struct VideoFrameRequest {
    pub(in crate::app) frame_index: u32,
    pub(in crate::app) selection: Option<SliceSelection>,
    pub(in crate::app) reopen_view_state: Option<ReopenViewState>,
}

/// The frame the viewer waited for, or why it cannot be shown, with its
/// file's tags. The rate of the video comes with the first frame shown of it.
pub(in crate::app) struct ReadyVideoFrame {
    request: VideoFrameRequest,
    entry: DecodedCacheEntry,
    frame_rate: Option<f64>,
}

/// The video being played, if any: at most one ffmpeg runs for it.
#[derive(Default)]
pub(in crate::app) struct VideoPlayback {
    session: Option<Session>,
}

struct Session {
    path: PathBuf,
    ffmpeg: &'static Path,
    /// Dropped, killing ffmpeg, before the video whose stream file it reads.
    playing: Playing,
    video: Video,
}

/// Where the viewer is in the video, and the ffmpeg decoding for it.
#[derive(Default)]
struct Playing {
    decoder: Option<Decoder>,
    /// The frame shown or asked for. Frames up to [`FRAMES_AHEAD`] past it
    /// are decoded.
    target: u32,
    request: Option<VideoFrameRequest>,
    /// The first frame an ffmpeg run did not reach, and why: neither it nor
    /// any later frame is asked of ffmpeg again.
    end: Option<(u32, UndisplayableFrame)>,
    /// Whether a frame of the video has been shown.
    shown: bool,
}

enum Video {
    /// The file is being read and its stream written for ffmpeg.
    Opening(Receiver<Result<OpenedVideo, String>>),
    Open(Box<OpenedVideo>),
}

struct OpenedVideo {
    stream: Result<VideoStream, UndisplayableFrame>,
    metadata: DicomMetadata,
}

/// An ffmpeg run, with the thread that reads its frames in order.
struct Decoder {
    /// Killed and reaped when dropped, which ends the reading thread.
    _process: FfmpegProcess,
    frames: Receiver<(u32, Result<DecodedFrame, UndisplayableFrame>)>,
    /// The frame this run delivers next.
    next: u32,
    started: Instant,
    delivered: bool,
}

impl VideoPlayback {
    /// The ffmpeg playing the file at `path`, if it is the video playing.
    fn ffmpeg_for(&self, path: &Path) -> Option<&'static Path> {
        self.session
            .as_ref()
            .filter(|session| session.path == path)
            .map(|session| session.ffmpeg)
    }

    /// Whether the video playing is the file at `path`.
    pub(in crate::app) fn plays(&self, path: &Path) -> bool {
        self.ffmpeg_for(path).is_some()
    }

    /// Waits for frame `request.frame_index` of the video at `path`, opening
    /// it first unless it is the video playing.
    pub(in crate::app) fn request(
        &mut self,
        context: &egui::Context,
        path: PathBuf,
        ffmpeg: &'static Path,
        text_encoding: TextEncoding,
        request: VideoFrameRequest,
    ) {
        let session = match &mut self.session {
            Some(session) if session.path == path => session,
            // Replacing a session stops its ffmpeg and removes its stream.
            other => other.insert(Session::open(context, path, ffmpeg, text_encoding)),
        };
        session.playing.target = request.frame_index;
        session.playing.request = Some(request);
        context.request_repaint();
    }

    /// The viewer shows frame `frame_index` of the file at `path`, from the
    /// cache: no frame is waited for, and decoding ahead follows it.
    pub(in crate::app) fn follow(&mut self, path: &Path, frame_index: u32) {
        if let Some(session) = self.session.as_mut().filter(|session| session.path == path) {
            session.playing.target = frame_index;
            session.playing.request = None;
        }
    }

    /// Whether the video's file is still being opened for a frame the viewer
    /// waits for.
    pub(in crate::app) fn is_opening(&self) -> bool {
        self.session.as_ref().is_some_and(|session| {
            session.playing.request.is_some() && matches!(session.video, Video::Opening(_))
        })
    }

    /// Stops ffmpeg and removes the video's stream file.
    pub(in crate::app) fn stop(&mut self) {
        self.session = None;
    }

    /// Takes in what the background work has done: decoded frames go to
    /// `cache`, ffmpeg is started or moved to where frames are missing, and
    /// the frame the viewer waits for is returned once it is ready, or the
    /// error when its file could not be read.
    pub(in crate::app) fn poll(
        &mut self,
        context: &egui::Context,
        cache: &mut DecodedCache,
    ) -> Option<Result<ReadyVideoFrame, String>> {
        let session = self.session.as_mut()?;
        if let Video::Opening(receiver) = &session.video {
            match receiver.try_recv() {
                Ok(Ok(opened)) => session.video = Video::Open(Box::new(opened)),
                Ok(Err(error)) => {
                    self.session = None;
                    return Some(Err(error));
                }
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => {
                    self.session = None;
                    return Some(Err("Video load stopped unexpectedly.".to_owned()));
                }
            }
        }
        let Video::Open(opened) = &session.video else {
            return None;
        };
        let ready = session.playing.pump(context, cache, &session.path, opened);
        // A file that could not be read whole may still be being copied: its
        // next visit reads it again.
        if ready.as_ref().is_some_and(|ready| {
            matches!(ready.entry.frame, Err(UndisplayableFrame::Unreadable(_)))
        }) {
            self.session = None;
        }
        ready.map(Ok)
    }

    #[cfg(test)]
    pub(in crate::app) fn decoder_process_id(&self) -> Option<u32> {
        let decoder = self.session.as_ref()?.playing.decoder.as_ref()?;
        Some(decoder._process.id())
    }

    #[cfg(test)]
    pub(in crate::app) fn stream_path(&self) -> Option<PathBuf> {
        match &self.session.as_ref()?.video {
            Video::Open(opened) => opened
                .stream
                .as_ref()
                .ok()
                .map(|stream| stream.stream_path().to_path_buf()),
            Video::Opening(_) => None,
        }
    }
}

impl Session {
    fn open(
        context: &egui::Context,
        path: PathBuf,
        ffmpeg: &'static Path,
        text_encoding: TextEncoding,
    ) -> Self {
        let (sender, receiver) = mpsc::channel();
        let job_path = path.clone();
        let job_context = context.clone();
        thread::spawn(move || {
            let _ = sender.send(open_video(&job_path, text_encoding, ffmpeg));
            job_context.request_repaint();
        });
        Self {
            path,
            ffmpeg,
            playing: Playing::default(),
            video: Video::Opening(receiver),
        }
    }
}

impl Playing {
    /// Keeps ffmpeg decoding the frames from the wanted one to
    /// [`FRAMES_AHEAD`] past it, and takes in those it has decoded.
    fn pump(
        &mut self,
        context: &egui::Context,
        cache: &mut DecodedCache,
        path: &Path,
        opened: &OpenedVideo,
    ) -> Option<ReadyVideoFrame> {
        let stream = match &opened.stream {
            Ok(stream) => stream,
            Err(reason) => {
                let request = self.request.take()?;
                let entry = video_entry(path, request.frame_index, Err(reason.clone()), opened);
                return Some(self.ready(request, entry, None));
            }
        };
        let wanted = self
            .request
            .as_ref()
            .map_or(self.target, |request| request.frame_index);
        let reachable = self
            .end
            .as_ref()
            .map_or(stream.frame_count(), |(end, _)| *end)
            .min(stream.frame_count());
        let ahead = wanted.saturating_add(FRAMES_AHEAD + 1).min(reachable);

        if let Some(missing) = (wanted..ahead).find(|&frame| cache.peek(path, frame).is_none()) {
            self.start_decoder_at(context, stream, missing);
        }

        let mut ready = None;
        while let Some(decoder) = &mut self.decoder
            && decoder.next < ahead
        {
            let (index, frame) = match decoder.frames.try_recv() {
                Ok(message) => message,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => (
                    decoder.next,
                    Err(UndisplayableFrame::DecodeFailed(
                        "video decoding stopped unexpectedly".to_owned(),
                    )),
                ),
            };
            match frame {
                Ok(frame) => {
                    decoder.next = index + 1;
                    decoder.delivered = true;
                    let entry = video_entry(path, index, Ok(frame), opened);
                    match self.request.take_if(|request| request.frame_index == index) {
                        Some(request) => {
                            let frame_rate = stream.frame_rate();
                            ready = Some(self.ready(request, entry, frame_rate));
                        }
                        None => cache.insert(entry),
                    }
                }
                Err(reason) => {
                    self.decoder = None;
                    self.end = Some((index, reason));
                }
            }
        }

        if ready.is_none()
            && let Some((end, reason)) = &self.end
            && let Some(request) = self.request.take_if(|request| request.frame_index >= *end)
        {
            let entry = video_entry(path, request.frame_index, Err(reason.clone()), opened);
            ready = Some(self.ready(request, entry, stream.frame_rate()));
        }
        ready
    }

    /// Starts ffmpeg at `frame`, unless the run in progress reaches it soon,
    /// or has only just started and is left to write its first frame.
    fn start_decoder_at(&mut self, context: &egui::Context, stream: &VideoStream, frame: u32) {
        if let Some(decoder) = &self.decoder {
            if decoder.next <= frame && frame - decoder.next <= MAX_FRAMES_DECODED_ON {
                return;
            }
            let running_for = decoder.started.elapsed();
            if !decoder.delivered && running_for < MIN_RUN_TIME {
                context.request_repaint_after(MIN_RUN_TIME - running_for);
                return;
            }
        }
        self.decoder = None;
        match start_decoder(context, stream, frame) {
            Ok(decoder) => self.decoder = Some(decoder),
            Err(reason) => self.end = Some((frame, reason)),
        }
    }

    /// The frame the viewer waited for, with the video's rate if it is the
    /// first frame shown of it.
    fn ready(
        &mut self,
        request: VideoFrameRequest,
        entry: DecodedCacheEntry,
        frame_rate: Option<f64>,
    ) -> ReadyVideoFrame {
        self.target = request.frame_index;
        let first = !std::mem::replace(&mut self.shown, true);
        ReadyVideoFrame {
            request,
            entry,
            frame_rate: frame_rate.filter(|_| first),
        }
    }
}

/// A frame of the video at `path`, or why it cannot be shown, with its tags.
fn video_entry(
    path: &Path,
    frame_index: u32,
    frame: Result<DecodedFrame, UndisplayableFrame>,
    opened: &OpenedVideo,
) -> DecodedCacheEntry {
    DecodedCacheEntry {
        path: path.to_path_buf(),
        frame_index,
        frame,
        metadata: opened.metadata.clone(),
    }
}

/// Reads the video's file and writes its stream for ffmpeg, measuring the
/// stream's timing, which seeking needs.
fn open_video(
    path: &Path,
    text_encoding: TextEncoding,
    ffmpeg: &Path,
) -> Result<OpenedVideo, String> {
    let file = read_dicom_file_with_encoding(path, text_encoding)
        .map_err(|error| format!("Failed to open DICOM: {error:#}"))?;
    let metadata = file.metadata.clone();
    let stream = file.open_video(ffmpeg).and_then(|mut stream| {
        stream.measure_timing()?;
        Ok(stream)
    });
    Ok(OpenedVideo { stream, metadata })
}

/// Starts ffmpeg at `first_frame`, with a thread that reads its frames one by
/// one and hands each over, waiting while the last is not taken.
fn start_decoder(
    context: &egui::Context,
    stream: &VideoStream,
    first_frame: u32,
) -> Result<Decoder, UndisplayableFrame> {
    let (process, mut frames) = stream.decode_from(first_frame)?;
    let (sender, receiver) = mpsc::sync_channel(1);
    let context = context.clone();
    thread::Builder::new()
        .name("video-frames".to_owned())
        .spawn(move || {
            loop {
                let index = frames.next_frame_index();
                let frame = frames.read_frame();
                let ended = frame.is_err();
                let delivered = sender.send((index, frame)).is_ok();
                context.request_repaint();
                if ended || !delivered {
                    break;
                }
            }
        })
        .map_err(|error| {
            UndisplayableFrame::DecodeFailed(format!("could not read the video's frames: {error}"))
        })?;
    Ok(Decoder {
        _process: process,
        frames: receiver,
        next: first_frame,
        started: Instant::now(),
        delivered: false,
    })
}

impl DicronApp {
    /// The ffmpeg that plays the file at `path`, when it is a video and
    /// ffmpeg is installed.
    pub(in crate::app) fn ffmpeg_to_play(&self, path: &Path) -> Option<&'static Path> {
        self.video.ffmpeg_for(path).or_else(|| ffmpeg_to_play(path))
    }

    /// Shows the video frame the viewer waited for once it is decoded.
    pub(in crate::app) fn receive_video_frames(&mut self, context: &egui::Context) {
        let Some(ready) = self.video.poll(context, &mut self.decoded_cache) else {
            return;
        };
        match ready {
            Ok(ReadyVideoFrame {
                request,
                entry,
                frame_rate,
            }) => {
                if let Some(frame_rate) = frame_rate {
                    self.playback.fps =
                        (frame_rate as f32).clamp(PLAYBACK_MIN_FPS, PLAYBACK_MAX_FPS);
                }
                self.show_read_frame(context, entry, request.selection);
                if let Some(state) = request.reopen_view_state {
                    self.viewport_transform = state.viewport_transform;
                }
            }
            Err(error) => self.error_message = Some(error),
        }
    }

    /// The loading step shown while a video is opened for its first frame.
    pub(in crate::app) fn video_loading_phase(&self) -> Option<FrameLoadPhase> {
        self.video.is_opening().then_some(FrameLoadPhase::Decoding)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use eframe::egui;

    use super::FRAMES_AHEAD;
    use crate::app::DicronApp;
    use crate::app::actions::loading_tests::{
        DAMAGED_MESSAGE, TemporaryFile, shown_detail, shown_patient_name, shown_reason,
        temporary_file, write_single_pixel_dicom, write_undecodable_dicom,
    };
    use crate::app::frame_loading::FrameLoadPhase;
    use crate::app::state::SliceSelection;
    use crate::dicom::video_test_support::{
        FRAME_COUNT, TestVideo, encode, frame_rgb, process_is_gone, reference_frames,
        write_video_dicom,
    };
    use crate::dicom::{build_for_file, installed_ffmpeg, use_ffmpeg_in_this_thread};

    /// The H.264 test video in a DICOM file, with ffmpeg's own decode of each
    /// frame, playing in this thread; `None`, with a note, where ffmpeg or
    /// its H.264 encoder is missing.
    fn test_video(label: &str) -> Option<(TemporaryFile, Vec<Vec<u8>>)> {
        let Some(ffmpeg) = installed_ffmpeg() else {
            eprintln!("{label}: ffmpeg is not installed; not run");
            return None;
        };
        let Some(stream) = encode(ffmpeg, TestVideo::H264Mp4) else {
            eprintln!("{label}: this ffmpeg cannot encode H.264; not run");
            return None;
        };
        let path = temporary_file(label);
        write_video_dicom(&path, TestVideo::H264Mp4, &stream, "Video^Viewer");
        use_ffmpeg_in_this_thread(Some(ffmpeg));
        Some((path, reference_frames(ffmpeg, TestVideo::H264Mp4, &stream)))
    }

    /// Runs the app's per-pass video work until `done` holds.
    fn wait_until(app: &mut DicronApp, context: &egui::Context, done: impl Fn(&DicronApp) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done(app) {
            assert!(Instant::now() < deadline, "the video did not get there");
            app.receive_video_frames(context);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// The pixels of the frame on screen.
    fn shown_rgb(app: &DicronApp) -> Vec<u8> {
        let (path, frame_index) = app.current_frame_key.as_ref().unwrap();
        let entry = app.decoded_cache.peek(path, *frame_index).unwrap();
        frame_rgb(entry.frame.as_ref().unwrap())
    }

    fn shown_frame(app: &DicronApp) -> Option<usize> {
        app.selected_slice.map(|selection| selection.slice_index)
    }

    /// A video opened is listed frame by frame and opens on its first frame
    /// with its tags and rate, while the next frames are decoded ahead.
    /// Stepping forward shows them at once; a jump far ahead and one back
    /// start ffmpeg again at the frame asked for, a jump a little ahead does
    /// not, and playback runs on through the same ffmpeg. Clearing the
    /// document stops ffmpeg and removes the stream file.
    #[test]
    fn a_video_plays_in_the_viewer() {
        let Some((path, expected)) = test_video("viewer-plays") else {
            return;
        };
        let context = egui::Context::default();
        let mut app = DicronApp {
            dicom_index: Some(build_for_file(&path).unwrap()),
            ..Default::default()
        };
        assert_eq!(app.current_slice_count(), None);
        assert_eq!(
            app.dicom_index.as_ref().unwrap().patients[0].studies[0].series_groups[0]
                .slices
                .len(),
            FRAME_COUNT as usize
        );

        app.load_preferred_slice(&context, None);
        assert_eq!(app.video_loading_phase(), Some(FrameLoadPhase::Decoding));
        assert!(app.loaded_image.is_none());
        wait_until(&mut app, &context, |app| app.loaded_image.is_some());

        assert_eq!(app.selected_slice, Some(SliceSelection::new(0, 0, 0, 0)));
        assert_eq!(app.selected_dicom_path.as_deref(), Some(path.as_path()));
        assert_eq!(shown_patient_name(&app), Some("Video^Viewer"));
        assert_eq!(app.undisplayable_frame, None);
        assert_eq!(app.error_message, None);
        assert_eq!(app.video_loading_phase(), None);
        assert_eq!(app.playback.fps, 10.0);
        assert!(app.window_level.is_available());
        assert!(!app.loaded_frame_grayscale);
        assert!(shown_rgb(&app) == expected[0]);

        wait_until(&mut app, &context, |app| {
            (1..=FRAMES_AHEAD).all(|frame| app.decoded_cache.peek(&path, frame).is_some())
        });
        let first_run = app.video.decoder_process_id().unwrap();
        app.move_selected_slice(&context, 1);
        assert_eq!(
            shown_frame(&app),
            Some(1),
            "a frame decoded ahead shows at once"
        );
        assert!(shown_rgb(&app) == expected[1]);

        // Far ahead of what is decoded: ffmpeg starts again at 28.
        assert!(app.jump_to_slice(&context, 28));
        assert_eq!(
            shown_frame(&app),
            Some(1),
            "the frame on screen stays until 28 is ready"
        );
        wait_until(&mut app, &context, |app| shown_frame(app) == Some(28));
        assert!(shown_rgb(&app) == expected[28]);
        let far_run = app.video.decoder_process_id().unwrap();
        assert_ne!(far_run, first_run);
        assert!(process_is_gone(first_run));

        // Behind it: ffmpeg starts again at 12.
        assert!(app.jump_to_slice(&context, 12));
        wait_until(&mut app, &context, |app| shown_frame(app) == Some(12));
        assert!(shown_rgb(&app) == expected[12]);
        let back_run = app.video.decoder_process_id().unwrap();
        assert_ne!(back_run, far_run);
        assert!(process_is_gone(far_run));

        // A little ahead: the same ffmpeg decodes on to it.
        assert!(app.jump_to_slice(&context, 24));
        wait_until(&mut app, &context, |app| shown_frame(app) == Some(24));
        assert!(shown_rgb(&app) == expected[24]);
        assert_eq!(app.video.decoder_process_id(), Some(back_run));

        app.start_autoplay();
        let mut shown = vec![24];
        let deadline = Instant::now() + Duration::from_secs(20);
        while shown_frame(&app) != Some(27) {
            assert!(Instant::now() < deadline, "playback did not reach frame 27");
            app.playback.last_tick = Some(Instant::now() - Duration::from_secs(1));
            app.handle_autoplay(&context);
            app.receive_video_frames(&context);
            assert_eq!(app.video.decoder_process_id(), Some(back_run));
            if shown.last() != shown_frame(&app).as_ref() {
                shown.extend(shown_frame(&app));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(shown, [24, 25, 26, 27]);
        assert!(shown_rgb(&app) == expected[27]);

        let stream_path = app.video.stream_path().unwrap();
        app.clear_loaded_dicom_state();
        assert!(process_is_gone(back_run));
        assert!(!stream_path.exists());
        use_ffmpeg_in_this_thread(None);
    }

    /// Showing another file's frame stops the video's ffmpeg and removes its
    /// stream file; going back to the video opens it again.
    #[test]
    fn another_files_frame_stops_the_video() {
        let Some((video, expected)) = test_video("viewer-switch") else {
            return;
        };
        let image = temporary_file("viewer-switch-image");
        write_single_pixel_dicom(&image);
        let mut index = build_for_file(&image).unwrap();
        index.patients[0].studies[0].series_groups[0].slices.extend(
            build_for_file(&video).unwrap().patients[0].studies[0].series_groups[0]
                .slices
                .clone(),
        );
        let context = egui::Context::default();
        let mut app = DicronApp {
            dicom_index: Some(index),
            ..Default::default()
        };

        assert!(app.load_slice_by_indices(&context, 0, 0, 0, 5));
        wait_until(&mut app, &context, |app| shown_frame(app) == Some(5));
        assert!(shown_rgb(&app) == expected[4]);
        let run = app.video.decoder_process_id().unwrap();
        let stream_path = app.video.stream_path().unwrap();

        assert!(app.load_slice_by_indices(&context, 0, 0, 0, 0));
        assert_eq!(app.selected_dicom_path.as_deref(), Some(image.as_path()));
        assert!(process_is_gone(run));
        assert!(!stream_path.exists());
        assert_eq!(app.video.decoder_process_id(), None);

        assert!(app.load_slice_by_indices(&context, 0, 0, 0, 20));
        wait_until(&mut app, &context, |app| shown_frame(app) == Some(20));
        assert!(shown_rgb(&app) == expected[19]);
        app.clear_loaded_dicom_state();
        use_ffmpeg_in_this_thread(None);
    }

    /// A video ffmpeg is installed for but whose stream is in none of the
    /// forms DICOM stores video in is listed frame by frame, and each frame
    /// shows its tags and says it seems damaged, with the reason on hover,
    /// instead of failing to open. No ffmpeg runs for it.
    #[test]
    fn a_video_that_cannot_be_played_shows_its_tags_and_why() {
        let path = temporary_file("viewer-unplayable");
        write_undecodable_dicom(
            &path,
            dicom_dictionary_std::uids::MPEG4HP41,
            "Unplayable^Video",
        );
        use_ffmpeg_in_this_thread(Some(Path::new("/nowhere/ffmpeg")));
        let context = egui::Context::default();
        let mut app = DicronApp {
            dicom_index: Some(build_for_file(&path).unwrap()),
            ..Default::default()
        };
        let message = DAMAGED_MESSAGE;
        let detail = "the video stream is in a format Dicron does not recognise";

        assert!(app.load_slice_by_indices(&context, 0, 0, 0, 0));
        wait_until(&mut app, &context, |app| app.selected_slice.is_some());
        assert_eq!(shown_reason(&app).as_deref(), Some(message));
        assert_eq!(shown_detail(&app), Some(detail));
        assert_eq!(shown_patient_name(&app), Some("Unplayable^Video"));
        assert_eq!(app.error_message, None);
        assert!(app.loaded_image.is_none());

        assert!(app.load_slice_by_indices(&context, 0, 0, 0, 60));
        wait_until(&mut app, &context, |app| shown_frame(app) == Some(60));
        assert_eq!(shown_reason(&app).as_deref(), Some(message));
        assert_eq!(shown_detail(&app), Some(detail));
        assert_eq!(app.current_slice_count(), Some(90));
        use_ffmpeg_in_this_thread(None);
    }
    /// A video whose stream is cut short shows the frames it holds, and says
    /// a frame past them seems damaged, naming the frame and, when ffmpeg
    /// gives one, its last error line on hover. An MP4 file cut short, which
    /// ffmpeg cannot read at all, says so for its first frame, with ffmpeg's
    /// error on hover.
    #[test]
    fn a_video_cut_short_says_it_seems_damaged_with_ffmpegs_error() {
        let Some(ffmpeg) = installed_ffmpeg() else {
            eprintln!("a_video_cut_short_says_it_seems_damaged: ffmpeg is not installed; not run");
            return;
        };
        use_ffmpeg_in_this_thread(Some(ffmpeg));
        let context = egui::Context::default();
        let open_cut_short = |video: TestVideo, label: &str| {
            let stream = encode(ffmpeg, video)?;
            let path = temporary_file(label);
            write_video_dicom(&path, video, &stream[..stream.len() / 2], "Cut^Short");
            let app = DicronApp {
                dicom_index: Some(build_for_file(&path).unwrap()),
                ..Default::default()
            };
            Some((app, path))
        };

        if let Some((mut app, _path)) = open_cut_short(TestVideo::Mpeg2Elementary, "cut-mpeg2") {
            assert!(app.load_slice_by_indices(&context, 0, 0, 0, 0));
            wait_until(&mut app, &context, |app| shown_frame(app) == Some(0));
            assert!(app.loaded_image.is_some());

            assert!(app.load_slice_by_indices(&context, 0, 0, 0, 25));
            wait_until(&mut app, &context, |app| shown_frame(app) == Some(25));
            assert!(app.loaded_image.is_none());
            assert_eq!(shown_reason(&app).as_deref(), Some(DAMAGED_MESSAGE));
            assert_eq!(shown_patient_name(&app), Some("Cut^Short"));
            let detail = shown_detail(&app).unwrap();
            assert!(
                detail == "the video stream ends before frame 26"
                    || detail.starts_with("FFmpeg could not decode frame 26: "),
                "{detail}"
            );
            assert_eq!(app.error_message, None);
            app.clear_loaded_dicom_state();
        }

        if let Some((mut app, _path)) = open_cut_short(TestVideo::H264Mp4, "cut-mp4") {
            assert!(app.load_slice_by_indices(&context, 0, 0, 0, 0));
            wait_until(&mut app, &context, |app| app.selected_slice.is_some());
            assert_eq!(shown_reason(&app).as_deref(), Some(DAMAGED_MESSAGE));
            let detail = shown_detail(&app).unwrap();
            assert!(
                detail.starts_with("FFmpeg cannot read the video: ")
                    && detail.contains("Invalid data found"),
                "{detail}"
            );
            assert_eq!(app.error_message, None);
            app.clear_loaded_dicom_state();
        }
        use_ffmpeg_in_this_thread(None);
    }
}
