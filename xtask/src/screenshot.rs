use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::files::remove_stale_file;
use crate::is_help_flag;
use crate::runner::ensure_success;

mod ansi;
mod clip;
mod glyphs;
mod index;
mod palette;
#[path = "../../crates/rimz/src/pixel_wire.rs"]
mod pixel_wire;
mod png;
mod sheet;
mod svg;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PngDensity {
    /// Tag full-size 2x Retina captures with a 144 DPI `pHYs` chunk (5669 px/m).
    Retina2x,
    /// Leave rasterizer output untagged (half-scale sheets and clip temp frames).
    Untagged,
}

const SCREENSHOT_DIR: &str = "target/screenshots";
const CASCADIA_CODE_VERSION: &str = "2407.24";
const NERD_FONTS_VERSION: &str = "3.4.0";
// Sidebar branch (`⑂`) and subagents (`⧉`) icons absent from Cascadia Code NF.
const REQUIRED_SYMBOL_GLYPHS: [char; 2] = ['\u{2442}', '\u{29c9}'];

#[derive(Debug, Default)]
struct CaptureScreenshotOptions {
    lines: Option<u16>,
    output: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PixelOption {
    Auto,
    Off,
}

impl PixelOption {
    fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Off => "off",
        }
    }
}

#[derive(Debug)]
struct ScenarioScreenshotOptions {
    file: PathBuf,
    at: String,
    width: Option<u16>,
    height: Option<u16>,
    theme_mode: Option<String>,
    theme_scheme: Option<String>,
    pixel: PixelOption,
    output: Option<PathBuf>,
}

#[derive(Debug)]
struct SheetScreenshotOptions {
    dir: PathBuf,
    window: Option<index::TimeWindow>,
    every: usize,
    columns: usize,
    output: Option<PathBuf>,
}

#[derive(Debug)]
struct ClipScreenshotOptions {
    dir: PathBuf,
    window: Option<index::TimeWindow>,
    format: clip::ClipFormat,
    output: Option<PathBuf>,
}

pub(crate) fn screenshot(root: &Path, args: &[String]) -> Result<()> {
    let Some(subcmd) = args.first().map(String::as_str) else {
        print_screenshot_help();
        return Ok(());
    };
    if is_help_flag(subcmd) {
        print_screenshot_help();
        return Ok(());
    }
    if args.iter().skip(1).any(|arg| is_help_flag(arg)) {
        print_screenshot_subcommand_help(subcmd)?;
        return Ok(());
    }

    match subcmd {
        "list" => {
            ensure_no_extra_args("screenshot list", &args[1..])?;
            rimz_status(root, &os_args(["pane", "list", "--json"]))
        }
        "live" => {
            let opts = parse_capture_screenshot_options(&args[1..])?;
            ensure_screenshot_prerequisites()?;
            let ansi = capture_pane_ansi(root, "sidebar", opts.lines)?;
            let output = screenshot_output_path(root, opts.output, "live")?;
            let mut glyphs = GlyphPrerequisiteCache::default();
            write_screenshot_png(root, &ansi, &output, &mut glyphs)?;
            print_screenshot_path(&output);
            Ok(())
        }
        "pane" => {
            let Some(pane_id) = args.get(1) else {
                bail!("screenshot pane requires a pane id");
            };
            let opts = parse_capture_screenshot_options(&args[2..])?;
            ensure_screenshot_prerequisites()?;
            let ansi = capture_pane_ansi(root, pane_id, opts.lines)?;
            let output = screenshot_output_path(
                root,
                opts.output,
                &format!("pane-{}", sanitize_file_stem(pane_id)),
            )?;
            let mut glyphs = GlyphPrerequisiteCache::default();
            write_screenshot_png(root, &ansi, &output, &mut glyphs)?;
            print_screenshot_path(&output);
            Ok(())
        }
        "scenario" => {
            let opts = parse_scenario_screenshot_options(&args[1..])?;
            ensure_screenshot_prerequisites()?;
            let ansi = render_scenario_ansi(root, &opts)?;
            let label = opts
                .file
                .file_stem()
                .and_then(OsStr::to_str)
                .unwrap_or("scenario");
            let output = screenshot_output_path(root, opts.output, label)?;
            let mut glyphs = GlyphPrerequisiteCache::default();
            write_screenshot_png(root, &ansi, &output, &mut glyphs)?;
            print_screenshot_path(&output);
            Ok(())
        }
        "frames" => {
            let [directory] = &args[1..] else {
                bail!("screenshot frames requires one directory");
            };
            ensure_screenshot_prerequisites()?;
            render_frames(root, &root.join(directory))
        }
        "sheet" => {
            let opts = parse_sheet_screenshot_options(&args[1..])?;
            ensure_screenshot_prerequisites()?;
            render_sheets(root, &opts)
        }
        "clip" => {
            let opts = parse_clip_screenshot_options(&args[1..])?;
            ensure_clip_prerequisites()?;
            render_clips(root, &opts)
        }
        other => bail!("unknown screenshot subcommand `{other}`"),
    }
}

