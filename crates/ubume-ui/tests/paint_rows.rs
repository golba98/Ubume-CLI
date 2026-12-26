//! Rows painted directly look exactly as the layout engine draws them.

use ubume_term::color::encode_line;
use ubume_term::{ColorDepth, Line};
use ubume_testkit::Grid;
use ubume_ui::paint::drawn_line;
use ubume_ui::rows::{Row, Span, Tone};
use ubume_ui::theme::Theme;
use ubume_ui::timeline::transcript_shell::laid_out_lines;

const THEMES: [&str; 3] = ["dark", "black", "gruvbox"];

/// Pieces with every kind of character painted directly, and some that are not.
const PIECES: [&str; 18] = [
    "word",
    " ",
    "  ",
    "",
    "    ",
    "│ ",
    "─────",
    "█▀▄",
    "…",
    "“quoted”",
    "é ß ñ",
    "×",
    "日本語",
    "한국어",
    "カタカナ",
    "Привет",
    "e\u{301}",
    "👩‍💻",
];

/// A small generator with a fixed seed.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % limit
    }

    fn tone(&mut self) -> Option<Tone> {
        let tone = self.below(Tone::ALL.len() * 2);
        Tone::ALL.get(tone).copied()
    }

    fn flag(&mut self) -> Option<bool> {
        [None, None, Some(false), Some(true)][self.below(4)]
    }

    fn span(&mut self) -> Span {
        let plain = self.below(3) == 0;
        let text = (0..self.below(4))
            .map(|_| PIECES[self.below(PIECES.len())])
            .collect::<String>();
        if plain {
            return Span::plain(text);
        }
        Span {
            text,
            tone: self.tone(),
            bold: self.flag(),
            italic: self.flag(),
            underline: self.flag(),
            strikethrough: self.flag(),
            background_tone: if self.below(3) == 0 {
                self.tone()
            } else {
                None
            },
        }
    }
}

fn grid(line: &Line, columns: usize) -> (String, Grid) {
    let mut text = String::new();
    encode_line(line, ColorDepth::TrueColor, &mut text);
    let grid = Grid::from_ansi(&text, columns as u16 + 2, 2);
    (text, grid)
}

#[test]
fn rows_painted_directly_look_as_the_engine_draws_them() {
    let mut random = Random(20_261_217);
    let (mut painted, mut left) = (0, 0);
    for case in 0..6_000 {
        let theme = Theme::built_in(THEMES[case % THEMES.len()]).expect("theme");
        let row = Row {
            key: format!("row-{case}"),
            spans: (0..random.below(6)).map(|_| random.span()).collect(),
            frame: None,
        };
        let columns = 1 + random.below(60);
        let Some(line) = drawn_line(&row, theme, columns) else {
            left += 1;
            continue;
        };
        painted += 1;
        let want = laid_out_lines(&row, theme, columns);
        assert_eq!(want.len(), 1, "{row:?}");
        let (got_text, got) = grid(&line, columns);
        let (want_text, want) = grid(&want[0], columns);
        let differences = got.differences(&want, 4);
        assert!(
            differences.is_empty(),
            "{columns} columns, {row:?}\n{got_text:?}\n{want_text:?}\n{differences:?}"
        );
    }
    assert!(
        painted > 1_000 && left > 1_000,
        "{painted} painted, {left} left to the engine"
    );
}
