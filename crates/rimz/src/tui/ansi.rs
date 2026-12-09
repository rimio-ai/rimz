//! Line-oriented ANSI serializer for ratatui [`Buffer`] frames, shared by the
//! sidebar line renderer and palette fixture `.ansi` export.

use std::io::{self, Write};

use ratatui::buffer::{Buffer, Cell};
use ratatui::style::{Color, Modifier};
use unicode_width::UnicodeWidthStr;

/// Ghostty TokyoNight's default foreground, paired with the screenshot canvas
/// background in `xtask/src/screenshot/palette.rs`.
const TOKYONIGHT_DEFAULT_FG: (u8, u8, u8) = (192, 202, 245);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LineAnsiStyle {
    fg: Color,
    bg: Color,
    modifier: Modifier,
}

/// Serialize every row of `buffer` as SGR-styled UTF-8 terminated by `\x1b[0m\n`.
///
/// `Color::Reset` foreground is emitted as TokyoNight Night's default foreground
/// `(192, 202, 245)` (`#c0caf5`) to pair with `xtask`'s `#1a1b26` screenshot
/// canvas, and `Color::Reset` background is omitted so the canvas background
/// shows through.
pub fn write_buffer_line_ansi<W: Write>(writer: &mut W, buffer: &Buffer) -> io::Result<()> {
    let width = usize::from(buffer.area.width.max(1));
    for row in buffer.content.chunks(width) {
        write_row_ansi(writer, row)?;
    }
    Ok(())
}

pub(crate) fn write_row_ansi<W: Write>(writer: &mut W, row: &[Cell]) -> io::Result<()> {
    let mut current: Option<LineAnsiStyle> = None;
    for cell in display_cells(row) {
        let next = LineAnsiStyle {
            fg: cell.fg,
            bg: cell.bg,
            modifier: cell.modifier,
        };
        if current != Some(next) {
            write_line_sgr(writer, next)?;
            current = Some(next);
        }
        writer.write_all(cell.symbol().as_bytes())?;
    }
    writer.write_all(b"\x1b[0m\n")
}

pub(crate) fn display_cells(row: &[Cell]) -> impl Iterator<Item = &Cell> {
    let mut covered = 0;
    row.iter().filter(move |cell| {
        if covered > 0 {
            covered -= 1;
            return false;
        }
        let symbol = cell.symbol();
        let width = if symbol.contains('\x1b') {
            anstream::adapter::strip_str(symbol).to_string().width()
        } else {
            symbol.width()
        };
        covered = width.saturating_sub(1);
        true
    })
}

fn write_line_sgr<W: Write>(writer: &mut W, style: LineAnsiStyle) -> io::Result<()> {
    let mut codes: Vec<String> = vec!["0".to_owned()];
    push_modifier_codes(style.modifier, &mut codes);
    push_fg_code(style.fg, &mut codes);
    push_bg_code(style.bg, &mut codes);
    write!(writer, "\x1b[{}m", codes.join(";"))
}

fn push_modifier_codes(modifier: Modifier, codes: &mut Vec<String>) {
    if modifier.contains(Modifier::BOLD) {
        codes.push("1".to_owned());
    }
    if modifier.contains(Modifier::DIM) {
        codes.push("2".to_owned());
    }
    if modifier.contains(Modifier::ITALIC) {
        codes.push("3".to_owned());
    }
    if modifier.contains(Modifier::UNDERLINED) {
        codes.push("4".to_owned());
    }
    if modifier.contains(Modifier::SLOW_BLINK) {
        codes.push("5".to_owned());
    }
    if modifier.contains(Modifier::RAPID_BLINK) {
        codes.push("6".to_owned());
    }
    if modifier.contains(Modifier::REVERSED) {
        codes.push("7".to_owned());
    }
    if modifier.contains(Modifier::HIDDEN) {
        codes.push("8".to_owned());
    }
    if modifier.contains(Modifier::CROSSED_OUT) {
        codes.push("9".to_owned());
    }
}

