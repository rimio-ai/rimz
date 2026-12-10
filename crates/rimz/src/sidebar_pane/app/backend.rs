//! Terminal backend for one sidebar pane, bound to an owned output fd rather than the process
//! terminal, so the room host can paint a pane whose tty it does not hold.
//!
//! Drawing goes through crossterm's encoder; geometry is read from the fd, and the cursor query
//! is answered from the last position set, because crossterm's own answers round-trip the
//! controlling tty a detached host lacks. A pane the mux has not laid out yet reports `0x0`:
//! such a pane is unsized, and everything written to it is dropped until a read finds it sized.
//! Output that is no terminal at all (a pipe, a file) has no geometry to wait for and is written
//! as it comes. `begin_frame` holds writes until `take_frame`. A non-empty frame is one
//! synchronized update when it wrote graphics, cleared the whole pane, or changed at least half
//! of its touched rows' drawn width. Sparse animation stays bare; there is no size floor.

use std::cell::Cell;
use std::io::{self, BufWriter, Write};
use std::os::fd::OwnedFd;

use ratatui::backend::{Backend, ClearType, CrosstermBackend, WindowSize};
use ratatui::buffer::Cell as BufferCell;
use ratatui::layout::{Position, Size};
use tracing::debug;

use crate::sidebar_pane::pixel::{BEGIN_SYNC, END_SYNC};
use crate::wakeup::heartbeat::SidebarSize;

pub(in crate::sidebar_pane) struct PaneBackend {
    output: Box<dyn Write + Send>,
    frame: Option<PendingFrame>,
    geometry: Geometry,
    sized: Cell<bool>,
    cursor: Position,
    #[cfg(any(test, feature = "testkit"))]
    captured: Option<ratatui::buffer::Buffer>,
}

#[derive(Default)]
struct PendingFrame {
    bytes: Vec<u8>,
    changed_cells: u64,
    touched_rows: u64,
    cleared: bool,
}

enum Geometry {
    Fd(OwnedFd),
    /// A fixture terminal, which its output need not be.
    #[cfg(any(feature = "testkit", test))]
    Ambient(fn() -> io::Result<WindowSize>),
    #[cfg(test)]
    Absent,
    #[cfg(any(test, feature = "testkit"))]
    Fixed(Size),
}

pub(super) struct BufferedFrame {
    bytes: Vec<u8>,
    bracket: bool,
}

impl BufferedFrame {
    pub(super) fn write(self, backend: &mut PaneBackend) -> io::Result<()> {
        if self.bracket {
            backend.output.write_all(BEGIN_SYNC)?;
        }
        let body_result = backend.output.write_all(&self.bytes);
        let end_result = if self.bracket {
            backend.output.write_all(END_SYNC)
        } else {
            Ok(())
        };
        let flush_result = backend.output.flush();
        body_result.and(end_result).and(flush_result)
    }
}

impl PaneBackend {
    /// Name the pane as sidebar chrome; return `false` while the unsized backend drops writes.
    pub(super) fn set_pane_title(&mut self) -> io::Result<bool> {
        if self.is_unsized() {
            return Ok(false);
        }
        write!(self, "\x1b]2;{}\x07", crate::pane::SIDEBAR_CHROME_TITLE)?;
        Write::flush(self)?;
        Ok(true)
    }

    /// Ask the pane's terminal/mux whether it supports kitty graphics; return
    /// `false` while the unsized backend drops writes.
    pub(super) fn send_kitty_query(&mut self) -> io::Result<bool> {
        if self.is_unsized() {
            let _ = self.read_window();
            if self.is_unsized() {
                return Ok(false);
            }
        }
        self.write_all(crate::sidebar_pane::pixel::probe::KITTY_GRAPHICS_QUERY)?;
        Write::flush(self)?;
        Ok(true)
    }

    /// Whether the current held frame emitted a whole-pane clear (`CSI 2 J`/`3 J`).
    pub(super) fn frame_cleared(&self) -> bool {
        self.frame.as_ref().is_some_and(|frame| frame.cleared)
    }

    /// Current terminal window dimensions including pixel dimensions when reported.
    pub(super) fn window_size_snapshot(&self) -> Option<WindowSize> {
        self.read_window().ok()
    }

    pub(super) fn begin_frame(&mut self) {
        self.frame = Some(PendingFrame::default());
    }

