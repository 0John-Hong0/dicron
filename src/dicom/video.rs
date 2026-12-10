//! DICOM video (MPEG-2, H.264 and HEVC), played through the ffmpeg program
//! when it is installed. Dicron compiles in no video decoder: it writes a
//! video's stream to a private temporary file and asks ffmpeg for its frames
//! as raw RGB, one frame after another, at the size the file declares.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use dicom_dictionary_std::tags;
use dicom_object::DefaultDicomObject;

use super::pixels::{
    DecodedFrame, MAX_DECODED_COLOUR_FRAME_BYTES, UndisplayableFrame, decode_rgb_frame,
    first_parsed, video_codec,
};
use super::scan::is_video_file;

#[cfg(windows)]
const FFMPEG_FILE_NAME: &str = "ffmpeg.exe";
#[cfg(not(windows))]
const FFMPEG_FILE_NAME: &str = "ffmpeg";

/// How long `ffmpeg -version` may take before the candidate is passed over.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// The longest line of ffmpeg's error output kept to say why a video failed.
const MAX_ERROR_LINE_CHARS: usize = 300;

/// The options every ffmpeg run starts with: no terminal input, errors only,
/// and no input other than a local file.
const COMMON_ARGUMENTS: [&str; 6] = [
    "-nostdin",
    "-hide_banner",
    "-loglevel",
    "error",
    "-protocol_whitelist",
    "file",
];

/// The FFmpeg executable found on PATH for this session.
/// Call [`start_ffmpeg_probe`] at launch so the UI thread finds it done.
#[cfg(not(test))]
pub(crate) fn ffmpeg() -> Option<&'static Path> {
    static FFMPEG: OnceLock<Option<PathBuf>> = OnceLock::new();
    FFMPEG.get_or_init(find_installed_ffmpeg).as_deref()
}

/// Tests play video only where they ask to, with
/// [`use_ffmpeg_in_this_thread`], so their results do not depend on whether
/// ffmpeg is installed.
#[cfg(test)]
pub(crate) fn ffmpeg() -> Option<&'static Path> {
    FFMPEG_IN_THIS_THREAD.get()
}

#[cfg(test)]
thread_local! {
    static FFMPEG_IN_THIS_THREAD: std::cell::Cell<Option<&'static Path>> =
        const { std::cell::Cell::new(None) };
}

/// Makes [`ffmpeg`] answer `ffmpeg` in the calling test's thread.
#[cfg(test)]
pub(crate) fn use_ffmpeg_in_this_thread(ffmpeg: Option<&'static Path>) {
    FFMPEG_IN_THIS_THREAD.set(ffmpeg);
}

/// The installed ffmpeg, found as the application finds it, for tests that
/// run it; `None` where it is not installed.
#[cfg(test)]
pub(crate) fn installed_ffmpeg() -> Option<&'static Path> {
    static INSTALLED: OnceLock<Option<PathBuf>> = OnceLock::new();
    let ffmpeg = INSTALLED.get_or_init(find_installed_ffmpeg).as_deref();
    assert!(
        ffmpeg.is_some() || std::env::var_os("DICRON_TEST_REQUIRE_FFMPEG").is_none(),
        "FFmpeg must be available on PATH for video integration tests"
    );
    ffmpeg
}

/// Looks for ffmpeg in the background, so that it is known before a file is
/// opened and the UI never waits for the search.
pub(crate) fn start_ffmpeg_probe() {
    let _ = thread::Builder::new()
        .name("ffmpeg-probe".to_owned())
        .spawn(|| {
            ffmpeg();
        });
}

fn find_installed_ffmpeg() -> Option<PathBuf> {
    find_ffmpeg(std::env::var_os("PATH").as_deref(), runs_as_ffmpeg)
}

/// Find the first working FFmpeg executable in the absolute PATH entries.
fn find_ffmpeg(
    path_variable: Option<&OsStr>,
    mut runs: impl FnMut(&Path) -> bool,
) -> Option<PathBuf> {
    path_variable
        .into_iter()
        .flat_map(std::env::split_paths)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join(FFMPEG_FILE_NAME))
        .filter(|candidate| candidate.is_file())
        .find(|candidate| runs(candidate))
}

