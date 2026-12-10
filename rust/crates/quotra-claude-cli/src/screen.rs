//! Bounded, fail-closed subset of the pinned C# terminal buffer.
//! This accepts decoded text, not byte streams or OS events. It is not a
//! complete terminal emulator and must not authorize live CLI interaction.
use crate::MAX_CAPTURE_BYTES;

const WIDTH: usize = 120;
const HEIGHT: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenError {
    TooLarge,
    Unsupported,
    Incomplete,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Text,
    Escape,
    Csi,
    Osc,
    OscEscape,
}

/// Incrementally renders a conservative subset of a 120x40 terminal. The
/// cumulative UTF-8 input budget is 128 KiB, even when output is overwritten.
/// Failures are sticky; snapshots require a complete control sequence. Input
/// is already decoded; UTF-8 stream framing is the caller's responsibility.
pub struct ScreenBuffer {
    cells: [[char; WIDTH]; HEIGHT],
    row: usize,
    column: usize,
    input_bytes: usize,
    state: State,
    sequence: String,
    failure: Option<ScreenError>,
}

impl std::fmt::Debug for ScreenBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ScreenBuffer([redacted])")
    }
}

impl Default for ScreenBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl ScreenBuffer {
    pub fn new() -> Self {
        Self {
            cells: [['\0'; WIDTH]; HEIGHT],
            row: 0,
            column: 0,
            input_bytes: 0,
            state: State::Text,
            sequence: String::new(),
            failure: None,
        }
    }

    pub fn push(&mut self, input: &str) -> Result<(), ScreenError> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        if input.len() > MAX_CAPTURE_BYTES - self.input_bytes {
            self.failure = Some(ScreenError::TooLarge);
            return Err(ScreenError::TooLarge);
        }
        self.input_bytes += input.len();
        for ch in input.chars() {
            if self.consume(ch).is_err() {
                self.failure = Some(ScreenError::Unsupported);
                return Err(ScreenError::Unsupported);
            }
        }
        Ok(())
    }

    /// Returns the rendered screen and cursor row only at a control-sequence
    /// boundary. This does not prove that a frame or process is complete.
    pub fn snapshot(&self) -> Result<(String, usize), ScreenError> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        if self.state != State::Text {
            return Err(ScreenError::Incomplete);
        }
        let mut result = String::new();
        for (row, cells) in self.cells.iter().enumerate() {
            let last = cells.iter().rposition(|c| *c != '\0');
            if let Some(last) = last {
                for &ch in &cells[..=last] {
                    result.push(if ch == '\0' { ' ' } else { ch });
                }
            }
            if row + 1 != HEIGHT {
                result.push('\n');
            }
        }
        Ok((result, self.row))
    }

    fn consume(&mut self, ch: char) -> Result<(), ScreenError> {
        match self.state {
            State::Text => match ch {
                '\x1b' => self.state = State::Escape,
                '\r' => self.column = 0,
                '\n' => self.newline(),
                '\x08' => self.column = self.column.saturating_sub(1),
                '\t' => self.column = ((self.column + 8) & !7).min(WIDTH - 1),
                // Reject non-BMP codepoints and unrecognized controls rather
                // than diverging from C#'s UTF-16 cells or hiding terminal state.
                c if c >= ' ' && c != '\x7f' && (c as u32) <= 0xffff && !c.is_control() => {
                    if self.column >= WIDTH {
                        self.newline();
                    }
                    self.cells[self.row][self.column] = c;
                    self.column += 1;
                }
                _ => return Err(ScreenError::Unsupported),
            },
            State::Escape => match ch {
                '[' => {
                    self.sequence.clear();
                    self.state = State::Csi;
                }
                ']' => self.state = State::Osc,
                'c' => {
                    self.clear();
                    self.state = State::Text;
                }
                _ => return Err(ScreenError::Unsupported),
            },
            State::Osc => match ch {
                '\x07' => self.state = State::Text,
                '\x1b' => self.state = State::OscEscape,
                c if !c.is_control() && (c as u32) <= 0xffff => {}
                _ => return Err(ScreenError::Unsupported),
            },
            State::OscEscape => {
                if ch == '\\' {
                    self.state = State::Text;
                } else {
                    return Err(ScreenError::Unsupported);
                }
            }
            State::Csi => {
                if ('@'..='~').contains(&ch) {
                    self.apply_csi(ch)?;
                    self.state = State::Text;
                    self.sequence.clear();
                } else if (ch.is_ascii_digit()
                    || ch == ';'
                    || (ch == '?' && self.sequence.is_empty()))
                    && self.sequence.len() < 64
                {
                    self.sequence.push(ch);
                } else {
                    return Err(ScreenError::Unsupported);
                }
            }
        }
        Ok(())
    }

    fn apply_csi(&mut self, command: char) -> Result<(), ScreenError> {
        let private = self.sequence.starts_with('?');
        let raw = self.sequence.strip_prefix('?').unwrap_or(&self.sequence);
        let args: Vec<usize> = raw
            .split(';')
            .map(|s| {
                if s.is_empty() {
                    Some(0)
                } else {
                    s.parse::<i32>().ok().and_then(|n| usize::try_from(n).ok())
                }
            })
            .collect::<Option<_>>()
            .ok_or(ScreenError::Unsupported)?;
        let first = args[0].max(1);
        if private {
            match (command, raw) {
                ('h' | 'l', "25") => {}
                ('h', "1049") => self.clear(),
                ('l', "1049") => {}
                _ => return Err(ScreenError::Unsupported),
            }
            return Ok(());
        }
        match command {
            'A' if args.len() == 1 => self.row = self.row.saturating_sub(first),
            'B' if args.len() == 1 => self.row = self.row.saturating_add(first).min(HEIGHT - 1),
            'C' if args.len() == 1 => {
                self.column = self.column.saturating_add(first).min(WIDTH - 1)
            }
            'D' if args.len() == 1 => self.column = self.column.saturating_sub(first),
            'H' | 'f' if args.len() <= 2 => {
                self.row = args[0].max(1).saturating_sub(1).min(HEIGHT - 1);
                self.column = args
                    .get(1)
                    .copied()
                    .unwrap_or(0)
                    .max(1)
                    .saturating_sub(1)
                    .min(WIDTH - 1);
            }
            'J' if args.len() == 1 && matches!(args[0], 0 | 2 | 3) => {
                if args[0] == 0 {
                    self.clear_below();
                } else {
                    self.clear();
                }
            }
            'K' if args.len() == 1 && args[0] <= 2 => {
                let start = if args[0] == 0 { self.column } else { 0 };
                let end = if args[0] == 1 {
                    (self.column + 1).min(WIDTH)
                } else {
                    WIDTH
                };
                self.cells[self.row][start.min(WIDTH)..end].fill('\0');
            }
            'm' => {} // C# ignores SGR attributes.
            _ => return Err(ScreenError::Unsupported),
        }
        Ok(())
    }

    fn newline(&mut self) {
        self.column = 0;
        if self.row < HEIGHT - 1 {
            self.row += 1;
        } else {
            self.cells.rotate_left(1);
            self.cells[HEIGHT - 1].fill('\0');
        }
    }
    fn clear(&mut self) {
        self.cells = [['\0'; WIDTH]; HEIGHT];
        self.row = 0;
        self.column = 0;
    }
    fn clear_below(&mut self) {
        self.cells[self.row][self.column.min(WIDTH)..].fill('\0');
        for row in self.row + 1..HEIGHT {
            self.cells[row].fill('\0');
        }
    }
}
