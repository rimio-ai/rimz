//! Scenario playback through the attachment loop, with disposable per-pass runtime state.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use ratatui::Terminal;
use serde::Serialize;
use unicode_width::UnicodeWidthStr;

use crate::sidebar::scenario::{Action, Scenario, ScenarioError, UiAction};
use crate::sidebar_pane::pixel::PixelRenderCaps;
use crate::sidebar_pane::pixel::capture::{
    CapturedImage, CapturedImages, KittyBlockCache, PlaceholderCell, row_placeholders,
};
use crate::sidebar_pane::render::SectionLabel;
use crate::{PaneId, RuntimePaths, SidebarInstanceId};

use super::clock::LoopClock;
use super::fetch::{FetchHandle, FetchPhase, FetchRequest, FetchUpdate, SnapshotSource};
use super::inbox::WakeupInbox;
use super::input::Wakeup;
use super::loop_state::LoopState;
use super::{PaneBackend, RoomConfig, ServeConfig};

mod live;
#[cfg(test)]
mod tests;

/// Cell height-to-width ratio for headless `--pixel auto` capture: matches
/// `xtask/src/screenshot/svg.rs::CELL_HEIGHT_PX` (32) over
/// `xtask/src/screenshot/svg.rs::CELL_WIDTH_PX` (15), which quantizes to
/// `CellAspect` 256/120 exactly.
const CAPTURE_CELL_ASPECT: f32 = 32.0 / 15.0;

/// Wall-clock ceiling for settling cold provider logo rasterization on one
/// headless `--pixel auto` frame.
const LOGO_SETTLE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Default)]
pub struct PlayOptions {
    pub at: Option<Duration>,
    pub frames: Option<PathBuf>,
    pub motion: Option<std::ops::Range<Duration>>,
    pub ansi: bool,
    pub section: Option<String>,
    pub height: Option<u16>,
    pub width: Option<u16>,
    pub theme_mode: Option<crate::config::ThemeMode>,
    pub theme_scheme: Option<String>,
    pub pixel: Option<crate::config::PixelMode>,
}