    /// Detach the composed frame without writing, so its owner can release view state before
    /// output.
    pub(super) fn take_frame(
        &mut self,
        bracket: bool,
        width: u16,
        skip_unchanged: bool,
    ) -> BufferedFrame {
        let mut frame = self.frame.take().unwrap_or_default();
        // Even an empty ratatui diff emits style resets and cursor hiding.
        if skip_unchanged && frame.changed_cells == 0 && !frame.cleared && !bracket {
            frame.bytes.clear();
        }
        let dense = frame.touched_rows != 0
            && 2 * frame.changed_cells >= frame.touched_rows * u64::from(width);
        let bytes = frame.bytes;
        let bracket = !bytes.is_empty() && (bracket || dense || frame.cleared);
        #[cfg(any(test, feature = "testkit"))]
        let bracket = bracket && self.captured.is_none();
        BufferedFrame { bytes, bracket }
    }

    #[cfg(test)]
    pub(super) fn end_frame(&mut self, bracket: bool, width: u16) -> io::Result<()> {
        self.take_frame(bracket, width, false).write(self)
    }

    /// Paint the pane behind `fd`, the pane's own terminal output.
    pub(in crate::sidebar_pane) fn for_fd(fd: OwnedFd) -> io::Result<Self> {
        let writer = std::fs::File::from(fd.try_clone()?);
        Ok(Self::painting(writer, Geometry::Fd(fd)))
    }

    /// Paint a fixture into `output`, reading geometry through `read`.
    #[cfg(any(feature = "testkit", test))]
    pub(in crate::sidebar_pane) fn ambient(
        output: OwnedFd,
        read: fn() -> io::Result<WindowSize>,
    ) -> io::Result<Self> {
        Ok(Self::painting(
            std::fs::File::from(output),
            Geometry::Ambient(read),
        ))
    }

    fn painting(output: std::fs::File, geometry: Geometry) -> Self {
        let backend = Self {
            output: Box::new(BufWriter::new(output)),
            frame: None,
            geometry,
            sized: Cell::new(true),
            cursor: Position::ORIGIN,
            #[cfg(any(test, feature = "testkit"))]
            captured: None,
        };
        backend.pane_size();
        backend
    }

    /// A backend with no terminal behind it: geometry reads fail, as they do for a process whose
    /// output is a pipe.
    #[cfg(test)]
    pub(in crate::sidebar_pane) fn headless(writer: impl Write + Send + 'static) -> Self {
        Self {
            output: Box::new(writer),
            frame: None,
            geometry: Geometry::Absent,
            sized: Cell::new(true),
            cursor: Position::ORIGIN,
            captured: None,
        }
    }

    #[cfg(feature = "testkit")]
    pub(super) fn captured(width: u16, height: u16) -> Self {
        let size = Size::new(width, height);
        Self {
            output: Box::new(io::sink()),
            frame: None,
            geometry: Geometry::Fixed(size),
            sized: Cell::new(true),
            cursor: Position::ORIGIN,
            captured: Some(ratatui::buffer::Buffer::empty(ratatui::layout::Rect::new(
                0, 0, width, height,
            ))),
        }
    }

    #[cfg(feature = "testkit")]
    pub(super) fn buffer(&self) -> &ratatui::buffer::Buffer {
        // Only the player's capturing backend calls this accessor.
        self.captured.as_ref().expect("capturing backend")
    }

    #[cfg(feature = "testkit")]
    pub(super) fn play_output(&mut self, writer: impl Write + Send + 'static) {
        self.output = Box::new(writer);
    }

    /// The pane's cell size, or `None` while the mux has not sized it.
    pub(in crate::sidebar_pane) fn pane_size(&self) -> Option<SidebarSize> {
        let size = self.read_window().ok()?.columns_rows;
        self.sized.get().then_some(SidebarSize {
            cols: size.width,
            rows: size.height,
        })
    }

    /// Whether the last geometry read found a terminal the mux has not laid out.
    pub(in crate::sidebar_pane) fn is_unsized(&self) -> bool {
        !self.sized.get()
    }

    /// Cell height/width from the pane's pixel geometry, when the terminal reports one.
    pub(in crate::sidebar_pane) fn cell_aspect(&self) -> Option<crate::config::CellAspect> {
        let window = self.read_window().ok()?;
        crate::sidebar_pane::pets::cell_aspect(
            (window.columns_rows.width, window.columns_rows.height),
            (window.pixels.width, window.pixels.height),
        )
    }