#[expect(
    clippy::print_stdout,
    reason = "xtask screenshot help text is a command stdout contract"
)]
fn print_screenshot_help() {
    println!("cargo xtask screenshot");
    println!();
    println!("Render sidebar ANSI captures to PNG, contact sheets, and MP4/GIF clips.");
    println!();
    println!("Usage:");
    println!("  cargo xtask screenshot list");
    println!("  cargo xtask screenshot live [--lines N] [--output PATH]");
    println!("  cargo xtask screenshot pane <id> [--lines N] [--output PATH]");
    println!(
        "  cargo xtask screenshot scenario <file.scn> [--at TIME] [--width W] [--height H] [--theme-mode auto|truecolor|256] [--theme-scheme NAME] [--pixel auto|off] [--output PATH]"
    );
    println!("  cargo xtask screenshot frames <dir>");
    println!(
        "  cargo xtask screenshot sheet <dir> [--window A..B] [--every N] [--columns N] [--output PATH]"
    );
    println!(
        "  cargo xtask screenshot clip <dir> [--window A..B] [--format mp4|gif] [--output PATH]"
    );
}

fn print_screenshot_subcommand_help(subcmd: &str) -> Result<()> {
    match subcmd {
        "list" => print_screenshot_list_help(),
        "live" => print_screenshot_live_help(),
        "pane" => print_screenshot_pane_help(),
        "scenario" => print_screenshot_scenario_help(),
        "frames" => print_screenshot_frames_help(),
        "sheet" => print_screenshot_sheet_help(),
        "clip" => print_screenshot_clip_help(),
        other => bail!("unknown screenshot subcommand `{other}`"),
    }
    Ok(())
}

#[expect(
    clippy::print_stdout,
    reason = "xtask screenshot help text is a command stdout contract"
)]
fn print_screenshot_list_help() {
    println!("cargo xtask screenshot list");
    println!();
    println!("Print the current `rimz pane list --json` output.");
}

#[expect(
    clippy::print_stdout,
    reason = "xtask screenshot help text is a command stdout contract"
)]
fn print_screenshot_live_help() {
    println!("cargo xtask screenshot live [--lines N] [--output PATH]");
    println!();
    println!("Capture the live rimz-sidebar pane without focusing it and render a PNG.");
}

#[expect(
    clippy::print_stdout,
    reason = "xtask screenshot help text is a command stdout contract"
)]
fn print_screenshot_pane_help() {
    println!("cargo xtask screenshot pane <id> [--lines N] [--output PATH]");
    println!();
    println!("Capture any pane by normalized pane id and render a PNG.");
}

#[expect(
    clippy::print_stdout,
    reason = "xtask screenshot help text is a command stdout contract"
)]
fn print_screenshot_scenario_help() {
    println!(
        "cargo xtask screenshot scenario <file.scn> [--at TIME] [--width W] [--height H] [--theme-mode auto|truecolor|256] [--theme-scheme NAME] [--pixel auto|off] [--output PATH]"
    );
    println!();
    println!("Play a scenario to --at (default 0s, --pixel auto by default) and write a PNG.");
}

#[expect(
    clippy::print_stdout,
    reason = "xtask screenshot help text is a command stdout contract"
)]
fn print_screenshot_frames_help() {
    println!("cargo xtask screenshot frames <dir>");
    println!();
    println!(
        "Write a PNG beside every .ansi frame in <dir> (sidebar play --frames or palette fixture exports)."
    );
}