/// Whether `ffmpeg -hide_banner -version` runs and succeeds within
/// [`PROBE_TIMEOUT`].
fn runs_as_ffmpeg(candidate: &Path) -> bool {
    let Ok(mut child) = ffmpeg_command(candidate)
        .args(["-hide_banner", "-version"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// A command running `ffmpeg` with no input, and on Windows no console window.
fn ffmpeg_command(ffmpeg: &Path) -> Command {
    let mut command = Command::new(ffmpeg);
    command.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// The ffmpeg that plays the file at `path`, when it is a video and ffmpeg is
/// installed. Only the file's header is read.
pub(crate) fn ffmpeg_to_play(path: &Path) -> Option<&'static Path> {
    let ffmpeg = ffmpeg()?;
    is_video_file(path).then_some(ffmpeg)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Every ffmpeg that runs, so quitting can stop them all.
static RUNNING_PROCESSES: Mutex<Vec<Weak<Mutex<Child>>>> = Mutex::new(Vec::new());
/// Set when the application quits: no ffmpeg starts after it.
static QUITTING: AtomicBool = AtomicBool::new(false);

/// A running ffmpeg. Dropping it kills and reaps the process.
pub(crate) struct FfmpegProcess(Arc<Mutex<Child>>);

impl FfmpegProcess {
    /// Runs `ffmpeg` with `arguments`, its output and errors piped back.
    fn spawn(
        ffmpeg: &Path,
        arguments: &[OsString],
    ) -> io::Result<(Self, ChildStdout, ChildStderr)> {
        // Held while the process starts, so quitting cannot miss it.
        let mut running = lock(&RUNNING_PROCESSES);
        if QUITTING.load(Ordering::Acquire) {
            return Err(io::Error::other("Dicron is quitting"));
        }
        let mut child = ffmpeg_command(ffmpeg)
            .args(arguments)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("ffmpeg's output could not be read"));
        };
        let child = Arc::new(Mutex::new(child));
        running.retain(|process| process.strong_count() > 0);
        running.push(Arc::downgrade(&child));
        Ok((Self(child), stdout, stderr))
    }

    /// Waits for the process to end on its own.
    fn wait(&self) -> io::Result<ExitStatus> {
        lock(&self.0).wait()
    }

    #[cfg(test)]
    pub(crate) fn id(&self) -> u32 {
        lock(&self.0).id()
    }
}

impl Drop for FfmpegProcess {
    fn drop(&mut self) {
        let mut child = lock(&self.0);
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Stops every ffmpeg and removes the temporary files, when the application
/// quits. No ffmpeg starts afterwards.
pub(crate) fn shut_down_video() {
    QUITTING.store(true, Ordering::Release);
    let running = std::mem::take(&mut *lock(&RUNNING_PROCESSES));
    for child in running.iter().filter_map(Weak::upgrade) {
        let mut child = lock(&child);
        let _ = child.kill();
        let _ = child.wait();
    }
    if let Some(directory) = lock(&TEMPORARY_DIRECTORY).take() {
        let _ = fs::remove_dir_all(directory.path);
    }
}

/// ffmpeg's error output, read in the background so ffmpeg never waits on
/// it, keeping its last line.
struct ErrorOutput(Option<JoinHandle<String>>);

impl ErrorOutput {
    fn collect(stderr: ChildStderr) -> Self {
        Self(
            thread::Builder::new()
                .name("ffmpeg-errors".to_owned())
                .spawn(move || last_error_line(stderr))
                .ok(),
        )
    }

    /// The last line ffmpeg wrote, once it has closed its error output.
    fn last_line(&mut self) -> String {
        self.0
            .take()
            .and_then(|reader| reader.join().ok())
            .unwrap_or_default()
    }
}

/// The last line of ffmpeg's error output, without the `[decoder @ 0x...]`
/// that names where in ffmpeg it came from.
fn last_error_line(stderr: impl Read) -> String {
    let mut last = String::new();
    for line in BufReader::new(stderr).lines() {
        let Ok(line) = line else {
            break;
        };
        let line = line.trim();
        let message = line
            .strip_prefix('[')
            .and_then(|rest| rest.split_once("] "))
            .map_or(line, |(_, message)| message.trim());
        if !message.is_empty() {
            last = message.chars().take(MAX_ERROR_LINE_CHARS).collect();
        }
    }
    last
}

/// The directory of this process's temporary streams, and how many it holds.
struct TemporaryDirectory {
    path: PathBuf,
    file_count: usize,
}

static TEMPORARY_DIRECTORY: Mutex<Option<TemporaryDirectory>> = Mutex::new(None);
static NEXT_TEMPORARY_STREAM: AtomicU64 = AtomicU64::new(0);

/// A video stream written for ffmpeg, which needs a file it can seek in. It
/// lives in a directory of this process's own that only its user can open,
/// and is removed when dropped; the directory goes with its last stream.
struct TemporaryStream {
    path: PathBuf,
}

impl TemporaryStream {
    fn create() -> io::Result<(Self, File)> {
        let mut directory = lock(&TEMPORARY_DIRECTORY);
        if QUITTING.load(Ordering::Acquire) {
            return Err(io::Error::other("Dicron is quitting"));
        }
        let directory = match &mut *directory {
            Some(directory) => directory,
            empty => empty.insert(TemporaryDirectory {
                path: create_private_directory()?,
                file_count: 0,
            }),
        };
        let path = directory.path.join(format!(
            "stream-{}",
            NEXT_TEMPORARY_STREAM.fetch_add(1, Ordering::Relaxed)
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path)?;
        directory.file_count += 1;
        Ok((Self { path }, file))
    }

    /// The stream as ffmpeg's input, named as a file whatever its path holds.
    fn url(&self) -> OsString {
        let mut url = OsString::from("file:");
        url.push(&self.path);
        url
    }
}

impl Drop for TemporaryStream {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let mut directory = lock(&TEMPORARY_DIRECTORY);
        if let Some(current) = &mut *directory
            && self.path.parent() == Some(current.path.as_path())
        {
            current.file_count -= 1;
            if current.file_count == 0 {
                let _ = fs::remove_dir(&current.path);
                *directory = None;
            }
        }
    }
}

fn create_private_directory() -> io::Result<PathBuf> {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let path = std::env::temp_dir().join(format!("dicron-video-{}-{nonce:x}", std::process::id()));
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&path)?;
    Ok(path)
}

/// How a video's stream is packaged, which names the ffmpeg demuxer for it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StreamFormat {
    Mp4,
    MpegTransportStream,
    MpegProgramStream,
    Mpeg2ElementaryStream,
    H264ElementaryStream,
    HevcElementaryStream,
}

impl StreamFormat {
    /// The format of a stream of `transfer_syntax` that starts with `start`:
    /// an MP4 file, an MPEG transport or program stream, or the codec's own
    /// elementary stream.
    fn detect(transfer_syntax: &str, start: &[u8]) -> Option<Self> {
        let codec = video_codec(transfer_syntax)?;
        if start.get(4..8) == Some(b"ftyp") {
            return Some(Self::Mp4);
        }
        // 188-byte packets, or 192 with a four-byte time code before each.
        if is_transport_stream(start, 0, 188) || is_transport_stream(start, 4, 192) {
            return Some(Self::MpegTransportStream);
        }
        if start.starts_with(&[0, 0, 1, 0xBA]) {
            return Some(Self::MpegProgramStream);
        }
        let annex_b = start.starts_with(&[0, 0, 0, 1]) || start.starts_with(&[0, 0, 1]);
        match codec {
            "MPEG-2" if start.starts_with(&[0, 0, 1, 0xB3]) => Some(Self::Mpeg2ElementaryStream),
            "H.264" if annex_b => Some(Self::H264ElementaryStream),
            "HEVC" if annex_b => Some(Self::HevcElementaryStream),
            _ => None,
        }
    }

    fn demuxer(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::MpegTransportStream => "mpegts",
            Self::MpegProgramStream => "mpeg",
            Self::Mpeg2ElementaryStream => "mpegvideo",
            Self::H264ElementaryStream => "h264",
            Self::HevcElementaryStream => "hevc",
        }
    }
}

/// Whether `start` holds the sync byte 0x47 at `offset` in every whole packet
/// of `packet_length` bytes, and holds at least one.
fn is_transport_stream(start: &[u8], offset: usize, packet_length: usize) -> bool {
    let packets = start.len().saturating_sub(offset) / packet_length;
    packets > 0 && (0..packets.min(4)).all(|packet| start[offset + packet * packet_length] == 0x47)
}

/// How many bytes of a stream are looked at to tell its format.
const FORMAT_SIGNATURE_BYTES: usize = 1024;

/// The first bytes of the stream that `fragments` hold together.
fn stream_start(fragments: &[Vec<u8>]) -> Vec<u8> {
    let mut start = Vec::with_capacity(FORMAT_SIGNATURE_BYTES);
    for fragment in fragments {
        let wanted = FORMAT_SIGNATURE_BYTES - start.len();
        start.extend_from_slice(&fragment[..fragment.len().min(wanted)]);
        if start.len() == FORMAT_SIGNATURE_BYTES {
            break;
        }
    }
    start
}

/// Writes the codec stream that the pixel data `fragments` hold, which
/// follow its Basic Offset Table, one after another.
fn write_stream(fragments: &[Vec<u8>], mut out: impl Write) -> io::Result<()> {
    for fragment in fragments {
        out.write_all(fragment)?;
    }
    out.flush()
}

/// Where an ffmpeg run starts the frames it writes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Start {
    /// At the first frame.
    Beginning,
    /// At the first frame shown at or after this time, in seconds from the
    /// start, which ffmpeg seeks to in the input.
    Seek(f64),
    /// After decoding and dropping this many frames from the start.
    Skip(u32),
}

/// The ffmpeg arguments that write the frames of `stream` from `start` as raw
/// 8-bit RGB of exactly `columns` x `rows` pixels each, every frame once.
fn decode_arguments(
    format: StreamFormat,
    stream: &OsStr,
    columns: u16,
    rows: u16,
    start: Start,
) -> Vec<OsString> {
    let mut arguments: Vec<OsString> = COMMON_ARGUMENTS.iter().map(OsString::from).collect();
    if let Start::Seek(seconds) = start {
        arguments.extend(["-ss".into(), format!("{seconds:.6}").into()]);
    }
    arguments.extend(input_arguments(format, stream));
    let scale = format!("scale={columns}:{rows}");
    let filter = match start {
        Start::Skip(frames) => format!("trim=start_frame={frames},{scale}"),
        Start::Beginning | Start::Seek(_) => scale,
    };
    arguments.extend(
        [
            "-map",
            "0:v:0",
            "-vf",
            &filter,
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
            "pipe:1",
        ]
        .map(OsString::from),
    );
    arguments
}

