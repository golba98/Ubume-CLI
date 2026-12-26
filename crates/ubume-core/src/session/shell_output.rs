//! What is kept of a command the user runs with `!`: its last lines. A command can print
//! without end, and what is kept is drawn, held in memory and saved with the conversation.

/// The most lines kept of one stream.
const LINES: usize = 10_000;
/// The most bytes kept of one stream, unless its last line alone is longer.
const BYTES: usize = 2 * 1024 * 1024;

/// Characters to capture of one stream so that its last [`BYTES`] are among them. The capture
/// keeps the first half and the last half.
pub const CAPTURED_CHARS: f64 = 4.0 * BYTES as f64;

/// Drops the oldest of `lines` that are too many to keep, and says how many that were.
pub fn keep_last_lines(lines: &mut Vec<String>) -> u64 {
    let mut room = BYTES;
    let fitting = lines
        .iter()
        .rev()
        .take(LINES)
        .take_while(|line| match room.checked_sub(line.len()) {
            Some(rest) => {
                room = rest;
                true
            }
            None => false,
        })
        .count();
    let dropped = lines.len() - fitting.max(1).min(lines.len());
    lines.drain(..dropped);
    dropped as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_lines_stay_within_a_number_and_a_size() {
        let mut few: Vec<String> = vec!["a".into(), "b".into()];
        assert_eq!(keep_last_lines(&mut few), 0);
        assert_eq!(few, ["a", "b"]);
        assert_eq!(keep_last_lines(&mut Vec::new()), 0);

        let mut many: Vec<String> = (0..LINES + 5).map(|line| line.to_string()).collect();
        assert_eq!(keep_last_lines(&mut many), 5);
        assert_eq!((many.len(), many[0].as_str()), (LINES, "5"));

        let mut long: Vec<String> = vec!["x".repeat(BYTES / 2); 5];
        assert_eq!(keep_last_lines(&mut long), 3);
        assert_eq!(long.len(), 2);

        // The last line always stays.
        let mut longer: Vec<String> = vec!["a".into(), "x".repeat(BYTES + 1)];
        assert_eq!(keep_last_lines(&mut longer), 1);
        assert_eq!(longer.len(), 1);
    }
}
