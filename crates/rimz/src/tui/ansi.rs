use std::io::{self, Write};

use ratatui::buffer::{Buffer, Cell};
use ratatui::style::{Color, Modifier};
use unicode_width::UnicodeWidthStr;

const TOKYONIGHT_DEFAULT_FG: (u8, u8, u8) = (192, 202, 245);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LineAnsiStyle {
    fg: Color,
    bg: Color,
    modifier: Modifier,
}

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
    use ratatui::buffer::{Buffer, Cell};
    use ratatui::layout::Rect;
    use ratatui::style::{Color, Modifier, Style};

    use super::{display_cells, write_buffer_line_ansi, write_row_ansi};

    fn render_buffer(buffer: &Buffer) -> String {
        let mut ansi = Vec::new();
        write_buffer_line_ansi(&mut ansi, buffer).unwrap();
        String::from_utf8(ansi).unwrap()
    }

    fn render_row(row: &[Cell]) -> String {
        let mut ansi = Vec::new();
        write_row_ansi(&mut ansi, row).unwrap();
        String::from_utf8(ansi).unwrap()
    }

    fn styled_cell(symbol: &str, style: Style) -> Cell {
        let mut cell = Cell::default();
        cell.set_symbol(symbol).set_style(style);
        cell
    }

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

        assert_eq!(
            render_buffer(&buffer),
            "\x1b[0;38;2;192;202;245mA\
             \x1b[0;1;4;38;2;1;2;3;48;5;4mB\
             \x1b[0m\n\
             \x1b[0;38;5;9mC\
             \x1b[0;2;32;44mD\
             \x1b[0m\n"
        );

        let named_colors = [
            (Color::Black, 30, 40),
            (Color::Red, 31, 41),
            (Color::Green, 32, 42),
            (Color::Yellow, 33, 43),
            (Color::Blue, 34, 44),
            (Color::Magenta, 35, 45),
            (Color::Cyan, 36, 46),
            (Color::Gray, 37, 47),
            (Color::DarkGray, 90, 100),
            (Color::LightRed, 91, 101),
            (Color::LightGreen, 92, 102),
            (Color::LightYellow, 93, 103),
            (Color::LightBlue, 94, 104),
            (Color::LightMagenta, 95, 105),
            (Color::LightCyan, 96, 106),
            (Color::White, 97, 107),
        ];
        let observed_colors: Vec<_> = named_colors
            .iter()
            .map(|&(color, _, _)| {
                let row = [styled_cell("X", Style::default().fg(color).bg(color))];
                (color, render_row(&row))
            })
            .collect();
        let expected_colors: Vec<_> = named_colors
            .iter()
            .map(|&(color, fg, bg)| (color, format!("\x1b[0;{fg};{bg}mX\x1b[0m\n")))
            .collect();
        assert_eq!(observed_colors, expected_colors);

        let rgb_bg = [styled_cell(
            "X",
            Style::default().fg(Color::Black).bg(Color::Rgb(4, 5, 6)),
        )];
        assert_eq!(render_row(&rgb_bg), "\x1b[0;30;48;2;4;5;6mX\x1b[0m\n");

        let modifiers = [
            (Modifier::BOLD, "1"),
            (Modifier::DIM, "2"),
            (Modifier::ITALIC, "3"),
            (Modifier::UNDERLINED, "4"),
            (Modifier::SLOW_BLINK, "5"),
            (Modifier::RAPID_BLINK, "6"),
            (Modifier::REVERSED, "7"),
            (Modifier::HIDDEN, "8"),
            (Modifier::CROSSED_OUT, "9"),
        ];
        let observed_mods: Vec<_> = modifiers
            .iter()
            .map(|&(modifier, _)| {
                let row = [styled_cell(
                    "M",
                    Style::default().fg(Color::Black).add_modifier(modifier),
                )];
                (modifier, render_row(&row))
            })
            .collect();
        let expected_mods: Vec<_> = modifiers
            .iter()
            .map(|&(modifier, code)| (modifier, format!("\x1b[0;{code};30mM\x1b[0m\n")))
            .collect();
        assert_eq!(observed_mods, expected_mods);

        let all_mods = [styled_cell(
            "M",
            Style::default()
                .fg(Color::Black)
                .add_modifier(Modifier::all()),
        )];
        assert_eq!(
            render_row(&all_mods),
            "\x1b[0;1;2;3;4;5;6;7;8;9;30mM\x1b[0m\n"
        );

        let mut uniform_rows = Buffer::empty(Rect::new(0, 0, 1, 2));
        let red = Style::default().fg(Color::Red);
        uniform_rows[(0, 0)].set_symbol("A").set_style(red);
        uniform_rows[(0, 1)].set_symbol("B").set_style(red);
        assert_eq!(
            render_buffer(&uniform_rows),
            "\x1b[0;31mA\x1b[0m\n\x1b[0;31mB\x1b[0m\n"
        );

        assert_eq!(render_row(&[]), "\x1b[0m\n");
        assert_eq!(render_buffer(&Buffer::empty(Rect::new(0, 0, 0, 0))), "");
    }

    #[test]
    fn row_ansi_skips_wide_char_continuation_cells_and_coalesces_matching_styles() {
        let style = Style::default().fg(Color::Rgb(10, 20, 30));
        let mut buffer = Buffer::empty(Rect::new(0, 0, 4, 1));
        buffer[(0, 0)].set_symbol("你").set_style(style);
        buffer[(1, 0)].set_symbol(" ").set_style(style);
        buffer[(2, 0)].set_symbol("a").set_style(style);
        buffer[(3, 0)].set_symbol("b").set_style(style);

        let visible: Vec<&str> = display_cells(&buffer.content).map(Cell::symbol).collect();
        assert_eq!(visible, vec!["你", "a", "b"]);
        assert_eq!(
            render_row(&buffer.content),
            "\x1b[0;38;2;10;20;30m你ab\x1b[0m\n"
        );

        let cases: &[(&str, &[&str], &[&str])] = &[
            (
                "embedded_ansi_narrow",
                &["\x1b[31mA\x1b[0m", "B", "C"],
                &["\x1b[31mA\x1b[0m", "B", "C"],
            ),
            (
                "embedded_ansi_wide",
                &["\x1b[31m你\x1b[0m", " ", "B"],
                &["\x1b[31m你\x1b[0m", "B"],
            ),
            ("trailing_wide", &["a", "你"], &["a", "你"]),
            ("zero_width", &["", "\x1b[0m", "x"], &["", "\x1b[0m", "x"]),
        ];
        let observed: Vec<_> = cases
            .iter()
            .map(|&(label, input, _)| {
                let row: Vec<Cell> = input
                    .iter()
                    .map(|symbol| styled_cell(symbol, Style::default()))
                    .collect();
                let symbols: Vec<String> = display_cells(&row)
                    .map(|cell| cell.symbol().to_owned())
                    .collect();
                (label, symbols)
            })
            .collect();
        let expected: Vec<_> = cases
            .iter()
            .map(|&(label, _, want)| {
                (
                    label,
                    want.iter().map(|&s| s.to_owned()).collect::<Vec<_>>(),
                )
            })
            .collect();
        assert_eq!(observed, expected);

        let different_continuation = [
            styled_cell("你", style),
            styled_cell(" ", Style::default().fg(Color::Red).bg(Color::Blue)),
            styled_cell("a", style),
        ];
        assert_eq!(
            render_row(&different_continuation),
            "\x1b[0;38;2;10;20;30m你a\x1b[0m\n"
        );
    }
}
