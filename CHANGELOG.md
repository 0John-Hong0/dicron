# Changelog

All notable user-facing changes should be recorded here.

This project uses semantic versioning while it remains practical for a small desktop app.

## [Unreleased]

## [0.8.0] - 2026-12-10

- Search the DICOM tree by patient, study, or series details, or by filename in the file list.
  Matching rows open during search and return to their previous state when the search is cleared.
- Collapse the image viewer using either side panel's resize rail to browse DICOM tags without
  decoding each selected image. Drag the rail back to restore the viewer.
- Show DICOM tags while the image decodes and explain when the pixels cannot be displayed.
  Recover the readable tags when the pixel data is truncated.
- Keep image shortcuts working when a button has keyboard focus, keep DICOM tag selections tied
  to their rows, and show the error banner's dismiss symbol.
- Add a 2D Tools row for window/level, pan, zoom, length, and angle. Measurements stay with their
  frames until another file or folder is opened. Lengths use millimetres when Pixel Spacing is
  available and pixels otherwise.
- Make window/level dragging more responsive on large grayscale images and scale the drag
  sensitivity with the measured value range on high-bit-depth images.
- Show the image dimensions in the 2D viewer's lower-left overlay.
- Copy or save the displayed 2D or 3D view from the Export menu, or export the 2D image at its
  own scale with the current window/level and orientation. Files can be saved as PNG or JPEG.
- Display single- and multi-frame DICOM images encoded with JPEG XL Lossless, JPEG XL JPEG
  Recompression, or JPEG XL. Preserve the stored sample precision and reject frames whose
  dimensions, channel count, or bit depth disagree with the DICOM attributes.
- Play MPEG-2, H.264, and HEVC DICOM videos using FFmpeg from PATH. The viewer lists video
  frames and uses the video's frame rate for cine playback.
- Add Dicron to the **Open With** menu for DICOM files on Linux. Debian and Arch packages now
  include AppStream metadata, and file managers can pass multiple selected files to Dicron.

## [0.7.0] - 2026-11-11

- Build Debian packages on Ubuntu 20.04 and reject binaries that require glibc newer than 2.31.
- Add window/level and Full Dynamic controls for color images, keeping color and grayscale
  windows separate within a series and showing CT presets only for grayscale frames.
- Display images larger than the GPU texture limit using a reduced texture while preserving
  their DICOM proportions and original pixel coordinates.

- Reject DICOM files that declare values past the end of their data or nest sequences too deeply.
  Bound header allocations during scanning and cap frame counts using the pixel data present.
- Check compressed frame sizes and fragment offsets before decoding, and limit overlay bitmaps
  to the visible image area.
- Refuse 3D reconstruction when uneven slice spacing would create too many planes. Ignore
  a low-resolution warning accepted for a series that is no longer selected.
- Evict older decoded frames and metadata when the cache exceeds its 512 MiB budget.
- Use the measured intensity range for grayscale images without a usable DICOM window or contrast lookup table.
- Use each enhanced DICOM frame's own contrast window and rescale values for display, Reset,
  pixel readouts, and drag limits, including 8-bit grayscale RLE frames.
- Correct the byte order of 16-bit color RLE images.
- Display native YBR_FULL_422 images in RGB and index all complete frames.
- Correct YBR_FULL colors in native and compressed images, and decode deflated YBR_FULL_422 frames.
- Recompute the Full Dynamic window from the current slice or frame.
- Show both side orientation letters and use DICOM pixel spacing or aspect ratio for 2D proportions.
- Decode Korean and Japanese ISO 2022 text and recognize more undeclared Korean text in Auto mode.
- Use creation dates when sorting images across midnight, and keep metadata copy selections tied
  to their elements when scrolling or searching.
- Declare the X11 runtime libraries needed by the Linux packages and bundle the Visual C++
  runtime with the Windows installer.
- Ship the GPL text with the Windows installer. Include third-party notices, font licenses,
  and a generated Rust dependency license report in packages, and attach the report to releases.

## [0.6.1] - 2026-11-03

- Order images without an Instance Number by Instance Creation Time, including fractional seconds.

## [0.6.0] - 2026-10-28

- Add a 3D workspace with patient-oriented MPR, draggable thick-slab MIP, and GPU volume
  rendering with transfer-function presets and shading.
- Prepare volumes in the background with progress and cancellation. Keep reconstruction tied to
  the selected series, preserve views when returning to a series, and open at the selected 2D slice.
- Validate patient geometry, interpolate uneven slice spacing, preserve physical proportions,
  and bound MPR/GPU copies while warning about low-resolution source series.

- Keep patient orientation letters correct after image flips and rotations, and leave wheel
  input to menus and dialogs that cover the image viewer.

- Handle damaged compressed pixel data without closing the viewer, correct 8-bit grayscale RLE
  sample placement, and reject JPEG Lossless restart-interval streams that the decoder misreads.