/// The ffmpeg arguments that list the packets of `stream` without decoding
/// them, with their times, in ffmpeg's framecrc format.
fn timing_arguments(format: StreamFormat, stream: &OsStr) -> Vec<OsString> {
    let mut arguments: Vec<OsString> = COMMON_ARGUMENTS.iter().map(OsString::from).collect();
    arguments.extend(input_arguments(format, stream));
    arguments
        .extend(["-map", "0:v:0", "-c", "copy", "-f", "framecrc", "pipe:1"].map(OsString::from));
    arguments
}

fn input_arguments(format: StreamFormat, stream: &OsStr) -> [OsString; 4] {
    [
        "-f".into(),
        format.demuxer().into(),
        "-i".into(),
        stream.to_owned(),
    ]
}

/// The times of a stream's frames, from the packets ffmpeg lists.
#[derive(Debug, PartialEq)]
struct PacketTimes {
    /// When each frame shows, in seconds from the start, in the order shown.
    seconds: Vec<f64>,
    /// The frame rate of the usual packet duration.
    rate: Option<f64>,
}

/// Reads the packet times from ffmpeg's framecrc listing of one stream: a
/// `#tb 0: num/den` time base, then a line `0, dts, pts, duration, size,
/// checksum` per packet.
fn parse_packet_times(listing: &str) -> Result<PacketTimes> {
    let mut time_base = None;
    let mut times = Vec::new();
    let mut durations = Vec::new();
    for line in listing.lines() {
        if let Some(value) = line.strip_prefix("#tb 0:") {
            let (numerator, denominator) = value
                .trim()
                .split_once('/')
                .context("ffmpeg listed an unreadable time base")?;
            time_base = Some((numerator.parse::<f64>()?, denominator.parse::<f64>()?));
            continue;
        }
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let mut fields = line.split(',').map(str::trim).skip(2);
        let (Some(pts), Some(duration)) = (fields.next(), fields.next()) else {
            anyhow::bail!("ffmpeg listed an unreadable packet: {line}");
        };
        let pts: i64 = pts.parse()?;
        let duration: i64 = duration.parse()?;
        // ffmpeg writes a missing time as the smallest i64.
        if pts != i64::MIN {
            times.push(pts);
        }
        if duration > 0 {
            durations.push(duration);
        }
    }
    let (numerator, denominator) = time_base.context("ffmpeg listed no time base")?;
    ensure!(
        numerator > 0.0 && denominator > 0.0,
        "ffmpeg listed an unusable time base"
    );
    times.sort_unstable();
    durations.sort_unstable();
    let rate = durations
        .get(durations.len() / 2)
        .map(|&duration| denominator / (numerator * duration as f64));
    Ok(PacketTimes {
        seconds: times
            .into_iter()
            .map(|time| time as f64 * numerator / denominator)
            .collect(),
        rate,
    })
}

/// The rate a video plays at, in frames per second: its Frame Time
/// (0018,1063), in milliseconds per frame, else its Cine Rate (0018,0040),
/// else its Recommended Display Frame Rate (0008,2144), else the rate of the
/// stream itself. Values that give no positive, finite rate are passed over.
fn playback_rate(
    frame_time_ms: Option<f64>,
    cine_rate: Option<f64>,
    recommended_display_rate: Option<f64>,
    stream_rate: Option<f64>,
) -> Option<f64> {
    let usable = |rate: f64| (rate.is_finite() && rate > 0.0).then_some(rate);
    frame_time_ms
        .and_then(|milliseconds| usable(1000.0 / milliseconds))
        .or_else(|| cine_rate.and_then(usable))
        .or_else(|| recommended_display_rate.and_then(usable))
        .or_else(|| stream_rate.and_then(usable))
}

/// A DICOM video ready for ffmpeg: its stream in a temporary file, and what
/// its frames are made from. Dropping it removes the file.
pub(crate) struct VideoStream {
    ffmpeg: PathBuf,
    stream: TemporaryStream,
    format: StreamFormat,
    columns: u16,
    rows: u16,
    frame_count: u32,
    /// The file's data set without its pixel data, the header of each frame.
    header: Arc<DefaultDicomObject>,
    /// The rate the file's tags give, if any.
    tagged_rate: Option<f64>,
    /// The rate of the stream itself, once measured.
    stream_rate: Option<f64>,
    /// When each frame of an MP4 file shows, once measured, to seek to it.
    frame_times: Option<Vec<f64>>,
}

impl VideoStream {
    /// Writes the video stream of `object`, a whole data set, to a temporary
    /// file. A video whose frames would be larger than the viewer decodes is
    /// refused, and one whose stream is missing or in none of the forms DICOM
    /// stores video in is damaged.
    pub(super) fn open(
        mut object: DefaultDicomObject,
        ffmpeg: &Path,
    ) -> Result<Self, UndisplayableFrame> {
        let (columns, rows) = frame_size(&object)?;
        let fragments = object
            .take(tags::PIXEL_DATA)
            .and_then(|pixel_data| pixel_data.into_value().into_fragments())
            .filter(|fragments| fragments.iter().any(|fragment| !fragment.is_empty()))
            .ok_or_else(|| {
                UndisplayableFrame::Damaged("the video has no encapsulated stream".to_owned())
            })?;
        let format =
            StreamFormat::detect(object.meta().transfer_syntax(), &stream_start(&fragments))
                .ok_or_else(|| {
                    UndisplayableFrame::Damaged(
                        "the video stream is in a format Dicron does not recognise".to_owned(),
                    )
                })?;
        let stream = TemporaryStream::create()
            .and_then(|(stream, file)| {
                write_stream(&fragments, BufWriter::new(file))?;
                Ok(stream)
            })
            .map_err(|error| {
                UndisplayableFrame::DecodeFailed(format!(
                    "could not write the video stream for FFmpeg: {error}"
                ))
            })?;
        drop(fragments);

        Ok(Self {
            ffmpeg: ffmpeg.to_path_buf(),
            stream,
            format,
            columns,
            rows,
            frame_count: first_parsed::<u32>(&object, "NumberOfFrames")
                .unwrap_or(1)
                .max(1),
            tagged_rate: playback_rate(
                first_parsed(&object, "FrameTime"),
                first_parsed(&object, "CineRate"),
                first_parsed(&object, "RecommendedDisplayFrameRate"),
                None,
            ),
            header: Arc::new(object),
            stream_rate: None,
            frame_times: None,
        })
    }

    /// Lists the stream's packets with ffmpeg, without decoding them, for the
    /// rate of the stream and, in an MP4 file, the time each frame shows,
    /// which seeking to a frame needs. A stream ffmpeg cannot read is damaged,
    /// with ffmpeg's last error line behind it.
    pub(crate) fn measure_timing(&mut self) -> Result<(), UndisplayableFrame> {
        let unreadable = |detail: String| {
            UndisplayableFrame::Damaged(if detail.is_empty() {
                "FFmpeg cannot read the video".to_owned()
            } else {
                format!("FFmpeg cannot read the video: {detail}")
            })
        };
        let arguments = timing_arguments(self.format, &self.stream.url());
        let (process, mut stdout, stderr) =
            FfmpegProcess::spawn(&self.ffmpeg, &arguments).map_err(could_not_run)?;
        let mut errors = ErrorOutput::collect(stderr);
        let mut listing = String::new();
        let read = stdout.read_to_string(&mut listing);
        let finished = process.wait();
        if read.is_err() || !finished.is_ok_and(|status| status.success()) {
            return Err(unreadable(errors.last_line()));
        }
        let times =
            parse_packet_times(&listing).map_err(|error| unreadable(format!("{error:#}")))?;
        self.stream_rate = times.rate;
        if self.format == StreamFormat::Mp4 {
            self.frame_times = Some(times.seconds);
        }
        Ok(())
    }

