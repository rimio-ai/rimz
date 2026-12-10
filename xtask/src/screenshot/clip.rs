//! Scenario-time MP4 and GIF clip planning and `ffmpeg` encoding.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};

use super::index::RenderedFrame;
use super::palette::DEFAULT_BG;
use super::{PngDensity, rasterize_svg_to_png, run_tool_to_staged_output};

pub(super) const LAST_CLIP_FRAME_HOLD_MS: u64 = 1_000;
const LAST_CLIP_FRAME_HOLD_CS: u64 = LAST_CLIP_FRAME_HOLD_MS / 10;
/// Warn on stderr when an encoded GIF exceeds 1 MB.
pub(super) const GIF_WARN_BYTES: u64 = 1_000_000;
/// Refuse an encoded GIF larger than 3 MB before installing it at the output path.
pub(super) const GIF_MAX_BYTES: u64 = 3_000_000;
// `stats_mode=full` keeps static provider logos and budget bars represented in the shared palette
// (whereas `diff` starves static panels and bands the Codex logo gradient, and `single`/`new=1`
// breaks inter-frame transparency delta compression); `bayer_scale=5` smooths logo gradients
// deterministically without frame-to-frame shimmer.
const GIF_PALETTE_FILTER: &str = "split[a][b];[a]palettegen=stats_mode=full[p];[b][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ClipFormat {
    Mp4,
    Gif,
}

impl ClipFormat {
    pub(super) fn ext(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Gif => "gif",
        }
    }
}

pub(super) fn check_gif_size(output: &Path, bytes: u64) -> Result<Option<String>> {
    if bytes > GIF_MAX_BYTES {
        bail!(
            "GIF clip {} is {} (exceeds 3 MB limit); lower the motion frame rate or shorten --window or --motion",
            output.display(),
            format_size(bytes),
        );
    }
    if bytes > GIF_WARN_BYTES {
        return Ok(Some(format!(
            "warning: GIF clip {} is {} (exceeds 1 MB target)",
            output.display(),
            format_size(bytes),
        )));
    }
    Ok(None)
}

fn format_size(bytes: u64) -> String {
    let hundredths = (bytes + 5_000) / 10_000;
    format!(
        "{}.{:02} MB ({bytes} bytes)",
        hundredths / 100,
        hundredths % 100
    )
}

#[expect(
    clippy::print_stderr,
    reason = "clip warns on stderr when a GIF exceeds the 1 MB target"
)]
fn print_gif_size_warning(message: &str) {
    eprintln!("{message}");
}

/// Ensure every frame in a clip shares the same pixel dimensions before rasterizing.
pub(super) fn validate_clip_frame_sizes(
    scenario_dir: &Path,
    frames: &[RenderedFrame],
) -> Result<(u32, u32)> {
    let Some(first) = frames.first() else {
        bail!("clip for {} has no frames", scenario_dir.display());
    };
    let expected = (first.rendered.width, first.rendered.height);
    for item in &frames[1..] {
        let actual = (item.rendered.width, item.rendered.height);
        if actual != expected {
            bail!(
                "frames in {} have unequal dimensions: {} is {}x{}px, expected {}x{}px to match {}; re-export with fixed --width and --height or narrow --window to uniform frames",
                scenario_dir.display(),
                item.ansi_file,
                actual.0,
                actual.1,
                expected.0,
                expected.1,
                first.ansi_file
            );
        }
    }
    Ok(expected)
}

/// Compute per-frame display durations in milliseconds from `t_ms`, holding the last
/// frame for one second (`LAST_CLIP_FRAME_HOLD_MS`).
pub(super) fn clip_frame_durations_ms(frames: &[RenderedFrame]) -> Vec<u64> {
    if frames.is_empty() {
        return Vec::new();
    }
    let mut durations = Vec::with_capacity(frames.len());
    for pair in frames.windows(2) {
        durations.push(pair[1].t_ms.saturating_sub(pair[0].t_ms));
    }
    durations.push(LAST_CLIP_FRAME_HOLD_MS);
    durations
}