#[expect(
    clippy::print_stdout,
    reason = "xtask screenshot help text is a command stdout contract"
)]
fn print_screenshot_sheet_help() {
    println!(
        "cargo xtask screenshot sheet <dir> [--window A..B] [--every N] [--columns N] [--output PATH]"
    );
    println!();
    println!(
        "Compose a half-scale PNG contact sheet per scenario from a sidebar play --frames export."
    );
}

#[expect(
    clippy::print_stdout,
    reason = "xtask screenshot help text is a command stdout contract"
)]
fn print_screenshot_clip_help() {
    println!(
        "cargo xtask screenshot clip <dir> [--window A..B] [--format mp4|gif] [--output PATH]"
    );
    println!();
    println!(
        "Encode a scenario-time MP4 (H.264 yuv420p, default) or looping GIF clip per scenario from a sidebar play --frames export."
    );
}

fn parse_capture_screenshot_options(args: &[String]) -> Result<CaptureScreenshotOptions> {
    let mut opts = CaptureScreenshotOptions::default();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--lines" => {
                let value = required_option_value(args, index, "--lines")?;
                opts.lines = Some(parse_u16_flag(value, "--lines")?);
                index += 2;
            }
            "-o" | "--output" => {
                let value = required_option_value(args, index, "--output")?;
                opts.output = Some(PathBuf::from(value));
                index += 2;
            }
            other => bail!("unknown screenshot option `{other}`"),
        }
    }
    Ok(opts)
}

fn parse_scenario_screenshot_options(args: &[String]) -> Result<ScenarioScreenshotOptions> {
    let Some(file) = args.first().filter(|arg| !arg.starts_with('-')) else {
        bail!("screenshot scenario requires a .scn file");
    };
    let mut opts = ScenarioScreenshotOptions {
        file: PathBuf::from(file),
        at: "0s".to_owned(),
        width: None,
        height: None,
        theme_mode: None,
        theme_scheme: None,
        pixel: PixelOption::Auto,
        output: None,
    };
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--at" => {
                opts.at = required_option_value(args, index, "--at")?.to_owned();
                index += 2;
            }
            "--width" => {
                let value = required_option_value(args, index, "--width")?;
                opts.width = Some(parse_u16_flag(value, "--width")?);
                index += 2;
            }
            "--height" => {
                let value = required_option_value(args, index, "--height")?;
                opts.height = Some(parse_u16_flag(value, "--height")?);
                index += 2;
            }
            "--theme-mode" => {
                let value = required_option_value(args, index, "--theme-mode")?;
                opts.theme_mode = Some(value.to_owned());
                index += 2;
            }
            "--theme-scheme" => {
                let value = required_option_value(args, index, "--theme-scheme")?;
                opts.theme_scheme = Some(value.to_owned());
                index += 2;
            }
            "--pixel" => {
                let value = required_option_value(args, index, "--pixel")?;
                opts.pixel = parse_pixel_flag(value)?;
                index += 2;
            }
            "-o" | "--output" => {
                let value = required_option_value(args, index, "--output")?;
                opts.output = Some(PathBuf::from(value));
                index += 2;
            }
            other => bail!("unknown screenshot option `{other}`"),
        }
    }
    Ok(opts)
}

fn required_option_value<'a>(args: &'a [String], index: usize, flag: &str) -> Result<&'a str> {
    args.get(index + 1)
        .map(String::as_str)
        .filter(|value| !value.starts_with('-'))
        .with_context(|| format!("{flag} requires a value"))
}

fn parse_u16_flag(value: &str, flag: &str) -> Result<u16> {
    value
        .parse::<u16>()
        .with_context(|| format!("parsing {flag} value `{value}`"))
}

fn parse_pixel_flag(value: &str) -> Result<PixelOption> {
    match value {
        "auto" => Ok(PixelOption::Auto),
        "off" => Ok(PixelOption::Off),
        _ => bail!("invalid --pixel value `{value}`: use `auto` or `off`"),
    }
}

fn parse_clip_format_flag(value: &str) -> Result<clip::ClipFormat> {
    match value {
        "mp4" => Ok(clip::ClipFormat::Mp4),
        "gif" => Ok(clip::ClipFormat::Gif),
        _ => bail!("invalid --format value `{value}`: use `mp4` or `gif`"),
    }
}

fn ensure_no_extra_args(command: &str, args: &[String]) -> Result<()> {
    if args.is_empty() {
        return Ok(());
    }
    bail!("{command} takes no arguments")
}