    pub(crate) fn frame_count(&self) -> u32 {
        self.frame_count
    }

    /// The rate the video plays at; see [`playback_rate`].
    pub(crate) fn frame_rate(&self) -> Option<f64> {
        self.tagged_rate.or(self.stream_rate)
    }

    /// Starts ffmpeg writing the frames from `first_frame` on. An MP4 file
    /// whose frame times are measured seeks to it; any other stream is
    /// decoded from its start, as only an MP4 file indexes where its frames
    /// can be decoded from.
    pub(crate) fn decode_from(
        &self,
        first_frame: u32,
    ) -> Result<(FfmpegProcess, FrameReader), UndisplayableFrame> {
        if first_frame >= self.frame_count {
            return Err(no_such_frame(first_frame));
        }
        let start = match (first_frame, &self.frame_times) {
            (0, _) => Start::Beginning,
            (frame, Some(times)) => {
                let index = frame as usize;
                match (times.get(index - 1), times.get(index)) {
                    // Halfway from the frame before: the first frame shown
                    // at or after this time is this one.
                    (Some(before), Some(time)) => Start::Seek(f64::midpoint(*before, *time)),
                    _ => return Err(stream_ends(times.len())),
                }
            }
            (frame, None) => Start::Skip(frame),
        };
        let arguments = decode_arguments(
            self.format,
            &self.stream.url(),
            self.columns,
            self.rows,
            start,
        );
        let (process, stdout, stderr) =
            FfmpegProcess::spawn(&self.ffmpeg, &arguments).map_err(could_not_run)?;
        let reader = FrameReader {
            stdout,
            errors: ErrorOutput::collect(stderr),
            header: Arc::clone(&self.header),
            frame_bytes: usize::from(self.columns) * usize::from(self.rows) * 3,
            frame_count: self.frame_count,
            next_frame: first_frame,
            ended: None,
        };
        Ok((process, reader))
    }

    #[cfg(test)]
    pub(crate) fn stream_path(&self) -> &Path {
        &self.stream.path
    }
}

/// ffmpeg did not start: nothing is known about the video.
fn could_not_run(error: io::Error) -> UndisplayableFrame {
    UndisplayableFrame::DecodeFailed(format!("could not run FFmpeg: {error}"))
}

/// A frame past the frames the video declares.
fn no_such_frame(frame: u32) -> UndisplayableFrame {
    UndisplayableFrame::Damaged(format!("the video holds no frame {}", u64::from(frame) + 1))
}

/// A frame past the end of a stream shorter than the video declares.
fn stream_ends(frame_count: usize) -> UndisplayableFrame {
    UndisplayableFrame::Damaged(format!("the video stream ends after {frame_count} frames"))
}

/// The frames an ffmpeg run writes, read one after another.
pub(crate) struct FrameReader {
    stdout: ChildStdout,
    errors: ErrorOutput,
    header: Arc<DefaultDicomObject>,
    frame_bytes: usize,
    frame_count: u32,
    next_frame: u32,
    /// Why the run gives no more frames, once it has ended.
    ended: Option<UndisplayableFrame>,
}

impl FrameReader {
    /// The index of the frame [`Self::read_frame`] reads next.
    pub(crate) fn next_frame_index(&self) -> u32 {
        self.next_frame
    }

    /// Reads the next frame. An error ends the run: neither this frame nor
    /// any later one can be read from it, and every later call says why. A
    /// stream that ends before the frames it declares, or that ffmpeg stops
    /// reading, is damaged, with ffmpeg's last error line behind it.
    pub(crate) fn read_frame(&mut self) -> Result<DecodedFrame, UndisplayableFrame> {
        if let Some(reason) = &self.ended {
            return Err(reason.clone());
        }
        let frame = self.next_frame;
        let result = if frame >= self.frame_count {
            Err(no_such_frame(frame))
        } else {
            let mut rgb = vec![0; self.frame_bytes];
            match self.stdout.read_exact(&mut rgb) {
                Ok(()) => decode_rgb_frame(&self.header, rgb, self.frame_count)
                    .map_err(|error| UndisplayableFrame::from_error(&error)),
                Err(_) => {
                    let detail = self.errors.last_line();
                    Err(UndisplayableFrame::Damaged(if detail.is_empty() {
                        format!(
                            "the video stream ends before frame {}",
                            u64::from(frame) + 1
                        )
                    } else {
                        format!(
                            "FFmpeg could not decode frame {}: {detail}",
                            u64::from(frame) + 1
                        )
                    }))
                }
            }
        };
        match &result {
            Ok(_) => self.next_frame += 1,
            Err(reason) => self.ended = Some(reason.clone()),
        }
        result
    }
}

/// The Columns and Rows of a video's frames. Either missing is damage; a
/// frame larger, as 8-bit RGB, than the viewer decodes is refused, as such a
/// frame of any image is.
fn frame_size(object: &DefaultDicomObject) -> Result<(u16, u16), UndisplayableFrame> {
    let attribute = |tag, name| {
        object
            .element(tag)
            .ok()
            .and_then(|element| element.to_int::<u16>().ok())
            .filter(|&value| value > 0)
            .ok_or_else(|| UndisplayableFrame::Damaged(format!("the video has no valid {name}")))
    };
    let columns = attribute(tags::COLUMNS, "Columns")?;
    let rows = attribute(tags::ROWS, "Rows")?;
    let bytes = u64::from(columns) * u64::from(rows) * 3;
    if bytes > MAX_DECODED_COLOUR_FRAME_BYTES {
        return Err(UndisplayableFrame::DecodeFailed(format!(
            "the video is too large to display: a frame decodes to {bytes} bytes, \
             more than the {MAX_DECODED_COLOUR_FRAME_BYTES} the viewer decodes"
        )));
    }
    Ok((columns, rows))
}

/// The first frame of the video in `object`, a whole data set, from one
/// short ffmpeg run, for its preview.
pub(super) fn first_frame(object: DefaultDicomObject, ffmpeg: &Path) -> Result<DecodedFrame> {
    let video = VideoStream::open(object, ffmpeg)?;
    let (_process, mut frames) = video.decode_from(0)?;
    Ok(frames.read_frame()?)
}