#[derive(Debug, thiserror::Error)]
pub enum PlayError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Scenario(#[from] ScenarioError),
    #[error(transparent)]
    Loop(#[from] super::SidebarAppErr),
    #[error("{0}")]
    Invalid(String),
}

type Result<T> = std::result::Result<T, PlayError>;

fn load(path: &Path) -> Result<(Scenario, String)> {
    let source = std::fs::read_to_string(path)?;
    let name = path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("scenario");
    Ok((Scenario::parse(name, &source)?, source))
}

pub fn play(files: &[PathBuf], options: PlayOptions) -> Result<()> {
    if options.at.is_none() && options.frames.is_none() && !io::stdout().is_terminal() {
        return Err(PlayError::Invalid(
            "sidebar play needs a terminal; use --frames <dir> for headless playback".into(),
        ));
    }
    let scenarios = files
        .iter()
        .map(|path| {
            let (mut scenario, source) = load(path)?;
            scenario.configure_rendering(
                options.width,
                options.theme_mode,
                options.theme_scheme.as_deref(),
            );
            Ok((scenario, source))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut names = BTreeSet::new();
    for (scenario, _) in &scenarios {
        let mut components = Path::new(&scenario.name).components();
        let directory_name = matches!(components.next(), Some(std::path::Component::Normal(_)))
            && components.next().is_none();
        if options.frames.is_some() && (!names.insert(&scenario.name) || !directory_name) {
            return Err(PlayError::Invalid(format!(
                "scenario name {:?} must be unique and a single directory name",
                scenario.name
            )));
        }
    }
    let surface = match options.pixel.unwrap_or(crate::config::PixelMode::Off) {
        crate::config::PixelMode::Auto => Surface::Pixel,
        crate::config::PixelMode::Off => Surface::Text,
    };
    if let Some(at) = options.at {
        let mut out = io::stdout().lock();
        for (scenario, _) in &scenarios {
            let mut column = Column::build(
                scenario,
                options.height,
                options.motion.clone(),
                surface.clone(),
            )?;
            column.run_until(scenario, at, None)?;
            column.warn_pet(scenario)?;
            column.warn_cell_art(scenario)?;
            let frame = column.capture()?;
            if options.ansi {
                frame.write_ansi(
                    &mut out,
                    options.section.as_deref(),
                    &mut KittyBlockCache::default(),
                )?;
            } else {
                writeln!(out, "== {} @ {}s ==", scenario.name, at.as_secs_f64())?;
                out.write_all(frame.text(options.section.as_deref()).as_bytes())?;
            }
        }
        return Ok(());
    }
    if let Some(root) = &options.frames {
        for (scenario, _) in &scenarios {
            let dir = root.join(&scenario.name);
            std::fs::create_dir_all(&dir)?;
            let mut writer = Filmstrip::new(&dir)?;
            let mut column = Column::build(
                scenario,
                options.height,
                options.motion.clone(),
                surface.clone(),
            )?;
            column.warn_pet(scenario)?;
            column.warn_cell_art(scenario)?;
            column.run_until(
                scenario,
                scenario.length.saturating_sub(Duration::from_millis(1)),
                Some(&mut |frame| writer.push(frame)),
            )?;
        }
        return Ok(());
    }
    live::serve(files, scenarios)
}

struct RuntimeDir(PathBuf);

impl RuntimeDir {
    fn new() -> io::Result<Self> {
        let path = crate::utils::env::temp_dir().join(format!("rzplay-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for RuntimeDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Column {
    _dir: RuntimeDir,
    runtime: RuntimePaths,
    clock: LoopClock,
    state: LoopState,
    terminal: Terminal<PaneBackend>,
    requests: Receiver<FetchRequest>,
    completion: Arc<AtomicBool>,
    inbox: WakeupInbox,
    at: Duration,
    next: Duration,
    next_tick: Duration,
    next_beat: usize,
    motion: Option<std::ops::Range<Duration>>,
    label: String,
    pending_key: bool,
    pending_ui: Vec<usize>,
    surface: Surface,
    pet_ready: bool,
}

/// Why a headless `--pixel auto` frame falls back to cell art: the pixel tier
/// draws only truecolor tones, and never under `NO_COLOR`.
fn cell_art_reason(
    no_color: bool,
    mode: crate::config::ThemeMode,
    truecolor: bool,
) -> Option<&'static str> {
    if no_color {
        return Some("NO_COLOR is set");
    }
    match mode.depth(truecolor) {
        crate::config::ColorDepth::Truecolor => None,
        crate::config::ColorDepth::Indexed if mode == crate::config::ThemeMode::Indexed => {
            Some("the theme mode is 256")
        }
        crate::config::ColorDepth::Indexed => {
            Some("the environment reports no truecolor; set COLORTERM=truecolor")
        }
    }
}

/// Rendering target for a scenario playback column.
#[derive(Clone)]
enum Surface {
    /// Headless cell-only playback (`--pixel off`, the default).
    Text,
    /// Headless pixel playback (`--pixel auto`): draws kitty placeholders at
    /// [`CAPTURE_CELL_ASPECT`] in a disposable per-column slot pool and emits
    /// standalone image blocks into captured `.ansi` frames.
    Pixel,
    /// Interactive playback on the contributor's terminal; `slots` holds the
    /// user-wide pixel slot locks shared with every sidebar.
    Live {
        caps: PixelRenderCaps,
        slots: Box<RuntimePaths>,
    },
}

impl Surface {
    fn apply_snapshot(&self, snapshot: &mut crate::store::snapshot::SidebarSnapshot) {
        match self {
            Self::Text => {
                snapshot.theme.display.pixel = crate::config::PixelMode::Off;
            }
            Self::Pixel => {
                snapshot.theme.display.pixel = crate::config::PixelMode::Auto;
                snapshot.theme.pets.cell_aspect =
                    crate::config::CellAspect::from_ratio(CAPTURE_CELL_ASPECT);
            }
            Self::Live { .. } => {}
        }
    }
}

impl Column {
    fn seek(&mut self, scenario: &Scenario, at: Duration) -> Result<()> {
        // The replacement takes its own slot; retire this one's images first.
        self.state.clear_pixel(&mut self.terminal);
        *self = Self::build(
            scenario,
            Some(self.terminal.size()?.height),
            self.motion.clone(),
            self.surface.clone(),
        )?;
        self.run_until(scenario, at, None)
    }

    fn warn_pet(&self, scenario: &Scenario) -> Result<()> {
        if !self.pet_ready {
            writeln!(
                io::stderr(),
                "pet {} unavailable; playing without its body",
                scenario.at(Duration::ZERO).theme.pets.pet
            )?;
        }
        Ok(())
    }

    fn warn_cell_art(&self, scenario: &Scenario) -> Result<()> {
        if !matches!(self.surface, Surface::Pixel) {
            return Ok(());
        }
        let mode = scenario.at(Duration::ZERO).theme.effective_theme_mode();
        if let Some(reason) = cell_art_reason(crate::tui::no_color(), mode, crate::tui::truecolor())
        {
            writeln!(io::stderr(), "--pixel auto draws cell art: {reason}")?;
        }
        Ok(())
    }

    #[cfg(test)]
    fn new(
        scenario: &Scenario,
        height: Option<u16>,
        motion: Option<std::ops::Range<Duration>>,
    ) -> Result<Self> {
        Self::build(scenario, height, motion, Surface::Text)
    }

    fn build(
        scenario: &Scenario,
        height: Option<u16>,
        motion: Option<std::ops::Range<Duration>>,
        surface: Surface,
    ) -> Result<Self> {
        let dir = RuntimeDir::new()?;
        let mut snapshot = scenario.at(Duration::ZERO);
        surface.apply_snapshot(&mut snapshot);
        let runtime = RuntimePaths::under(snapshot.workspace_id.clone(), &dir.0)
            .map_err(super::SidebarAppErr::from)?;
        let clock = LoopClock::play(snapshot.now);
        let (tx, requests) = mpsc::channel();
        let height = height.unwrap_or(scenario.height);
        let config = ServeConfig {
            room: RoomConfig {
                workspace_id: snapshot.workspace_id.clone(),
                mux: crate::MuxName::Zellij,
                session_name: "scenario".into(),
                tick_seconds: 1,
                timezone: jiff::tz::TimeZone::UTC,
                notification_prefs: Default::default(),
            },
            instance_id: SidebarInstanceId::new(),
            tick_seconds: 1,
            refresh_ms_override: None,
            own_pane: PaneId::from_parts(crate::MuxName::Zellij, "sidebar_play"),
        };
        let (caps, slots) = match &surface {
            Surface::Text => (PixelRenderCaps::default(), runtime.clone()),
            Surface::Pixel => (
                PixelRenderCaps {
                    pixel_transport: true,
                    kitty_clients: true,
                },
                runtime.clone(),
            ),
            Surface::Live { caps, slots } => (*caps, RuntimePaths::clone(slots)),
        };
        let completion: Arc<AtomicBool> = Arc::default();
        let mut state = LoopState::new(
            clock.clone(),
            config,
            None,
            runtime.clone(),
            runtime.sidebar_host_wake_socket_path(crate::MuxName::Zellij, "scenario"),
            crate::diag::DiagSink::disabled(),
            FetchHandle::new(tx, completion.clone()),
            Some(scenario.width),
            mpsc::sync_channel(64).0,
            caps,
            slots,
        );
        match &surface {
            Surface::Pixel => state.play_on_own_screen(true),
            Surface::Live { .. } => state.play_on_own_screen(false),
            Surface::Text => {}
        }
        let pet_ready = state.prepare_play_pet(&snapshot);
        let mut backend = PaneBackend::captured(scenario.width, height);
        if matches!(surface, Surface::Live { .. }) {
            backend.play_output(io::stdout());
        }
        let terminal = Terminal::new(backend)?;
        Ok(Self {
            _dir: dir,
            runtime,
            clock,
            state,
            terminal,
            requests,
            completion,
            inbox: WakeupInbox::new(mpsc::channel().1),
            at: Duration::ZERO,
            next: Duration::ZERO,
            next_tick: Duration::ZERO,
            next_beat: 0,
            motion,
            label: "opening".into(),
            pending_key: true,
            pending_ui: Vec::new(),
            surface,
            pet_ready,
        })
    }

    fn send(&mut self, scenario: &Scenario) {
        self.state.pane.effects.flush();
        let mut snapshot = scenario.at(self.at);
        self.surface.apply_snapshot(&mut snapshot);
        crate::sidebar::engine::reconcile_final_fold(&self.runtime, &mut snapshot);
        let mut views = self.state.views.registry.lock();
        views.publish(
            FetchUpdate::Snapshot {
                snapshot: Box::new(snapshot),
                phase: FetchPhase::Final,
                source: SnapshotSource::Produced,
            },
            self.clock.now(),
        );
        drop(views);
        self.completion.store(true, Ordering::Release);
    }

    fn advance(&mut self, scenario: &Scenario) -> Result<bool> {
        let frozen = self.state.inspect_view(|ui, _| ui.freeze.is_some());
        let (mut painted, mut deadline) =
            self.state.advance(&mut self.inbox, &mut self.terminal)?;
        self.state.pane.effects.flush();
        if self.requests.try_iter().count() > 0 {
            self.send(scenario);
            let result = self.state.advance(&mut self.inbox, &mut self.terminal)?;
            self.state.pane.effects.flush();
            painted |= result.0;
            deadline = result.1;
        }
        self.pending_key |= frozen && self.state.inspect_view(|ui, _| ui.freeze.is_none());
        self.update_next(deadline);
        Ok(painted)
    }

    fn update_next(&mut self, deadline: Instant) {
        self.next = Duration::from_millis(self.at.as_millis() as u64)
            + deadline
                .saturating_duration_since(self.clock.now())
                .max(Duration::from_millis(1));
    }

    fn settle_logos(&mut self) -> Result<()> {
        if !matches!(self.surface, Surface::Pixel) {
            return Ok(());
        }
        const MAX_PASSES: usize = 4;
        for _ in 0..MAX_PASSES {
            let Some(pixels) = self.state.pane.ui.meter_pixels.as_mut() else {
                return Ok(());
            };
            if !pixels.logos.loading() {
                return Ok(());
            }
            if !pixels.logos.settle(LOGO_SETTLE_TIMEOUT) {
                return Err(PlayError::Invalid(format!(
                    "provider logos did not settle within {}s at {}s",
                    LOGO_SETTLE_TIMEOUT.as_secs(),
                    self.at.as_secs_f64(),
                )));
            }
            let deadline = self.state.repaint_play_frame(&mut self.terminal)?;
            self.update_next(deadline);
        }
        if self
            .state
            .pane
            .ui
            .meter_pixels
            .as_ref()
            .is_some_and(|pixels| pixels.logos.loading())
        {
            return Err(PlayError::Invalid(format!(
                "provider logos did not settle after {MAX_PASSES} passes at {}s",
                self.at.as_secs_f64(),
            )));
        }
        Ok(())
    }

    fn run_until(
        &mut self,
        scenario: &Scenario,
        target: Duration,
        mut emit: Option<&mut dyn FnMut(PaintedFrame) -> Result<()>>,
    ) -> Result<()> {
        loop {
            let next_beat = scenario
                .beats
                .get(self.next_beat)
                .map_or(target, |beat| beat.at);
            let next = self.next.min(self.next_tick).min(next_beat).min(target);
            self.clock.advance(Duration::from_millis(
                (next.as_millis() - self.at.as_millis()) as u64,
            ));
            self.at = next;
            self.state.set_play_cosmetic_phase(
                (!self
                    .motion
                    .as_ref()
                    .is_some_and(|range| range.contains(&self.at)))
                .then_some(0),
            );
            let mut changed = self.at == self.next_tick;
            if changed {
                self.next_tick += Duration::from_secs(1);
            }
            let first = self.next_beat;
            while scenario
                .beats
                .get(self.next_beat)
                .is_some_and(|beat| beat.at <= self.at)
            {
                self.label.clone_from(&scenario.beats[self.next_beat].label);
                self.next_beat += 1;
                self.pending_key = true;
                changed = true;
            }
            self.pending_ui.extend(
                (first..self.next_beat)
                    .filter(|index| matches!(scenario.beats[*index].action, Action::Ui(_))),
            );
            if changed {
                self.send(scenario);
            }
            let mut painted = self.advance(scenario)?;
            if !painted && !self.pending_ui.is_empty() {
                // Clock-only delivery can leave no paint due; input still needs fresh geometry.
                self.input(Wakeup::Resize)?;
                painted = true;
            }
            if painted {
                self.settle_logos()?;
                if !self.pending_ui.is_empty() {
                    for index in std::mem::take(&mut self.pending_ui) {
                        let Action::Ui(action) = &scenario.beats[index].action else {
                            continue;
                        };
                        self.ui_action(action)?;
                    }
                    self.advance(scenario)?;
                    self.settle_logos()?;
                }
                if let Some(emit) = emit.as_deref_mut() {
                    let frame = self.capture()?;
                    let key = frame.key;
                    emit(frame)?;
                    self.pending_key &= !key;
                } else if self.pending_key && self.state.play_frame_settled() {
                    self.pending_key = false;
                }
            }
            if self.at >= target {
                return Ok(());
            }
        }
    }

    fn input(&mut self, wakeup: Wakeup) -> Result<()> {
        self.state.on_input(wakeup, &mut self.terminal)?;
        self.settle_logos()
    }

    fn set_delegation(&mut self, row: String, open: bool) -> Result<bool> {
        let target = crate::sidebar_pane::render::HitTarget::ToggleDelegation { row, open };
        let Some((column, row)) = self.state.pane.ui.interactions.line_for_target(&target) else {
            return Ok(false);
        };
        self.input(Wakeup::MouseClick { column, row })?;
        Ok(true)
    }

    fn ui_action(&mut self, action: &UiAction) -> Result<()> {
        match action {
            UiAction::Key(key) => {
                let (mods, key) = key
                    .strip_prefix("ctrl-")
                    .map_or(("-", key.as_str()), |key| ("c", key));
                let code = if key == "space" {
                    "char: ".into()
                } else if key.chars().count() == 1 {
                    format!("char:{key}")
                } else {
                    key.to_owned()
                };
                self.input(super::input::decode_wakeup(
                    format!("press:{mods}:{code}").as_bytes(),
                ))
            }
            UiAction::Scroll { up, count } => {
                for _ in 0..*count {
                    self.input(Wakeup::Scroll { down: !up })?;
                }
                Ok(())
            }
            UiAction::Select(handle)
            | UiAction::Expand(handle)
            | UiAction::Collapse(handle)
            | UiAction::Click(handle) => {
                let target = self.state.inspect_view(|ui, view| {
                    let roster = ui.visible_roster(&view.current);
                    let ordinal = roster.rows().iter().position(|row| {
                        row.as_agent()
                            .is_some_and(|card| card.handle.as_deref() == Some(handle))
                    })?;
                    let row_selected = ui.selected_index == Some(ordinal);
                    Some((
                        ordinal,
                        row_selected,
                        row_selected && ui.entry_cursor.is_none(),
                        roster.rows()[ordinal].id.clone(),
                        roster.len(),
                    ))
                });
                let Some((ordinal, row_selected, card_selected, row, count)) = target else {
                    self.label = format!("{}: @{handle} not on screen", self.label);
                    return Ok(());
                };
                let line = self.state.pane.ui.interactions.line_for_row(ordinal);
                let Some(line) = line else {
                    self.label = format!("{}: @{handle} not on screen", self.label);
                    return Ok(());
                };
                if matches!(action, UiAction::Click(_)) {
                    return self.input(Wakeup::MouseClick {
                        column: 2,
                        row: line as u16,
                    });
                }
                if matches!(action, UiAction::Collapse(_)) {
                    if self.set_delegation(row, false)? {
                        return Ok(());
                    }
                    if row_selected {
                        if count > 1 {
                            let next = if ordinal == 0 { 1 } else { ordinal - 1 };
                            self.input(Wakeup::SelectRow(next))?;
                        } else {
                            self.label =
                                format!("{}: @{handle} is the only selectable row", self.label);
                        }
                    }
                    return Ok(());
                }
                if !card_selected {
                    self.input(Wakeup::SelectRow(ordinal))?;
                }
                if matches!(action, UiAction::Expand(_)) {
                    self.set_delegation(row, true)?;
                }
                Ok(())
            }
        }
    }

    fn capture(&self) -> Result<PaintedFrame> {
        let mut rows = Vec::new();
        let mut referenced = BTreeSet::new();
        for row in self
            .state
            .pane
            .ui
            .frame_rows(self.terminal.backend().buffer())
        {
            let mut ansi = Vec::new();
            row.write_ansi(&mut ansi)?;
            let placeholders = row_placeholders(row.cells());
            referenced.extend(placeholders.iter().map(|cell| cell.image_id));
            rows.push(PaintedRow {
                label: row.label.clone(),
                plain: row.plain_text(),
                ansi,
                placeholders,
            });
        }
        let images = CapturedImages::from_frame(
            &referenced,
            self.state.pane.ui.meter_pixels.as_ref(),
            self.state.visible_pet_image(),
        );
        Ok(PaintedFrame {
            t_ms: self.at.as_millis() as u64,
            beat: self.next_beat.saturating_sub(1),
            label: self.label.clone(),
            key: self.pending_key && self.state.play_frame_settled(),
            motion: self
                .motion
                .as_ref()
                .is_some_and(|range| range.contains(&self.at)),
            rows,
            images,
        })
    }
}

type RowFingerprint<'a> = (
    usize,
    &'a str,
    Vec<(PlaceholderCell, Option<&'a CapturedImage>)>,
);

struct PaintedFrame {
    t_ms: u64,
    beat: usize,
    label: String,
    key: bool,
    motion: bool,
    rows: Vec<PaintedRow>,
    images: CapturedImages,
}

struct PaintedRow {
    label: SectionLabel,
    plain: String,
    ansi: Vec<u8>,
    placeholders: Vec<PlaceholderCell>,
}

impl PaintedFrame {
    fn text(&self, section: Option<&str>) -> String {
        let width = self
            .rows
            .iter()
            .map(|row| row.label.as_str().width())
            .max()
            .unwrap_or(0);
        self.rows
            .iter()
            .filter(|row| section.is_none_or(|section| row.label.matches(section)))
            .map(|row| {
                format!(
                    "{}{} │ {}\n",
                    row.label.as_str(),
                    " ".repeat(width - row.label.as_str().width()),
                    row.plain
                )
            })
            .collect()
    }

    fn write_ansi(
        &self,
        writer: &mut impl Write,
        section: Option<&str>,
        cache: &mut KittyBlockCache,
    ) -> io::Result<()> {
        let written: Vec<&PaintedRow> = self
            .rows
            .iter()
            .filter(|row| section.is_none_or(|section| row.label.matches(section)))
            .collect();
        let ids: BTreeSet<u32> = written
            .iter()
            .flat_map(|row| row.placeholders.iter().map(|cell| cell.image_id))
            .collect();
        let Some((first, rest)) = written.split_first() else {
            return Ok(());
        };
        self.images.write_kitty_blocks(writer, &ids, cache)?;
        writer.write_all(&first.ansi)?;
        for row in rest {
            writer.write_all(&row.ansi)?;
        }
        Ok(())
    }

    fn sections(&self) -> BTreeMap<&str, Vec<RowFingerprint<'_>>> {
        let mut sections = BTreeMap::<_, Vec<_>>::new();
        for (index, row) in self.rows.iter().enumerate() {
            let images = row
                .placeholders
                .iter()
                .map(|cell| (*cell, self.images.get(cell.image_id)))
                .collect();
            sections.entry(row.label.as_str()).or_default().push((
                index,
                row.plain.as_str(),
                images,
            ));
        }
        sections
    }
}

struct Filmstrip<'a> {
    dir: &'a Path,
    index: std::fs::File,
    number: usize,
    previous: Option<PaintedFrame>,
    pending_key: bool,
    block_cache: KittyBlockCache,
}

impl<'a> Filmstrip<'a> {
    fn new(dir: &'a Path) -> Result<Self> {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            if path
                .extension()
                .is_some_and(|ext| ext == "txt" || ext == "ansi" || ext == "png")
                && path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .is_some_and(|stem| {
                        stem.len() >= 4 && stem.bytes().all(|byte| byte.is_ascii_digit())
                    })
            {
                std::fs::remove_file(path)?;
            }
        }
        Ok(Self {
            dir,
            index: std::fs::File::create(dir.join("index.jsonl"))?,
            number: 0,
            previous: None,
            pending_key: false,
            block_cache: KittyBlockCache::default(),
        })
    }

    fn push(&mut self, frame: PaintedFrame) -> Result<()> {
        self.pending_key |= frame.key;
        let current = frame.sections();
        let previous = self
            .previous
            .as_ref()
            .map(PaintedFrame::sections)
            .unwrap_or_default();
        let changed: Vec<_> = current
            .keys()
            .chain(previous.keys())
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|label| current.get(label) != previous.get(label))
            .collect();
        if changed.is_empty() && !frame.motion && !frame.key {
            return Ok(());
        }
        let key = self.pending_key;
        self.pending_key = false;
        let text = format!("{:04}.txt", self.number);
        let ansi = (key || frame.motion).then(|| format!("{:04}.ansi", self.number));
        std::fs::write(self.dir.join(&text), frame.text(None))?;
        if let Some(ansi) = &ansi {
            frame.write_ansi(
                &mut std::fs::File::create(self.dir.join(ansi))?,
                None,
                &mut self.block_cache,
            )?;
        }
        #[derive(Serialize)]
        struct Entry<'a> {
            frame: usize,
            t_ms: u64,
            beat: usize,
            label: &'a str,
            changed: Vec<&'a str>,
            key: bool,
            text: String,
            ansi: Option<String>,
        }
        let entry = Entry {
            frame: self.number,
            t_ms: frame.t_ms,
            beat: frame.beat,
            label: &frame.label,
            changed,
            key,
            text,
            ansi,
        };
        serde_json::to_writer(&mut self.index, &entry).map_err(io::Error::other)?;
        writeln!(self.index)?;
        self.number += 1;
        self.previous = Some(frame);
        Ok(())
    }
}