fn capture_pane_ansi(root: &Path, pane_id: &str, lines: Option<u16>) -> Result<Vec<u8>> {
    let mut args = os_args(["pane", "capture", pane_id, "--ansi"]);
    if let Some(lines) = lines {
        args.push(OsString::from("--lines"));
        args.push(OsString::from(lines.to_string()));
    }
    rimz_output(root, &args)
}

fn scenario_play_args(opts: &ScenarioScreenshotOptions) -> Vec<OsString> {
    let mut args = os_args(["sidebar", "play"]);
    args.push(opts.file.as_os_str().to_owned());
    args.extend(os_args(["--at", &opts.at, "--ansi"]));
    args.extend(os_args(["--pixel", opts.pixel.as_str()]));
    for (flag, value) in [("--width", opts.width), ("--height", opts.height)] {
        if let Some(value) = value {
            args.extend(os_args([flag, &value.to_string()]));
        }
    }
    for (flag, value) in [
        ("--theme-mode", opts.theme_mode.as_deref()),
        ("--theme-scheme", opts.theme_scheme.as_deref()),
    ] {
        if let Some(value) = value {
            args.extend(os_args([flag, value]));
        }
    }
    args
}

fn render_scenario_ansi(root: &Path, opts: &ScenarioScreenshotOptions) -> Result<Vec<u8>> {
    let args = scenario_play_args(opts);
    rimz_output_with_env(root, &args, &[("COLORTERM", "truecolor")], &["NO_COLOR"])
}

fn render_frames(root: &Path, directory: &Path) -> Result<()> {
    let mut glyphs = GlyphPrerequisiteCache::default();
    render_frames_with_glyphs(root, directory, &mut glyphs)
}

fn render_frames_with_glyphs(
    root: &Path,
    directory: &Path,
    glyphs: &mut GlyphPrerequisiteCache,
) -> Result<()> {
    let mut entries = fs::read_dir(directory)
        .with_context(|| format!("reading frame directory {}", directory.display()))?
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            render_frames_with_glyphs(root, &path, glyphs)?;
            continue;
        }
        if !kind.is_file() || path.extension().and_then(OsStr::to_str) != Some("ansi") {
            continue;
        }
        let output = path.with_extension("png");
        let ansi = fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        write_screenshot_png(root, &ansi, &output, glyphs)?;
        print_screenshot_path(&output);
    }
    Ok(())
}

fn render_sheets(root: &Path, opts: &SheetScreenshotOptions) -> Result<()> {
    render_sheets_with(root, opts, rasterize_svg_to_png)
}

fn render_sheets_with(
    root: &Path,
    opts: &SheetScreenshotOptions,
    mut rasterize: impl FnMut(&Path, &str, &Path, PngDensity) -> Result<()>,
) -> Result<()> {
    let base_dir = root.join(&opts.dir);
    let scenarios = index::discover_scenarios(&base_dir)?;
    let planned = plan_scenario_outputs(
        root,
        &base_dir,
        &scenarios,
        opts.output.as_deref(),
        "sheet",
        "png",
    )?;
    let mut glyphs = GlyphPrerequisiteCache::default();
    for item in planned {
        let rows = index::read_index(&item.scenario_dir)?;
        let selected = index::select_frames(&item.scenario_dir, rows, opts.window, opts.every)?;
        let frames = index::load_rendered_frames(&item.scenario_dir, selected, |grid| {
            glyphs.ensure_for_grid(grid)
        })?;
        let rendered = sheet::build_sheet_svg(&item.label, &frames, opts.columns)?;
        rasterize(root, &rendered.svg, &item.output, PngDensity::Untagged)?;
        print_screenshot_path(&item.output);
    }
    Ok(())
}

fn render_clips(root: &Path, opts: &ClipScreenshotOptions) -> Result<()> {
    let base_dir = root.join(&opts.dir);
    let scenarios = index::discover_scenarios(&base_dir)?;
    let planned = plan_scenario_outputs(
        root,
        &base_dir,
        &scenarios,
        opts.output.as_deref(),
        "clip",
        opts.format.ext(),
    )?;
    let mut glyphs = GlyphPrerequisiteCache::default();
    for item in planned {
        let rows = index::read_index(&item.scenario_dir)?;
        let selected = index::select_frames(&item.scenario_dir, rows, opts.window, 1)?;
        let frames = index::load_rendered_frames(&item.scenario_dir, selected, |grid| {
            glyphs.ensure_for_grid(grid)
        })?;
        clip::encode_clip(root, &item.scenario_dir, &frames, &item.output, opts.format)?;
        print_screenshot_path(&item.output);
    }
    Ok(())
}