    fn read_window(&self) -> io::Result<WindowSize> {
        let window = match &self.geometry {
            Geometry::Fd(fd) => {
                let size = rustix::termios::tcgetwinsize(fd)?;
                WindowSize {
                    columns_rows: Size::new(size.ws_col, size.ws_row),
                    pixels: Size::new(size.ws_xpixel, size.ws_ypixel),
                }
            }
            #[cfg(any(feature = "testkit", test))]
            Geometry::Ambient(read) => read()?,
            #[cfg(test)]
            Geometry::Absent => return Err(io::Error::other("no terminal behind this backend")),
            #[cfg(any(test, feature = "testkit"))]
            Geometry::Fixed(size) => WindowSize {
                columns_rows: *size,
                pixels: Size::default(),
            },
        };
        let cells = window.columns_rows;
        self.sized.set(cells.width != 0 && cells.height != 0);
        Ok(window)
    }
}

impl Write for PaneBackend {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !self.sized.get() {
            return Ok(buf.len());
        }
        if let Some(frame) = &mut self.frame {
            return frame.bytes.write(buf);
        }
        self.output.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.frame.is_some() {
            return Ok(());
        }
        self.output.flush()
    }
}

impl Backend for PaneBackend {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a BufferCell)>,
    {
        if !self.sized.get() {
            return Ok(());
        }
        #[cfg(any(test, feature = "testkit"))]
        if let Some(buffer) = &mut self.captured {
            for (x, y, cell) in content {
                buffer[(x, y)] = cell.clone();
            }
            return Ok(());
        }
        // Ratatui supplies one row-major diff per frame.
        let mut changed_cells = 0;
        let mut touched_rows = 0;
        let mut last_row = None;
        let result = CrosstermBackend::new(&mut *self).draw(content.inspect(|(_, y, _)| {
            changed_cells += 1;
            if last_row != Some(*y) {
                touched_rows += 1;
                last_row = Some(*y);
            }
        }));
        if let Some(frame) = &mut self.frame {
            frame.changed_cells += changed_cells;
            frame.touched_rows += touched_rows;
        }
        result
    }

    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        if !self.sized.get() {
            return Ok(());
        }
        CrosstermBackend::new(self).append_lines(n)
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        if !self.sized.get() {
            return Ok(());
        }
        CrosstermBackend::new(self).hide_cursor()
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        if !self.sized.get() {
            return Ok(());
        }
        // Ratatui's `Terminal` restores the cursor on drop and `eprintln!`s a failure to stderr,
        // which is the host log. The restore is best-effort on every exit: the usual failure is a
        // pane that closed, which has no cursor to restore.
        if let Err(err) = CrosstermBackend::new(self).show_cursor() {
            debug!(error = %err, "sidebar pane cursor restore failed");
        }
        Ok(())
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        Ok(self.cursor)
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        self.cursor = position.into();
        if !self.sized.get() {
            return Ok(());
        }
        let cursor = self.cursor;
        CrosstermBackend::new(self).set_cursor_position(cursor)
    }

    fn clear(&mut self) -> io::Result<()> {
        self.clear_region(ClearType::All)
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        if !self.sized.get() {
            return Ok(());
        }
        if clear_type == ClearType::All {
            if let Some(frame) = &mut self.frame {
                frame.cleared = true;
            }
            // Sidebars render on the main screen, where `CSI 2 J` pushes rows and Kitty graphic
            // placements into scrollback; `CSI 3 J` purges scrollback on every whole-pane clear.
            return ratatui::crossterm::execute!(
                self,
                ratatui::crossterm::terminal::Clear(ratatui::crossterm::terminal::ClearType::All),
                ratatui::crossterm::terminal::Clear(ratatui::crossterm::terminal::ClearType::Purge),
            );
        }
        CrosstermBackend::new(self).clear_region(clear_type)
    }

    fn size(&self) -> io::Result<Size> {
        Ok(self.read_window()?.columns_rows)
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        self.read_window()
    }

    fn flush(&mut self) -> io::Result<()> {
        Write::flush(self)
    }
}

#[cfg(test)]
pub(in crate::sidebar_pane) mod tests;