- Keep DICOM scans stable when slice positions contain invalid numbers, preserving numeric
  InstanceNumber ordering.

## [0.5.0] - 2026-10-25

- Browse every nested DICOM sequence and item in an expandable metadata tree, with full-path
  copying, nested search, and expand/collapse controls.

- Preserve missing and empty file-header tags when showing DICOM metadata, including unsupported
  header tags and the original group length. Keep absent Slice Location empty in image overlays.

## [0.4.2] - 2026-10-14

- Update DICOM dependencies to resolve the JPEG XL security advisories in Cargo.lock.
- Keep zero-filled overlay reports readable after the DICOM dependency update.

## [0.4.1] - 2026-10-13

- Fix series image ordering to prioritize numeric InstanceNumber over physical slice position.
- Refresh folder and dropped-input scan progress as updates arrive.
- Use equal spacing on all sides of the image viewer.

## [0.4.0] - 2026-09-30

- Add JPEG Extended (Process 2 & 4) decoding for 12-bit DICOM images and their thumbnails,
  retaining the original sample precision for windowing and pixel values.
- Render DICOM overlay planes (groups 6000-601E) on top of the image and its thumbnail. Files
  that keep their visible content only in an overlay, such as Siemens dose report pages, no
  longer appear black.
- Keep the window responsive while images open, and show the loading progress bar right away in
  one steady place from folder scanning until the image appears.
- Add a compact Encoding menu with Auto, DICOM default, UTF-8, Korean (EUC-KR), and Japanese
  (Shift-JIS) choices. Auto uses strict detection only when no character set is declared;
  changing modes reopens the current source while preserving the selected image and view.
- Fix opening DICOM images with an empty optional VOI LUT Function value.

## [0.3.0] - 2026-09-09

- Split series preview details into separate modality/description, series number, and slice-count
  lines for easier scanning.
- Add a compact DICOM tree mode with one fixed middle-slice thumbnail per series, including the
  series description, modality, and slice count. Series reopen at their last viewed slice, while
  the original filename list remains available as a persisted view option.
- Improve series-preview thumbnail loading with lower memory use, bounded background decoding,
  stale-work cancellation, and first-slice fallback when the middle slice cannot be decoded.
- Remove the second scrollbar that appeared inside the DICOM tree for very long series. Long
  series now scroll with the rest of the tree while still laying out only the visible rows.
- Pin the Patient, Study, and Series headers of the rows in view to the top of the DICOM tree
  while scrolling. Clicking a pinned header collapses that node.
- Speed up initial DICOM scans by skipping unused header decoding and using larger buffered reads
  to reduce read overhead.

## [0.2.1] - 2026-09-03

- Fix mouse wheel slice navigation so one wheel notch advances exactly one slice without delayed,
  swallowed, or duplicate steps.
- Reduce the installed size by embedding only the single Source Han Sans face the app uses instead
  of the full 45-face collection. CJK coverage is unchanged.

## [0.2.0] - 2026-08-22

- Add independently collapsible and resizable DICOM tree and metadata side panels.
- Improve spacing and responsive layout throughout the viewer, including controls that wrap at narrow window widths.
- Refine the DICOM tree with clearer hierarchy, compact slice rows, full-row selection, and tooltips for truncated labels.
- Make the metadata table adapt to the available width without horizontal scrolling, with full text on hover and right-click copy actions.
- Add a persistent System, Light, and Dark theme selector styled consistently with the toolbar.
- Fix opening DICOM images encoded with the JPEG 2000 Lossless transfer syntax.
- Add viewer window presets, exact window-level editing, and consistent number-key shortcuts.
- Add right-drag zoom, middle-drag pan, and double-click image fitting.
- Add viewer flip, rotate, and reset-view controls.
- Expand image overlays with patient, study, series, orientation, slice, pixel, and windowing information.
- Keep slice and frame changes transactional so failed loads preserve the currently displayed image and navigation state.
- Exclude non-image DICOM objects from the image hierarchy and accept parseable extensionless or markerless DICOM datasets.
- Speed up large file and folder opens with compact parallel header indexing, constant-time hierarchy grouping, and coalesced progress updates.
- Publish automated Debian, Arch Linux, and Windows releases only after every package build succeeds; unsigned macOS packages are no longer produced.
- Store settings in the platform configuration directory while migrating the previous settings file.

## [0.1.1] - 2026-07-13

- Add project and release links to the About dialog.
- Add a manual update check against the latest GitHub release.
- Show friendlier labels for known DICOM metadata values while keeping raw UIDs and codes visible.
- Make metadata table values selectable for easier copying.

## [0.1.0] - 2026-07-06

- Initial open-source release of Dicron.
- Add local DICOM file and folder loading with Patient / Study / Series browsing.
- Add image viewing, slice navigation, playback, window/level controls, and metadata search.
- Add Linux, macOS, and Windows packaging support.