fn ensure_screenshot_prerequisites() -> Result<()> {
    check_prerequisites_with(tool_available, cascadia_font_available)
}

fn ensure_clip_prerequisites() -> Result<()> {
    check_clip_prerequisites_with(tool_available, cascadia_font_available)
}

fn tool_available(name: &str, version_flag: &str) -> Result<bool> {
    let status = Command::new(name)
        .arg(version_flag)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    Ok(matches!(status, Ok(status) if status.success()))
}

fn check_prerequisites_with(
    mut has_tool: impl FnMut(&str, &str) -> Result<bool>,
    mut has_font: impl FnMut() -> Result<bool>,
) -> Result<()> {
    if !has_tool("rsvg-convert", "--version")? {
        bail!(
            "{}",
            screenshot_bootstrap_message("rsvg-convert is not installed")
        );
    }
    if !has_font()? {
        bail!(
            "{}",
            screenshot_bootstrap_message("Cascadia Code NF is not installed")
        );
    }
    Ok(())
}

#[derive(Default)]
struct GlyphPrerequisiteCache {
    available: std::collections::HashMap<char, bool>,
}

impl GlyphPrerequisiteCache {
    fn ensure_for_grid(&mut self, grid: &ansi::Grid) -> Result<()> {
        self.ensure_for_grid_with(grid, glyph_font_available)
    }

    fn ensure_for_grid_with(
        &mut self,
        grid: &ansi::Grid,
        mut has_glyph_font: impl FnMut(char) -> Result<bool>,
    ) -> Result<()> {
        check_grid_symbol_glyphs_with(grid, |glyph| {
            if let Some(&cached) = self.available.get(&glyph) {
                return Ok(cached);
            }
            let present = has_glyph_font(glyph)?;
            self.available.insert(glyph, present);
            Ok(present)
        })
    }
}

fn check_grid_symbol_glyphs_with(
    grid: &ansi::Grid,
    mut has_glyph_font: impl FnMut(char) -> Result<bool>,
) -> Result<()> {
    let mut missing = Vec::new();
    for glyph in REQUIRED_SYMBOL_GLYPHS {
        if grid.contains_char(glyph) && !has_glyph_font(glyph)? {
            missing.push(glyph);
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    bail!(
        "{}",
        screenshot_bootstrap_message(&missing_symbol_glyphs_reason(&missing))
    );
}

fn missing_symbol_glyphs_reason(missing: &[char]) -> String {
    let formatted: Vec<String> = missing
        .iter()
        .map(|&ch| format!("{ch} (U+{:04X})", u32::from(ch)))
        .collect();
    match formatted.as_slice() {
        [single] => format!(
            "the frame uses sidebar symbol glyph {single}, which is not covered by installed fonts"
        ),
        _ => format!(
            "the frame uses sidebar symbol glyphs {}, which are not covered by installed fonts",
            formatted.join(" and ")
        ),
    }
}

fn check_clip_prerequisites_with(
    mut has_tool: impl FnMut(&str, &str) -> Result<bool>,
    has_font: impl FnMut() -> Result<bool>,
) -> Result<()> {
    check_prerequisites_with(&mut has_tool, has_font)?;
    if !has_tool("ffmpeg", "-version")? {
        bail!("{}", ffmpeg_bootstrap_message("ffmpeg is not installed"));
    }
    Ok(())
}

fn glyph_font_available(glyph: char) -> Result<bool> {
    let pattern = format!(":charset={:x}", u32::from(glyph));
    let output = match Command::new("fc-list")
        .args([pattern.as_str(), "family"])
        .output()
    {
        Ok(output) => output,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err).context("running fc-list"),
    };
    if !output.status.success() {
        return Ok(false);
    }
    Ok(!String::from_utf8_lossy(&output.stdout).trim().is_empty())
}

fn cascadia_font_available() -> Result<bool> {
    let output = match Command::new("fc-match")
        .args(["-f", "%{family}\n", "Cascadia Code NF"])
        .output()
    {
        Ok(output) => output,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err).context("running fc-match"),
    };
    if !output.status.success() {
        return Ok(false);
    }
    let family = String::from_utf8_lossy(&output.stdout);
    Ok(is_cascadia_font_family(&family))
}