/// Build an `ffconcat` manifest at 1000 fps input timebase so millisecond durations
/// preserve exact scenario timestamps without 25 fps quantization.
///
/// MP4 writes the last frame for `duration - 1 ms` followed by a 1 ms closing duplicate
/// so `ffmpeg`'s concat demuxer keeps the hold. GIF omits the closing duplicate and passes
/// `-final_delay` instead; otherwise the GIF muxer applies the previous frame's delay to
/// the 1 ms duplicate and holds the last frame twice.
pub(super) fn build_concat_manifest(entries: &[(&str, u64)], format: ClipFormat) -> String {
    let duplicate_last = matches!(format, ClipFormat::Mp4);
    let mut out = String::from("ffconcat version 1.0\n");
    for (idx, &(file_name, duration_ms)) in entries.iter().enumerate() {
        let escaped = file_name.replace('\'', "'\\''");
        let is_last = idx + 1 == entries.len();
        let effective_ms = if is_last && duplicate_last {
            duration_ms.saturating_sub(1).max(1)
        } else {
            duration_ms.max(1)
        };
        let secs = effective_ms / 1_000;
        let ms = effective_ms % 1_000;
        let _ = writeln!(out, "file '{escaped}'");
        out.push_str("option framerate 1000\n");
        let _ = writeln!(out, "duration {secs}.{ms:03}");
        if is_last && duplicate_last {
            let _ = writeln!(out, "file '{escaped}'");
            out.push_str("option framerate 1000\n");
        }
    }
    out
}

/// Build the `ffmpeg` argv to encode the concat manifest into the requested clip format.
pub(super) fn ffmpeg_clip_args(
    format: ClipFormat,
    manifest_path: &Path,
    output_path: &Path,
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("-hide_banner"),
        OsString::from("-loglevel"),
        OsString::from("error"),
        OsString::from("-y"),
        OsString::from("-f"),
        OsString::from("concat"),
        OsString::from("-safe"),
        OsString::from("0"),
        OsString::from("-i"),
        manifest_path.as_os_str().to_owned(),
    ];
    match format {
        ClipFormat::Mp4 => args.extend([
            OsString::from("-vf"),
            OsString::from(format!(
                "pad=ceil(iw/2)*2:ceil(ih/2)*2:0:0:color={}",
                DEFAULT_BG.hex()
            )),
            OsString::from("-fps_mode"),
            OsString::from("vfr"),
            OsString::from("-video_track_timescale"),
            OsString::from("1000"),
            OsString::from("-c:v"),
            OsString::from("libx264"),
            OsString::from("-bf"),
            OsString::from("0"),
            OsString::from("-pix_fmt"),
            OsString::from("yuv420p"),
            OsString::from("-movflags"),
            OsString::from("+faststart"),
        ]),
        ClipFormat::Gif => args.extend([
            OsString::from("-fps_mode"),
            OsString::from("vfr"),
            OsString::from("-filter_complex"),
            OsString::from(GIF_PALETTE_FILTER),
            OsString::from("-loop"),
            OsString::from("0"),
            OsString::from("-final_delay"),
            OsString::from(LAST_CLIP_FRAME_HOLD_CS.to_string()),
        ]),
    }
    args.push(output_path.as_os_str().to_owned());
    args
}

/// Rasterize every selected frame at full size in a temporary directory and encode a
/// clip staged beside `output` before renaming it into place.
pub(super) fn encode_clip(
    root: &Path,
    scenario_dir: &Path,
    frames: &[RenderedFrame],
    output: &Path,
    format: ClipFormat,
) -> Result<()> {
    encode_clip_with(
        root,
        scenario_dir,
        frames,
        output,
        format,
        rasterize_svg_to_png,
        "ffmpeg",
    )
}