fn push_fg_code(color: Color, codes: &mut Vec<String>) {
    push_color_code(color, 30, 90, 38, codes);
}

fn push_bg_code(color: Color, codes: &mut Vec<String>) {
    if color != Color::Reset {
        push_color_code(color, 40, 100, 48, codes);
    }
}

fn push_color_code(color: Color, base: u8, bright_base: u8, extended: u8, codes: &mut Vec<String>) {
    let code = match color {
        Color::Reset => {
            let (red, green, blue) = TOKYONIGHT_DEFAULT_FG;
            codes.push(format!("{extended};2;{red};{green};{blue}"));
            return;
        }
        Color::Black => base,
        Color::Red => base + 1,
        Color::Green => base + 2,
        Color::Yellow => base + 3,
        Color::Blue => base + 4,
        Color::Magenta => base + 5,
        Color::Cyan => base + 6,
        Color::Gray => base + 7,
        Color::DarkGray => bright_base,
        Color::LightRed => bright_base + 1,
        Color::LightGreen => bright_base + 2,
        Color::LightYellow => bright_base + 3,
        Color::LightBlue => bright_base + 4,
        Color::LightMagenta => bright_base + 5,
        Color::LightCyan => bright_base + 6,
        Color::White => bright_base + 7,
        Color::Rgb(red, green, blue) => {
            codes.push(format!("{extended};2;{red};{green};{blue}"));
            return;
        }
        Color::Indexed(index) => {
            codes.push(format!("{extended};5;{index}"));
            return;
        }
    };
    codes.push(code.to_string());
}

#[cfg(test)]
mod tests {
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::{Color, Modifier, Style};

    use super::{display_cells, write_buffer_line_ansi, write_row_ansi};

    #[test]
    fn buffer_line_ansi_maps_colors_modifiers_and_row_resets() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 2, 2));
        buffer[(0, 0)]
            .set_symbol("A")
            .set_style(Style::default().fg(Color::Reset));
        buffer[(1, 0)].set_symbol("B").set_style(
            Style::default()
                .fg(Color::Rgb(1, 2, 3))
                .bg(Color::Indexed(4))
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        );
        buffer[(0, 1)]
            .set_symbol("C")
            .set_style(Style::default().fg(Color::Indexed(9)).bg(Color::Reset));
        buffer[(1, 1)].set_symbol("D").set_style(
            Style::default()
                .fg(Color::Green)
                .bg(Color::Blue)
                .add_modifier(Modifier::DIM),
        );

        let mut ansi = Vec::new();
        write_buffer_line_ansi(&mut ansi, &buffer).unwrap();
        let ansi = String::from_utf8(ansi).unwrap();

        assert_eq!(
            ansi,
            "\x1b[0;38;2;192;202;245mA\
             \x1b[0;1;4;38;2;1;2;3;48;5;4mB\
             \x1b[0m\n\
             \x1b[0;38;5;9mC\
             \x1b[0;2;32;44mD\
             \x1b[0m\n"
        );
    }

    #[test]
    fn row_ansi_skips_wide_char_continuation_cells_and_coalesces_matching_styles() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 4, 1));
        let style = Style::default().fg(Color::Rgb(10, 20, 30));
        buffer[(0, 0)].set_symbol("你").set_style(style);
        buffer[(1, 0)].set_symbol(" ").set_style(style);
        buffer[(2, 0)].set_symbol("a").set_style(style);
        buffer[(3, 0)].set_symbol("b").set_style(style);

        let visible: Vec<&str> = display_cells(&buffer.content)
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        assert_eq!(visible, vec!["你", "a", "b"]);

        let mut ansi = Vec::new();
        write_row_ansi(&mut ansi, &buffer.content).unwrap();
        assert_eq!(
            String::from_utf8(ansi).unwrap(),
            "\x1b[0;38;2;10;20;30m你ab\x1b[0m\n"
        );
    }
}