fn screenshot_bootstrap_message(reason: &str) -> String {
    format!(
        "{reason}\n\nInstall screenshot prerequisites:\n  mkdir -p ~/.local/share/fonts\n  sudo apt-get install -y librsvg2-bin unzip fonts-noto-core\n  tmp=\"$(mktemp -d)\"\n  curl -fsSL -o \"$tmp/cascadia.zip\" https://github.com/microsoft/cascadia-code/releases/download/v{CASCADIA_CODE_VERSION}/CascadiaCode-{CASCADIA_CODE_VERSION}.zip\n  unzip -j -o \"$tmp/cascadia.zip\" 'ttf/static/CascadiaCodeNF-*.ttf' -d ~/.local/share/fonts\n  curl -fsSL https://github.com/ryanoasis/nerd-fonts/releases/download/v{NERD_FONTS_VERSION}/JetBrainsMono.tar.xz | tar -xJ -C ~/.local/share/fonts\n  fc-cache -f\n  rsvg-convert --version\n  fc-match \"Cascadia Code NF\"\n  fc-list ':charset=2442' family\n  fc-list ':charset=29c9' family\n  # Optional, for `cargo xtask screenshot clip` (MP4 and GIF export):\n  sudo apt-get install -y ffmpeg"
    )
}

fn ffmpeg_bootstrap_message(reason: &str) -> String {
    format!(
        "{reason}\n\nInstall ffmpeg for `cargo xtask screenshot clip`:\n  sudo apt-get install -y ffmpeg\n  ffmpeg -version"
    )
}

fn screenshot_output_path(root: &Path, output: Option<PathBuf>, label: &str) -> Result<PathBuf> {
    output_path_with_ext(root, output, label, "png", "screenshot")
}

fn unix_timestamp_secs() -> Result<u64> {
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .context("system clock before Unix epoch")?
        .as_secs())
}

fn output_path_with_ext(
    root: &Path,
    output: Option<PathBuf>,
    label: &str,
    ext: &str,
    command: &str,
) -> Result<PathBuf> {
    output_path_with_ext_and_stamp(root, output, label, ext, command, unix_timestamp_secs()?)
}