pub(super) fn encode_clip_with(
    root: &Path,
    scenario_dir: &Path,
    frames: &[RenderedFrame],
    output: &Path,
    format: ClipFormat,
    mut rasterize: impl FnMut(&Path, &str, &Path, PngDensity) -> Result<()>,
    ffmpeg_tool: &str,
) -> Result<()> {
    validate_clip_frame_sizes(scenario_dir, frames)?;
    let durations = clip_frame_durations_ms(frames);

    let temp_dir = tempfile::tempdir().context("creating temporary clip directory")?;
    let mut manifest_entries: Vec<(String, u64)> = Vec::with_capacity(frames.len());
    for (idx, (item, &duration_ms)) in frames.iter().zip(&durations).enumerate() {
        let name = format!("frame_{idx:06}.png");
        let frame_png = temp_dir.path().join(&name);
        rasterize(root, &item.rendered.svg, &frame_png, PngDensity::Untagged).with_context(
            || {
                format!(
                    "rasterizing clip frame {} from {}",
                    item.ansi_file,
                    scenario_dir.display()
                )
            },
        )?;
        manifest_entries.push((name, duration_ms));
    }

    let manifest_refs: Vec<(&str, u64)> = manifest_entries
        .iter()
        .map(|(name, ms)| (name.as_str(), *ms))
        .collect();
    let manifest_path = temp_dir.path().join("concat.ffconcat");
    fs::write(
        &manifest_path,
        build_concat_manifest(&manifest_refs, format),
    )
    .with_context(|| format!("writing {}", manifest_path.display()))?;

    run_tool_to_staged_output(
        root,
        ffmpeg_tool,
        output,
        format.ext(),
        |staged| ffmpeg_clip_args(format, &manifest_path, staged),
        |staged| match format {
            ClipFormat::Mp4 => Ok(()),
            ClipFormat::Gif => {
                let bytes = fs::metadata(staged)
                    .with_context(|| format!("measuring staged GIF {}", staged.display()))?
                    .len();
                if let Some(warning) = check_gif_size(output, bytes)? {
                    print_gif_size_warning(&warning);
                }
                Ok(())
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::super::svg::{RenderedSvg, render_ansi_to_svg};
    use super::*;

    fn frame_at(frame: usize, t_ms: u64) -> RenderedFrame {
        RenderedFrame {
            t_ms,
            label: String::new(),
            key: true,
            ansi_file: format!("{frame:04}.ansi"),
            rendered: RenderedSvg {
                svg: String::new(),
                width: 0,
                height: 0,
            },
        }
    }

    fn rendered_of_size(frame: usize, t_ms: u64, cols: usize, rows: usize) -> RenderedFrame {
        let line = "a".repeat(cols);
        let mut ansi = String::new();
        for _ in 0..rows {
            ansi.push_str(&line);
            ansi.push('\n');
        }
        RenderedFrame {
            t_ms,
            label: String::new(),
            key: true,
            ansi_file: format!("{frame:04}.ansi"),
            rendered: render_ansi_to_svg(ansi.as_bytes()).expect("render frame"),
        }
    }

    #[test]
    fn clip_frame_durations_follow_t_ms_and_hold_last_frame_one_second() {
        let frames = vec![frame_at(0, 6_000), frame_at(1, 6_100), frame_at(2, 7_500)];
        assert_eq!(clip_frame_durations_ms(&frames), vec![100, 1_400, 1_000]);

        let single = vec![frame_at(0, 4_200)];
        assert_eq!(clip_frame_durations_ms(&single), vec![1_000]);
    }

    #[test]
    fn validate_clip_frame_sizes_rejects_unequal_frames_before_output() {
        let uniform = vec![
            rendered_of_size(0, 0, 54, 34),
            rendered_of_size(1, 100, 54, 34),
        ];
        assert_eq!(
            validate_clip_frame_sizes(Path::new("pilot"), &uniform).expect("uniform"),
            (818, 1096)
        );

        let mixed = vec![
            rendered_of_size(0, 0, 54, 34),
            rendered_of_size(1, 100, 40, 34),
        ];
        let err = validate_clip_frame_sizes(Path::new("pilot"), &mixed)
            .expect_err("unequal frame sizes must fail")
            .to_string();
        assert!(
            err.contains("0001.ansi")
                && err.contains("608x1096")
                && err.contains("818x1096")
                && err.contains("--width"),
            "unequal size error must name frame, dimensions, and fix: {err}"
        );
    }

    #[test]
    fn concat_manifest_and_ffmpeg_args_encode_vfr_h264_yuv420p_with_even_padding() {
        let manifest = build_concat_manifest(
            &[
                ("frame_000000.png", 100),
                ("frame_000001.png", 1_400),
                ("frame_000002.png", 1_000),
            ],
            ClipFormat::Mp4,
        );
        assert!(
            manifest.starts_with("ffconcat version 1.0\n"),
            "manifest must start with ffconcat header: {manifest}"
        );
        assert!(
            manifest.contains("file 'frame_000000.png'\noption framerate 1000\nduration 0.100\n"),
            "manifest missing 100ms frame entry: {manifest}"
        );
        assert!(
            manifest.contains("file 'frame_000001.png'\noption framerate 1000\nduration 1.400\n"),
            "manifest missing 1400ms frame entry: {manifest}"
        );
        assert!(
            manifest.ends_with(
                "file 'frame_000002.png'\noption framerate 1000\nduration 0.999\nfile 'frame_000002.png'\noption framerate 1000\n"
            ),
            "last frame must hold exact 1000ms via 0.999 + closing 1ms frame: {manifest}"
        );

        let args: Vec<String> = ffmpeg_clip_args(
            ClipFormat::Mp4,
            Path::new("/tmp/list.txt"),
            Path::new("/tmp/out.mp4"),
        )
        .into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
        assert!(
            args.windows(2).any(|w| w == ["-f", "concat"]),
            "missing -f concat: {args:?}"
        );
        assert!(
            args.windows(2).any(|w| w == ["-c:v", "libx264"]),
            "missing libx264: {args:?}"
        );
        assert!(
            args.windows(2).any(|w| w == ["-pix_fmt", "yuv420p"]),
            "missing yuv420p: {args:?}"
        );
        assert!(
            args.windows(2).any(|w| w == ["-fps_mode", "vfr"]),
            "missing -fps_mode vfr: {args:?}"
        );
        assert!(
            args.windows(2)
                .any(|w| w == ["-video_track_timescale", "1000"]),
            "missing -video_track_timescale 1000: {args:?}"
        );
        assert!(
            args.iter()
                .any(|a| a.contains("pad=ceil(iw/2)*2:ceil(ih/2)*2")),
            "missing even-dimension pad filter: {args:?}"
        );
        assert_eq!(args.last().map(String::as_str), Some("/tmp/out.mp4"));
    }

    #[test]
    fn ffmpeg_gif_args_encode_vfr_looping_gif_from_same_concat_manifest() {
        let args: Vec<String> = ffmpeg_clip_args(
            ClipFormat::Gif,
            Path::new("/tmp/list.txt"),
            Path::new("/tmp/out.gif"),
        )
        .into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
        assert!(
            args.windows(2).any(|w| w == ["-f", "concat"]),
            "missing -f concat: {args:?}"
        );
        assert!(
            args.windows(2).any(|w| w == ["-safe", "0"]),
            "missing -safe 0: {args:?}"
        );
        assert!(
            args.windows(2).any(|w| w == ["-i", "/tmp/list.txt"]),
            "missing concat input: {args:?}"
        );
        assert!(
            args.windows(2).any(|w| w == ["-fps_mode", "vfr"]),
            "missing -fps_mode vfr: {args:?}"
        );
        assert!(
            args.windows(2).any(|w| w == ["-loop", "0"]),
            "GIF must loop continuously (-loop 0): {args:?}"
        );
        let filter = args
            .windows(2)
            .find_map(|w| (w[0] == "-filter_complex").then_some(w[1].as_str()))
            .unwrap_or("");
        assert!(
            filter.contains("palettegen=stats_mode=full")
                && filter.contains("paletteuse=dither=bayer:bayer_scale=5"),
            "GIF must generate a full-frame palette and apply deterministic Bayer dithering: {args:?}"
        );
        assert!(
            !args.iter().any(|a| a == "libx264" || a == "yuv420p"),
            "GIF args must not include MP4 H.264 flags: {args:?}"
        );
        assert_eq!(args.last().map(String::as_str), Some("/tmp/out.gif"));
    }

    #[test]
    fn gif_concat_manifest_and_args_hold_last_frame_once() {
        let manifest = build_concat_manifest(
            &[
                ("frame_000000.png", 500),
                ("frame_000001.png", 500),
                ("frame_000002.png", LAST_CLIP_FRAME_HOLD_MS),
            ],
            ClipFormat::Gif,
        );
        assert_eq!(
            manifest,
            concat!(
                "ffconcat version 1.0\n",
                "file 'frame_000000.png'\noption framerate 1000\nduration 0.500\n",
                "file 'frame_000001.png'\noption framerate 1000\nduration 0.500\n",
                "file 'frame_000002.png'\noption framerate 1000\nduration 1.000\n",
            ),
            "GIF manifest must end on the last frame at full hold with no closing duplicate"
        );

        let args: Vec<String> = ffmpeg_clip_args(
            ClipFormat::Gif,
            Path::new("/tmp/list.txt"),
            Path::new("/tmp/out.gif"),
        )
        .into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
        let expected_final_delay = (LAST_CLIP_FRAME_HOLD_MS / 10).to_string();
        assert!(
            args.windows(2)
                .any(|w| w[0] == "-final_delay" && w[1] == expected_final_delay),
            "GIF args must pass -final_delay in centiseconds from LAST_CLIP_FRAME_HOLD_MS: {args:?}"
        );
    }

    #[test]
    fn gif_size_limits_warn_over_1mb_and_refuse_over_3mb() {
        assert_eq!(GIF_WARN_BYTES, 1_000_000);
        assert_eq!(GIF_MAX_BYTES, 3_000_000);
        let out = Path::new("docs/rimz-pilot.gif");

        assert_eq!(
            check_gif_size(out, GIF_WARN_BYTES).expect("exact 1 MB GIF must pass"),
            None,
            "exact 1 MB GIF must not warn"
        );

        let warn_over_1mb = check_gif_size(out, GIF_WARN_BYTES + 1)
            .expect("GIF just over 1 MB must still succeed")
            .expect("GIF just over 1 MB must warn");
        assert!(
            warn_over_1mb.contains("docs/rimz-pilot.gif") && warn_over_1mb.contains("1 MB"),
            "warning must name output path and 1 MB target: {warn_over_1mb}"
        );

        let warn_at_3mb = check_gif_size(out, GIF_MAX_BYTES)
            .expect("exact 3 MB GIF must still succeed")
            .expect("exact 3 MB GIF must warn");
        assert!(
            warn_at_3mb.contains("docs/rimz-pilot.gif") && warn_at_3mb.contains("1 MB"),
            "warning at 3 MB must name output path and 1 MB target: {warn_at_3mb}"
        );

        let err = check_gif_size(out, GIF_MAX_BYTES + 1)
            .expect_err("GIF over 3 MB must fail")
            .to_string();
        assert!(
            err.contains("docs/rimz-pilot.gif") && err.contains("3 MB"),
            "refusal must name output path and 3 MB limit: {err}"
        );
    }
}
