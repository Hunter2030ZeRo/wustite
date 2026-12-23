//! Text-mode terminal backend. Apply draw commands as a single buffered frame.
use cow_utils::CowUtils as _;
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute, queue,
    style::{Color, Print, ResetColor, SetBackgroundColor, SetForegroundColor},
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal, Write},
    time::Duration,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(super) struct Terminal {
    width: u16,
    height: u16,
}

fn number(v: &Value) -> u16 {
    v.as_u64().and_then(|n| u16::try_from(n).ok()).unwrap_or(0)
}
fn color(v: &Value) -> Color {
    let [_, r, g, b] = u32::try_from(v.as_u64().unwrap_or_default())
        .unwrap_or_default()
        .to_be_bytes();
    Color::Rgb { r, g, b }
}

impl Terminal {
    pub(super) fn open() -> io::Result<(Self, Value)> {
        if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Err(io::Error::other("OpenTUI requires an interactive terminal"));
        }
        let (width, height) = terminal::size()?;
        terminal::enable_raw_mode()?;
        let screen = Self { width, height };
        execute!(io::stdout(), EnterAlternateScreen, Hide)?;
        Ok((screen, json!([width, height])))
    }

    pub(super) fn read(&mut self, delay: Duration) -> io::Result<Value> {
        if !event::poll(delay)? {
            return Ok(Value::Null);
        }
        match event::read()? {
            Event::Resize(w, h) => {
                self.width = w;
                self.height = h;
                Ok(json!({"size":[w,h]}))
            }
            Event::Key(k) if k.kind != KeyEventKind::Release => {
                let sequence = if let KeyCode::Char(c) = k.code {
                    c.to_string()
                } else {
                    String::new()
                };
                let name = match k.code {
                    KeyCode::Char(' ') => "space".into(),
                    KeyCode::Char(c) => c.to_lowercase().to_string(),
                    KeyCode::Enter => "return".into(),
                    KeyCode::Esc => "escape".into(),
                    KeyCode::BackTab => "tab".into(),
                    other => {
                        let mut name = format!("{other:?}");
                        name.make_ascii_lowercase();
                        name
                    }
                };
                Ok(
                    json!({"name":name,"sequence":sequence,"shift":k.modifiers.contains(KeyModifiers::SHIFT)||k.code==KeyCode::BackTab,"ctrl":k.modifiers.contains(KeyModifiers::CONTROL),"meta":k.modifiers.intersects(KeyModifiers::ALT|KeyModifiers::SUPER)}),
                )
            }
            _ => Ok(Value::Null),
        }
    }

    pub(super) fn draw(&self, commands: &Value) -> io::Result<()> {
        let mut out = Vec::new();
        let mut fills = vec![];
        for cmd in commands
            .as_array()
            .ok_or_else(|| io::Error::other("expected draw commands"))?
        {
            let (x, y) = (number(&cmd[0]), number(&cmd[1]));
            if x >= self.width || y >= self.height {
                continue;
            }
            let w = number(&cmd[2]).min(self.width - x);
            let h = number(&cmd[3]).min(self.height - y);
            let rgb = color(&cmd[4]);
            if let Some(text) = cmd.get(5).and_then(Value::as_str) {
                let bg = fills
                    .iter()
                    .rev()
                    .find_map(|&(left, top, right, bottom, c)| {
                        (left <= x && x < right && top <= y && y < bottom).then_some(c)
                    })
                    .unwrap_or(Color::Reset);
                let mut width = 0;
                let clean = text.cow_replace(char::is_control, " ");
                let mut label = String::new();
                for s in clean.graphemes(true) {
                    width += s.width();
                    if width > usize::from(w) {
                        break;
                    }
                    label.push_str(s);
                }
                queue!(
                    out,
                    MoveTo(x, y),
                    SetForegroundColor(rgb),
                    SetBackgroundColor(bg),
                    Print(label)
                )?;
            } else {
                fills.push((x, y, x + w, y + h, rgb));
                queue!(out, SetBackgroundColor(rgb))?;
                let spaces = " ".repeat(usize::from(w));
                for row in y..y + h {
                    queue!(out, MoveTo(x, row), Print(&spaces))?;
                }
            }
        }
        queue!(out, ResetColor)?;
        let mut stdout = io::stdout().lock();
        stdout.write_all(&out)?;
        stdout.flush()
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        drop(execute!(
            io::stdout(),
            ResetColor,
            Show,
            LeaveAlternateScreen
        ));
        drop(terminal::disable_raw_mode());
    }
}