fn output_path_with_ext_and_stamp(
    root: &Path,
    output: Option<PathBuf>,
    label: &str,
    ext: &str,
    command: &str,
    stamp: u64,
) -> Result<PathBuf> {
    let path = match output {
        Some(path) if path.is_absolute() => path,
        Some(path) => root.join(path),
        None => root.join(SCREENSHOT_DIR).join(format!(
            "rimz-sidebar-{}-{stamp}-{}.{ext}",
            sanitize_file_stem(label),
            process::id()
        )),
    };
    if path.extension().and_then(OsStr::to_str) != Some(ext) {
        bail!(
            "{command} output path must end in .{ext}: {}",
            path.display()
        );
    }
    Ok(path)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ScenarioOutput {
    scenario_dir: PathBuf,
    label: String,
    output: PathBuf,
}

fn plan_scenario_outputs(
    root: &Path,
    base_dir: &Path,
    scenarios: &[PathBuf],
    output: Option<&Path>,
    command: &str,
    ext: &str,
) -> Result<Vec<ScenarioOutput>> {
    validate_multi_scenario_output(base_dir, scenarios, output)?;
    let stamp = unix_timestamp_secs()?;
    let mut seen: std::collections::HashMap<PathBuf, &Path> = std::collections::HashMap::new();
    let mut planned = Vec::with_capacity(scenarios.len());
    for scenario_dir in scenarios {
        let label = index::scenario_label(base_dir, scenario_dir);
        let path = output_path_with_ext_and_stamp(
            root,
            output.map(Path::to_path_buf),
            &format!("{command}-{label}"),
            ext,
            command,
            stamp,
        )?;
        if let Some(previous) = seen.insert(path.clone(), scenario_dir.as_path()) {
            bail!(
                "scenarios {} and {} would write the same default {command} output path {}; run `cargo xtask screenshot {command}` on each scenario directory separately",
                previous.display(),
                scenario_dir.display(),
                path.display()
            );
        }
        planned.push(ScenarioOutput {
            scenario_dir: scenario_dir.clone(),
            label,
            output: path,
        });
    }
    Ok(planned)
}

fn validate_multi_scenario_output(
    base_dir: &Path,
    scenarios: &[PathBuf],
    output: Option<&Path>,
) -> Result<()> {
    if output.is_some() && scenarios.len() > 1 {
        bail!(
            "--output cannot be used with {} scenarios under {}; target one scenario directory or omit --output so each writes under {SCREENSHOT_DIR}/",
            scenarios.len(),
            base_dir.display()
        );
    }
    Ok(())
}

fn is_cascadia_font_family(family: &str) -> bool {
    family.to_lowercase().contains("cascadia code nf")
}

/// Run `tool` writing to a staged file beside `output`, verify the file exists, run
/// `finalize` on the staged path, and rename it into place; remove the staged file on any error.
fn run_tool_to_staged_output(
    root: &Path,
    tool: &str,
    output: &Path,
    ext: &str,
    build_args: impl FnOnce(&Path) -> Vec<OsString>,
    finalize: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let parent = output
        .parent()
        .with_context(|| format!("{} has no parent directory", output.display()))?;
    fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let file_name = output
        .file_name()
        .with_context(|| format!("{} has no file name", output.display()))?
        .to_string_lossy();
    let staged = parent.join(format!(".{file_name}.tmp.{}.{ext}", process::id()));
    remove_stale_file(&staged)?;

    let args = build_args(&staged);
    let run_result = (|| -> Result<()> {
        let status = Command::new(tool)
            .args(&args)
            .current_dir(root)
            .status()
            .with_context(|| format!("running `{tool}`"))?;
        ensure_success(tool, &args, status)?;
        if !staged.is_file() {
            bail!("{tool} did not write {}", staged.display());
        }
        finalize(&staged)?;
        fs::rename(&staged, output).with_context(|| format!("installing {}", output.display()))?;
        Ok(())
    })();
    if run_result.is_err() {
        let _ = remove_stale_file(&staged);
    }
    run_result
}

/// Rasterize an SVG document to a PNG through `rsvg-convert`, writing the
/// intermediate SVG in a temporary directory and staging the PNG beside `output`
/// (with any requested density tag applied) before renaming it into place.
fn rasterize_svg_to_png(root: &Path, svg: &str, output: &Path, density: PngDensity) -> Result<()> {
    rasterize_svg_to_png_with(root, "rsvg-convert", svg, output, density)
}

fn rasterize_svg_to_png_with(
    root: &Path,
    rsvg_tool: &str,
    svg: &str,
    output: &Path,
    density: PngDensity,
) -> Result<()> {
    let temp_dir = tempfile::tempdir().context("creating temporary SVG directory")?;
    let temp_svg = temp_dir.path().join("frame.svg");
    fs::write(&temp_svg, svg.as_bytes())
        .with_context(|| format!("writing {}", temp_svg.display()))?;
    run_tool_to_staged_output(
        root,
        rsvg_tool,
        output,
        "png",
        |staged| {
            vec![
                OsString::from("-o"),
                staged.as_os_str().to_owned(),
                temp_svg.as_os_str().to_owned(),
            ]
        },
        |staged| match density {
            PngDensity::Retina2x => png::write_retina_phys(staged),
            PngDensity::Untagged => Ok(()),
        },
    )
}

fn write_screenshot_png(
    root: &Path,
    ansi: &[u8],
    output: &Path,
    glyphs: &mut GlyphPrerequisiteCache,
) -> Result<()> {
    write_screenshot_png_with(root, ansi, output, glyphs, rasterize_svg_to_png)
}

fn write_screenshot_png_with(
    root: &Path,
    ansi: &[u8],
    output: &Path,
    glyphs: &mut GlyphPrerequisiteCache,
    mut rasterize: impl FnMut(&Path, &str, &Path, PngDensity) -> Result<()>,
) -> Result<()> {
    let grid = ansi::parse_ansi(ansi);
    glyphs.ensure_for_grid(&grid)?;
    let rendered = svg::render_grid_to_svg(&grid)
        .with_context(|| format!("screenshot capture failed for {}", output.display()))?;
    rasterize(root, &rendered.svg, output, PngDensity::Retina2x)
}

fn rimz_status(root: &Path, args: &[OsString]) -> Result<()> {
    let status = rimz_command(root, args)
        .status()
        .context("running `rimz`")?;
    ensure_success("rimz", args, status)
}

fn rimz_output(root: &Path, args: &[OsString]) -> Result<Vec<u8>> {
    rimz_output_with_env(root, args, &[], &[])
}

fn rimz_output_with_env(
    root: &Path,
    args: &[OsString],
    envs: &[(&str, &str)],
    removed_envs: &[&str],
) -> Result<Vec<u8>> {
    let mut command = rimz_command(root, args);
    command.envs(envs.iter().copied());
    for key in removed_envs {
        command.env_remove(key);
    }
    let output = command.output().context("running `rimz`")?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let rendered_args = args
        .iter()
        .map(|arg| arg.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    let stderr = String::from_utf8_lossy(&output.stderr);
    bail!("command failed: rimz {rendered_args}\n{stderr}");
}

fn rimz_command(root: &Path, args: &[OsString]) -> Command {
    let mut command = if let Some(bin) = env::var_os("RIMZ_BIN") {
        Command::new(bin)
    } else {
        let mut command = Command::new("cargo");
        command.args([
            "run",
            "--quiet",
            "-p",
            "rimz",
            "--bin",
            "rimz",
            "--features",
            "testkit",
            "--",
        ]);
        command
    };
    command.args(args).current_dir(root);
    command
}

fn os_args<const N: usize>(args: [&str; N]) -> Vec<OsString> {
    args.into_iter().map(OsString::from).collect()
}

fn sanitize_file_stem(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            out.push(ch);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_owned()
}

#[expect(
    clippy::print_stdout,
    reason = "screenshot command prints the produced image path"
)]
fn print_screenshot_path(path: &Path) {
    println!("{}", path.display());
}