/// Tiny videos made with ffmpeg and wrapped in DICOM, for tests that play
/// them.
#[cfg(test)]
pub(crate) mod test_support {
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};

    use dicom_core::value::PixelFragmentSequence;
    use dicom_core::{DataElement, PrimitiveValue, VR};
    use dicom_dictionary_std::{tags, uids};
    use dicom_object::{DefaultDicomObject, FileDicomObject, FileMetaTableBuilder};

    use crate::dicom::{DecodedFrame, PixelProbeValue};

    pub(crate) const COLUMNS: u16 = 64;
    pub(crate) const ROWS: u16 = 48;
    pub(crate) const FRAME_COUNT: u32 = 30;
    /// 10 frames a second.
    pub(crate) const FRAME_TIME_MS: &str = "100";

    /// The kinds of stream DICOM video comes in.
    #[derive(Clone, Copy, Debug)]
    pub(crate) enum TestVideo {
        /// MPEG-2 Main Profile, an elementary stream in one fragment.
        Mpeg2Elementary,
        /// H.264 High Profile in an MP4 file, in one fragment.
        H264Mp4,
        /// HEVC Main Profile in an MPEG transport stream, split into
        /// fragments of 4 KiB.
        HevcTransportStream,
    }

    impl TestVideo {
        pub(crate) const ALL: [Self; 3] = [
            Self::Mpeg2Elementary,
            Self::H264Mp4,
            Self::HevcTransportStream,
        ];

        pub(crate) fn transfer_syntax(self) -> &'static str {
            match self {
                Self::Mpeg2Elementary => uids::MPEG2MPML,
                Self::H264Mp4 => uids::MPEG4HP41,
                Self::HevcTransportStream => uids::HEVCMP51,
            }
        }

        fn muxer(self) -> &'static str {
            match self {
                Self::Mpeg2Elementary => "mpeg2video",
                Self::H264Mp4 => "mp4",
                Self::HevcTransportStream => "mpegts",
            }
        }

        fn demuxer(self) -> &'static str {
            match self {
                Self::Mpeg2Elementary => "mpegvideo",
                Self::H264Mp4 => "mp4",
                Self::HevcTransportStream => "mpegts",
            }
        }

        fn encoder_arguments(self) -> &'static [&'static str] {
            match self {
                Self::Mpeg2Elementary => &["-c:v", "mpeg2video", "-g", "8", "-bf", "2"],
                Self::H264Mp4 => &["-c:v", "libx264", "-g", "8", "-bf", "2"],
                Self::HevcTransportStream => &[
                    "-c:v",
                    "libx265",
                    "-x265-params",
                    "log-level=error:keyint=8",
                ],
            }
        }

        fn fragment_size(self) -> usize {
            match self {
                Self::HevcTransportStream => 4096,
                Self::Mpeg2Elementary | Self::H264Mp4 => usize::MAX,
            }
        }
    }

    static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

    /// A path in the system's temporary directory, unique to the call.
    pub(crate) fn temporary_path(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "dicron-video-test-{label}-{}-{}",
            std::process::id(),
            NEXT_FILE.fetch_add(1, Ordering::Relaxed)
        ))
    }

    /// The test pattern encoded as `video`, or `None` when this ffmpeg has no
    /// encoder for it.
    pub(crate) fn encode(ffmpeg: &Path, video: TestVideo) -> Option<Vec<u8>> {
        let path = temporary_path("encoded");
        let status = Command::new(ffmpeg)
            .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
            .args(["-f", "lavfi", "-i"])
            .arg(format!("testsrc2=size={COLUMNS}x{ROWS}:rate=10"))
            .args(["-frames:v", &FRAME_COUNT.to_string(), "-pix_fmt", "yuv420p"])
            .args(video.encoder_arguments())
            .args(["-f", video.muxer()])
            .arg(&path)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let stream = std::fs::read(&path).ok();
        let _ = std::fs::remove_file(&path);
        let encoded = stream.filter(|_| status.is_ok_and(|status| status.success()));
        assert!(
            encoded.is_some() || std::env::var_os("DICRON_TEST_REQUIRE_FFMPEG").is_none(),
            "FFmpeg could not encode the {video:?} test fixture"
        );
        encoded
    }

    /// ffmpeg's own decode of `stream`, every frame as 8-bit RGB.
    pub(crate) fn reference_frames(ffmpeg: &Path, video: TestVideo, stream: &[u8]) -> Vec<Vec<u8>> {
        let path = temporary_path("reference");
        std::fs::write(&path, stream).unwrap();
        let output = Command::new(ffmpeg)
            .args(["-nostdin", "-hide_banner", "-loglevel", "error"])
            .args(["-f", video.demuxer(), "-i"])
            .arg(&path)
            .args(["-map", "0:v:0", "-vf"])
            .arg(format!("scale={COLUMNS}:{ROWS}"))
            .args([
                "-fps_mode",
                "passthrough",
                "-pix_fmt",
                "rgb24",
                "-f",
                "rawvideo",
                "pipe:1",
            ])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(output.status.success());
        output
            .stdout
            .chunks_exact(usize::from(COLUMNS) * usize::from(ROWS) * 3)
            .map(<[u8]>::to_vec)
            .collect()
    }

    /// A video data set of `stream`, in fragments as `video` stores it,
    /// declaring `frame_count` frames.
    pub(crate) fn video_object(
        transfer_syntax: &str,
        fragments: Vec<Vec<u8>>,
        frame_count: &str,
        patient_name: &str,
    ) -> DefaultDicomObject {
        let meta = FileMetaTableBuilder::new()
            .transfer_syntax(transfer_syntax)
            .media_storage_sop_class_uid(uids::VIDEO_ENDOSCOPIC_IMAGE_STORAGE)
            .media_storage_sop_instance_uid("2.25.4242")
            .build()
            .unwrap();
        let mut object = FileDicomObject::new_empty_with_meta(meta);
        for (tag, vr, value) in [
            (
                tags::SOP_CLASS_UID,
                VR::UI,
                uids::VIDEO_ENDOSCOPIC_IMAGE_STORAGE,
            ),
            (tags::SOP_INSTANCE_UID, VR::UI, "2.25.4242"),
            (tags::PATIENT_NAME, VR::PN, patient_name),
            (tags::MODALITY, VR::CS, "ES"),
            (tags::PHOTOMETRIC_INTERPRETATION, VR::CS, "YBR_PARTIAL_420"),
            (tags::NUMBER_OF_FRAMES, VR::IS, frame_count),
            (tags::FRAME_TIME, VR::DS, FRAME_TIME_MS),
        ] {
            object.put_element(DataElement::new(tag, vr, PrimitiveValue::from(value)));
        }
        for (tag, value) in [
            (tags::ROWS, ROWS),
            (tags::COLUMNS, COLUMNS),
            (tags::SAMPLES_PER_PIXEL, 3),
            (tags::PLANAR_CONFIGURATION, 0),
            (tags::BITS_ALLOCATED, 8),
            (tags::BITS_STORED, 8),
            (tags::HIGH_BIT, 7),
            (tags::PIXEL_REPRESENTATION, 0),
        ] {
            object.put_element(DataElement::new(tag, VR::US, PrimitiveValue::from(value)));
        }
        object.put_element(DataElement::new(
            tags::PIXEL_DATA,
            VR::OB,
            PixelFragmentSequence::new(Vec::<u32>::new(), fragments),
        ));
        object
    }

    /// Writes `stream`, encoded as `video`, as a DICOM file at `path`.
    pub(crate) fn write_video_dicom(
        path: &Path,
        video: TestVideo,
        stream: &[u8],
        patient_name: &str,
    ) {
        let fragments = stream
            .chunks(video.fragment_size())
            .map(<[u8]>::to_vec)
            .collect();
        video_object(
            video.transfer_syntax(),
            fragments,
            &FRAME_COUNT.to_string(),
            patient_name,
        )
        .write_to_file(path)
        .unwrap();
    }

    /// The pixels of a decoded colour frame, as 8-bit RGB.
    pub(crate) fn frame_rgb(frame: &DecodedFrame) -> Vec<u8> {
        (0..usize::from(ROWS))
            .flat_map(|y| (0..usize::from(COLUMNS)).map(move |x| (x, y)))
            .flat_map(|(x, y)| match frame.pixel_probe(x, y) {
                Some(PixelProbeValue::Rgb(rgb)) => rgb,
                other => panic!("pixel {x}, {y} is {other:?}"),
            })
            .collect()
    }

    /// Whether the process `id` has ended and been reaped. Only Linux can
    /// tell; elsewhere this holds.
    pub(crate) fn process_is_gone(id: u32) -> bool {
        if cfg!(target_os = "linux") {
            !Path::new(&format!("/proc/{id}")).exists()
        } else {
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use dicom_core::value::PixelFragmentSequence;
    use dicom_core::{DataElement, PrimitiveValue, VR};
    use dicom_dictionary_std::{tags, uids};

    use super::test_support::{
        COLUMNS, FRAME_COUNT, ROWS, TestVideo, encode, frame_rgb, process_is_gone,
        reference_frames, temporary_path, video_object, write_video_dicom,
    };
    use super::{
        PacketTimes, Start, StreamFormat, UndisplayableFrame, VideoStream, decode_arguments,
        find_ffmpeg, installed_ffmpeg, parse_packet_times, playback_rate, timing_arguments,
        write_stream,
    };
    use crate::dicom::{TextEncoding, read_dicom_file_with_encoding};

    /// A directory under the system's temporary directory holding an
    /// `ffmpeg` file, removed when dropped.
    struct FakeInstall(PathBuf);

    impl FakeInstall {
        fn new(label: &str) -> Self {
            let directory = temporary_path(label);
            std::fs::create_dir(&directory).unwrap();
            std::fs::write(directory.join(super::FFMPEG_FILE_NAME), b"").unwrap();
            Self(directory)
        }

        fn ffmpeg(&self) -> PathBuf {
            self.0.join(super::FFMPEG_FILE_NAME)
        }
    }

    impl Drop for FakeInstall {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn ffmpeg_uses_the_first_working_executable_on_path() {
        let empty = temporary_path("no-ffmpeg");
        std::fs::create_dir(&empty).unwrap();
        let broken = FakeInstall::new("broken-ffmpeg");
        let on_path = FakeInstall::new("ffmpeg-on-path");
        let path_variable = std::env::join_paths([&empty, &broken.0, &on_path.0]).unwrap();
        let mut probed = Vec::new();

        let found = find_ffmpeg(Some(&path_variable), |candidate| {
            probed.push(candidate.to_path_buf());
            candidate != broken.ffmpeg()
        });
        let found_nowhere = find_ffmpeg(None, |_| true);

        std::fs::remove_dir(&empty).unwrap();
        assert_eq!(found, Some(on_path.ffmpeg()));
        assert_eq!(probed, [broken.ffmpeg(), on_path.ffmpeg()]);
        assert_eq!(found_nowhere, None);
    }

    /// A relative PATH entry would run an `ffmpeg` from whatever directory
    /// Dicron was started in, so it is never tried.
    #[cfg(unix)]
    #[test]
    fn a_relative_path_entry_is_never_tried() {
        let install = FakeInstall::new("relative-ffmpeg");
        let working_directory = std::env::current_dir().unwrap();
        let relative = Path::new(&"../".repeat(working_directory.components().count() - 1))
            .join(install.0.strip_prefix("/").unwrap());
        assert!(relative.join("ffmpeg").is_file(), "{relative:?}");

        let found = find_ffmpeg(Some(&std::env::join_paths([&relative]).unwrap()), |_| true);

        assert_eq!(found, None);
    }

    /// The demuxer is chosen from the stream's first bytes, then from the
    /// transfer syntax for an elementary stream; a stream of no known kind,
    /// or of a transfer syntax that is not video, has none.
    #[test]
    fn the_stream_format_follows_the_stream_start_and_the_transfer_syntax() {
        let transport_stream: Vec<u8> = (0..376)
            .map(|index| if index % 188 == 0 { 0x47 } else { 1 })
            .collect();
        let m2ts: Vec<u8> = (0..384)
            .map(|index| if index % 192 == 4 { 0x47 } else { 1 })
            .collect();
        let mut broken_transport_stream = transport_stream.clone();
        broken_transport_stream[188] = 0;
        let mp4 = b"\0\0\0\x20ftypisom".to_vec();
        for (transfer_syntax, start, expected) in [
            (uids::MPEG4HP41, &mp4[..], Some(StreamFormat::Mp4)),
            (uids::MPEG2MPML, &mp4[..], Some(StreamFormat::Mp4)),
            (
                uids::HEVCMP51,
                &transport_stream[..],
                Some(StreamFormat::MpegTransportStream),
            ),
            (
                uids::MPEG4HP41BD,
                &m2ts[..],
                Some(StreamFormat::MpegTransportStream),
            ),
            (
                uids::MPEG2MPML,
                &[0, 0, 1, 0xBA, 0x44][..],
                Some(StreamFormat::MpegProgramStream),
            ),
            (
                uids::MPEG2MPHL,
                &[0, 0, 1, 0xB3, 0x16][..],
                Some(StreamFormat::Mpeg2ElementaryStream),
            ),
            (
                uids::MPEG4HP41,
                &[0, 0, 0, 1, 0x67][..],
                Some(StreamFormat::H264ElementaryStream),
            ),
            (
                uids::HEVCM10P51,
                &[0, 0, 0, 1, 0x40][..],
                Some(StreamFormat::HevcElementaryStream),
            ),
            (
                uids::MPEG4HP41,
                &[0, 0, 1, 0xB3][..],
                Some(StreamFormat::H264ElementaryStream),
            ),
            (uids::MPEG2MPML, &[0, 0, 0, 1, 0x67][..], None),
            (uids::HEVCMP51, &broken_transport_stream[..], None),
            (uids::JPEG_BASELINE8_BIT, &mp4[..], None),
        ] {
            assert_eq!(
                StreamFormat::detect(transfer_syntax, start),
                expected,
                "{transfer_syntax}: {:02X?}",
                &start[..start.len().min(8)]
            );
        }
        assert_eq!(StreamFormat::Mp4.demuxer(), "mp4");
        assert_eq!(StreamFormat::MpegTransportStream.demuxer(), "mpegts");
        assert_eq!(StreamFormat::MpegProgramStream.demuxer(), "mpeg");
        assert_eq!(StreamFormat::Mpeg2ElementaryStream.demuxer(), "mpegvideo");
        assert_eq!(StreamFormat::H264ElementaryStream.demuxer(), "h264");
        assert_eq!(StreamFormat::HevcElementaryStream.demuxer(), "hevc");
    }

    /// ffmpeg's last error line says why a run failed, without the name and
    /// address of the ffmpeg part that wrote it.
    #[test]
    fn the_last_error_line_is_kept_without_its_source() {
        let output = "[hevc @ 0x5566900b4b80] Could not find ref with POC 8\n\
            \n\
            [in#0/mpegts @ 0x55dc71a49c00] Error opening input: Invalid data found\n\
            \n";
        assert_eq!(
            super::last_error_line(output.as_bytes()),
            "Error opening input: Invalid data found"
        );
        assert_eq!(
            super::last_error_line("Conversion failed!\n".as_bytes()),
            "Conversion failed!"
        );
        assert_eq!(super::last_error_line(&b""[..]), "");
    }

    #[test]
    fn fragments_are_written_one_after_another() {
        let mut stream = Vec::new();
        write_stream(&[b"ab".to_vec(), Vec::new(), b"cde".to_vec()], &mut stream).unwrap();
        assert_eq!(stream, b"abcde");
    }

    /// The stream file holds the fragments after the Basic Offset Table,
    /// one after another, only its owner can read it, and it is removed with
    /// its directory when the video is dropped. Nothing runs ffmpeg.
    #[test]
    fn a_video_stream_file_holds_its_fragments_and_is_removed_when_dropped() {
        let fragments = vec![vec![0x47; 188], vec![0x47; 200], b"end".to_vec()];
        let mut object = video_object(uids::HEVCMP51, Vec::new(), "3", "Stream^File");
        object.put_element(DataElement::new(
            tags::PIXEL_DATA,
            VR::OB,
            PixelFragmentSequence::new(vec![0_u32, 196, 404], fragments),
        ));

        let video = VideoStream::open(object, Path::new("ffmpeg")).unwrap();
        let path = video.stream_path().to_path_buf();
        let directory = path.parent().unwrap().to_path_buf();
        let written = std::fs::read(&path).unwrap();
        #[cfg(unix)]
        let modes = {
            use std::os::unix::fs::PermissionsExt;
            (
                std::fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            )
        };
        drop(video);

        let mut expected = vec![0x47; 388];
        expected.extend_from_slice(b"end");
        assert_eq!(written, expected);
        #[cfg(unix)]
        assert_eq!(modes, (0o700, 0o600));
        assert!(!path.exists());
        // Other tests may hold streams in the same directory meanwhile.
        assert!(
            !directory.exists()
                || std::fs::read_dir(&directory).is_ok_and(
                    |mut files| files.all(|file| file.is_ok_and(|file| file.path() != path))
                )
        );
    }

    /// Frames larger than the viewer decodes are refused before anything is
    /// written, as such frames of any image are. A stream of none of the
    /// forms DICOM stores video in, or no stream at all, is damaged.
    #[test]
    fn oversized_unrecognised_and_missing_streams_are_refused() {
        let mut oversized = video_object(
            uids::MPEG4HP41,
            vec![b"\0\0\0\x20ftypisom".to_vec()],
            "1",
            "Large^Video",
        );
        for tag in [tags::ROWS, tags::COLUMNS] {
            oversized.put_element(DataElement::new(
                tag,
                VR::US,
                PrimitiveValue::from(65_535_u16),
            ));
        }
        let unrecognised = video_object(
            uids::MPEG4HP41,
            vec![b"not a video".to_vec()],
            "1",
            "Odd^Video",
        );
        let empty = video_object(uids::HEVCMP51, vec![Vec::new()], "1", "Empty^Video");

        let refused = |object| match VideoStream::open(object, Path::new("ffmpeg")) {
            Ok(_) => panic!("the video was opened"),
            Err(reason) => reason,
        };

        assert_eq!(
            refused(oversized),
            UndisplayableFrame::DecodeFailed(
                "the video is too large to display: a frame decodes to 12884508675 bytes, \
                 more than the 536870912 the viewer decodes"
                    .to_owned()
            )
        );
        assert_eq!(
            refused(unrecognised),
            UndisplayableFrame::Damaged(
                "the video stream is in a format Dicron does not recognise".to_owned()
            )
        );
        assert_eq!(
            refused(empty),
            UndisplayableFrame::Damaged("the video has no encapsulated stream".to_owned())
        );
    }

    fn strings(arguments: &[OsString]) -> Vec<&str> {
        arguments
            .iter()
            .map(|argument| argument.to_str().unwrap())
            .collect()
    }

    /// Every run reads only the named local file with the named demuxer, and
    /// writes every frame once as raw RGB of the declared size; a seek goes
    /// before the input, a skip into the filter.
    #[test]
    fn ffmpeg_is_asked_for_raw_rgb_frames_of_the_declared_size() {
        let stream = OsString::from("file:/tmp/dicron-video/stream-0");
        let tail = [
            "-map",
            "0:v:0",
            "-vf",
            "scale=1920:1080",
            "-fps_mode",
            "passthrough",
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
            "pipe:1",
        ];
        let head = [
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "file",
        ];
        let input = ["-f", "mp4", "-i", "file:/tmp/dicron-video/stream-0"];

        let beginning = decode_arguments(StreamFormat::Mp4, &stream, 1920, 1080, Start::Beginning);
        let seek = decode_arguments(
            StreamFormat::Mp4,
            &stream,
            1920,
            1080,
            Start::Seek(12.3456789),
        );
        let skip = decode_arguments(
            StreamFormat::MpegTransportStream,
            &stream,
            352,
            288,
            Start::Skip(42),
        );

        assert_eq!(strings(&beginning), [&head[..], &input, &tail].concat());
        assert_eq!(
            strings(&seek),
            [&head[..], &["-ss", "12.345679"], &input, &tail].concat()
        );
        assert_eq!(
            strings(&skip),
            [
                &head[..],
                &["-f", "mpegts", "-i", "file:/tmp/dicron-video/stream-0"],
                &[
                    "-map",
                    "0:v:0",
                    "-vf",
                    "trim=start_frame=42,scale=352:288",
                    "-fps_mode",
                    "passthrough",
                    "-pix_fmt",
                    "rgb24",
                    "-f",
                    "rawvideo",
                    "pipe:1",
                ],
            ]
            .concat()
        );
        assert_eq!(
            strings(&timing_arguments(
                StreamFormat::Mpeg2ElementaryStream,
                &stream
            )),
            [
                &head[..],
                &["-f", "mpegvideo", "-i", "file:/tmp/dicron-video/stream-0"],
                &["-map", "0:v:0", "-c", "copy", "-f", "framecrc", "pipe:1"],
            ]
            .concat()
        );
    }

    /// Packet times are read in the order the frames show, which B-frames
    /// make differ from the order they are stored in, and the rate is that of
    /// the usual packet duration. A packet without a time adds none.
    #[test]
    fn packet_times_are_read_from_ffmpegs_listing() {
        let listing = "#extradata 0:       37, 0xe3c70c20\n\
            #tb 0: 1/30000\n\
            #media_type 0: video\n\
            0,      -1000,          0,      500,    30687, 0x2c515f95\n\
            0,       -500,       1500,      500,    17208, 0xbcf4de13, F=0x0\n\
            0,          0,        500,      499,    16758, 0x21819cf2, F=0x0\n\
            0,        500,       1000,      501,    17327, 0x864a7478, F=0x0\n\
            0,       1000, -9223372036854775808,      500,    17327, 0x864a7478, F=0x0\n";

        let times = parse_packet_times(listing).unwrap();

        assert_eq!(
            times,
            PacketTimes {
                seconds: vec![0.0, 500.0 / 30000.0, 1000.0 / 30000.0, 1500.0 / 30000.0],
                rate: Some(60.0),
            }
        );
        assert!(parse_packet_times("0, 0, 0, 1, 1, 0x0\n").is_err());
    }

    /// The Frame Time comes first, then the Cine Rate, the Recommended
    /// Display Frame Rate and the stream's own rate, each passed over when it
    /// gives no positive rate.
    #[test]
    fn the_playback_rate_follows_the_tags_then_the_stream() {
        assert_eq!(
            playback_rate(Some(40.0), Some(30.0), Some(20.0), Some(10.0)),
            Some(25.0)
        );
        assert_eq!(
            playback_rate(None, Some(30.0), Some(20.0), Some(10.0)),
            Some(30.0)
        );
        assert_eq!(
            playback_rate(Some(0.0), None, Some(20.0), Some(10.0)),
            Some(20.0)
        );
        assert_eq!(
            playback_rate(Some(-5.0), Some(0.0), None, Some(59.94)),
            Some(59.94)
        );
        assert_eq!(playback_rate(None, None, Some(f64::NAN), None), None);
    }

    /// The installed ffmpeg, or a note that the test does not run.
    fn ffmpeg_or_skip(test: &str) -> Option<&'static Path> {
        let ffmpeg = installed_ffmpeg();
        if ffmpeg.is_none() {
            eprintln!("{test}: ffmpeg is not installed; not run");
        }
        ffmpeg
    }

    /// `stream`, encoded as `video`, in a DICOM file read as the viewer reads
    /// one, opened for ffmpeg with its timing measured.
    fn open_test_video(
        ffmpeg: &Path,
        video: TestVideo,
        stream: &[u8],
    ) -> Result<VideoStream, UndisplayableFrame> {
        let path = temporary_path("dicom");
        write_video_dicom(&path, video, stream, "Video^Test");
        let file = read_dicom_file_with_encoding(&path, TextEncoding::DicomDefault);
        std::fs::remove_file(&path).unwrap();
        let mut opened = file.unwrap().open_video(ffmpeg)?;
        opened.measure_timing()?;
        Ok(opened)
    }

    /// Each kind of stream plays every frame as ffmpeg's own decode shows
    /// it, at the declared size and rate, and starts at a frame far ahead
    /// and then back again exactly at that frame. Each run's ffmpeg ends and
    /// is reaped when dropped, and the stream file goes with the video.
    #[test]
    fn every_kind_of_stream_plays_each_frame_as_ffmpeg_decodes_it() {
        let Some(ffmpeg) = ffmpeg_or_skip("every_kind_of_stream_plays_each_frame") else {
            return;
        };
        for video in TestVideo::ALL {
            let Some(stream) = encode(ffmpeg, video) else {
                eprintln!("{video:?}: this ffmpeg cannot encode it; not run");
                continue;
            };
            let expected = reference_frames(ffmpeg, video, &stream);
            assert_eq!(expected.len(), FRAME_COUNT as usize, "{video:?}");

            let opened = open_test_video(ffmpeg, video, &stream).unwrap();
            assert_eq!(opened.frame_count(), FRAME_COUNT, "{video:?}");
            assert_eq!(opened.frame_rate(), Some(10.0), "{video:?}");

            let (process, mut frames) = opened.decode_from(0).unwrap();
            let first_run = process.id();
            for (index, expected) in expected.iter().enumerate() {
                assert_eq!(frames.next_frame_index(), index as u32);
                let frame = frames.read_frame().unwrap();
                assert_eq!(
                    (frame.frame_count, frame.is_grayscale()),
                    (FRAME_COUNT, false),
                    "{video:?}"
                );
                assert!(frame.window_level_available(), "{video:?}");
                assert!(&frame_rgb(&frame) == expected, "{video:?} frame {index}");
            }
            assert_eq!(
                frames.read_frame().err(),
                Some(UndisplayableFrame::Damaged(
                    "the video holds no frame 31".to_owned()
                ))
            );
            drop((process, frames));
            assert!(process_is_gone(first_run), "{video:?}");

            for start in [20, 5] {
                let (process, mut frames) = opened.decode_from(start).unwrap();
                let frame = frames.read_frame().unwrap();
                assert!(
                    frame_rgb(&frame) == expected[start as usize],
                    "{video:?} from frame {start}"
                );
                let id = process.id();
                drop(process);
                assert!(process_is_gone(id), "{video:?}");
                // The reader ends once its ffmpeg is gone.
                let deadline = Instant::now() + Duration::from_secs(5);
                while frames.read_frame().is_ok() {
                    assert!(
                        Instant::now() < deadline,
                        "{video:?}: frames after the kill"
                    );
                }
            }

            let stream_path = opened.stream_path().to_path_buf();
            drop(opened);
            assert!(!stream_path.exists(), "{video:?}");
        }
    }

    /// A stream cut short ends the frames it holds by saying the video seems
    /// damaged, rather than leaving the reader waiting, with the frame and
    /// ffmpeg's last error line behind it; an MP4 file cut short cannot be
    /// read at all, and says so in the same words.
    #[test]
    fn a_stream_cut_short_ends_its_frames_with_a_reason() {
        let Some(ffmpeg) = ffmpeg_or_skip("a_stream_cut_short_ends_its_frames") else {
            return;
        };
        if let Some(stream) = encode(ffmpeg, TestVideo::Mpeg2Elementary) {
            let opened = open_test_video(
                ffmpeg,
                TestVideo::Mpeg2Elementary,
                &stream[..stream.len() / 2],
            )
            .unwrap();
            let (_process, mut frames) = opened.decode_from(0).unwrap();
            let started = Instant::now();
            let reason = loop {
                match frames.read_frame() {
                    Ok(_) => assert!(started.elapsed() < Duration::from_secs(10)),
                    Err(reason) => break reason,
                }
            };
            let ended_at = frames.next_frame_index();
            assert!(ended_at > 0 && ended_at < FRAME_COUNT, "{ended_at}");
            // ffmpeg may or may not say why it stopped; the frame is named.
            let UndisplayableFrame::Damaged(message) = &reason else {
                panic!("{reason:?}");
            };
            assert_eq!(
                reason.to_string(),
                "This image seems to be damaged, so it can't be displayed."
            );
            let frame = ended_at + 1;
            assert!(
                *message == format!("the video stream ends before frame {frame}")
                    || message.starts_with(&format!("FFmpeg could not decode frame {frame}: ")),
                "{message}"
            );
            assert!(!message.contains(" @ 0x"), "{message}");
            assert_eq!(frames.read_frame().err(), Some(reason));
        }
        if let Some(stream) = encode(ffmpeg, TestVideo::H264Mp4) {
            let refused = open_test_video(ffmpeg, TestVideo::H264Mp4, &stream[..stream.len() / 2]);
            match refused {
                Err(UndisplayableFrame::Damaged(reason)) => {
                    // ffmpeg's last line names what it could not read.
                    assert!(
                        reason.starts_with("FFmpeg cannot read the video: ")
                            && reason.contains("Invalid data found"),
                        "{reason}"
                    );
                    assert!(!reason.contains(" @ 0x"), "{reason}");
                }
                Err(other) => panic!("{other:?}"),
                Ok(_) => panic!("the MP4 file cut short was opened"),
            }
        }
    }

    /// The preview of a video is its first frame, whatever frame it is asked
    /// for, at most the preview size.
    #[test]
    fn a_video_preview_shows_its_first_frame() {
        let Some(ffmpeg) = ffmpeg_or_skip("a_video_preview_shows_its_first_frame") else {
            return;
        };
        let Some(stream) = encode(ffmpeg, TestVideo::H264Mp4) else {
            return;
        };
        let expected = reference_frames(ffmpeg, TestVideo::H264Mp4, &stream);
        let path = temporary_path("preview");
        write_video_dicom(&path, TestVideo::H264Mp4, &stream, "Preview^Video");

        super::use_ffmpeg_in_this_thread(Some(ffmpeg));
        let preview = crate::dicom::load_dicom_thumbnail(&path, 15, 192);
        let small = crate::dicom::load_dicom_thumbnail(&path, 15, 32);
        super::use_ffmpeg_in_this_thread(None);
        let without_ffmpeg = crate::dicom::load_dicom_thumbnail(&path, 15, 192);

        std::fs::remove_file(&path).unwrap();
        let preview = preview.unwrap();
        assert_eq!(
            (preview.width, preview.height),
            (usize::from(COLUMNS), usize::from(ROWS))
        );
        let rgb: Vec<u8> = preview
            .rgba
            .chunks_exact(4)
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
            .collect();
        assert!(rgb == expected[0]);
        let small = small.unwrap();
        assert_eq!((small.width, small.height), (32, 24));
        assert_eq!(
            format!("{:#}", without_ffmpeg.err().unwrap()),
            "H.264 video needs FFmpeg to play. Install FFmpeg to see it; \
             Dicron shows its tags meanwhile."
        );
    }
}