fn parse_sheet_screenshot_options(args: &[String]) -> Result<SheetScreenshotOptions> {
    let Some(dir) = args.first().filter(|arg| !arg.starts_with('-')) else {
        bail!("screenshot sheet requires a --frames directory");
    };
    let mut opts = SheetScreenshotOptions {
        dir: PathBuf::from(dir),
        window: None,
        every: 1,
        columns: sheet::DEFAULT_SHEET_COLUMNS,
        output: None,
    };
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--window" => {
                let value = required_option_value(args, index, "--window")?;
                opts.window = Some(index::parse_window(value)?);
                index += 2;
            }
            "--every" => {
                let value = required_option_value(args, index, "--every")?;
                opts.every = parse_positive_usize_flag(value, "--every")?;
                index += 2;
            }
            "--columns" => {
                let value = required_option_value(args, index, "--columns")?;
                opts.columns = parse_positive_usize_flag(value, "--columns")?;
                index += 2;
            }
            "-o" | "--output" => {
                let value = required_option_value(args, index, "--output")?;
                opts.output = Some(PathBuf::from(value));
                index += 2;
            }
            other => bail!("unknown screenshot sheet option `{other}`"),
        }
    }
    Ok(opts)
}

fn parse_clip_screenshot_options(args: &[String]) -> Result<ClipScreenshotOptions> {
    let Some(dir) = args.first().filter(|arg| !arg.starts_with('-')) else {
        bail!("screenshot clip requires a --frames directory");
    };
    let mut opts = ClipScreenshotOptions {
        dir: PathBuf::from(dir),
        window: None,
        format: clip::ClipFormat::Mp4,
        output: None,
    };
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--window" => {
                let value = required_option_value(args, index, "--window")?;
                opts.window = Some(index::parse_window(value)?);
                index += 2;
            }
            "--format" => {
                let value = required_option_value(args, index, "--format")?;
                opts.format = parse_clip_format_flag(value)?;
                index += 2;
            }
            "-o" | "--output" => {
                let value = required_option_value(args, index, "--output")?;
                opts.output = Some(PathBuf::from(value));
                index += 2;
            }
            other => bail!("unknown screenshot clip option `{other}`"),
        }
    }
    Ok(opts)
}

fn parse_positive_usize_flag(value: &str, flag: &str) -> Result<usize> {
    match value.parse::<usize>() {
        Ok(n) if n >= 1 => Ok(n),
        _ => bail!("invalid {flag} value `{value}`: use a positive integer (1 or greater)"),
    }
}

#[cfg(test)]
mod tests;
