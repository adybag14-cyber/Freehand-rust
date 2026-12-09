use crate::{history, presentation, session::Session};
use anyhow::Result;
use crossterm::{
    cursor::{MoveTo, Show},
    event::{self, DisableBracketedPaste, DisableMouseCapture, Event, KeyCode, KeyEventKind},
    execute, queue,
    style::Print,
    terminal::{
        self, Clear, ClearType, EnableLineWrap, EnterAlternateScreen, LeaveAlternateScreen,
    },
};
use std::{
    io::{self, Write},
    sync::atomic::{AtomicBool, Ordering},
};

static ACTIVE: AtomicBool = AtomicBool::new(false);
pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}
pub struct Screen;
impl Screen {
    pub fn enter() -> Result<Self> {
        execute!(
            io::stderr(),
            EnterAlternateScreen,
            MoveTo(0, 0),
            Clear(ClearType::All)
        )?;
        ACTIVE.store(true, Ordering::Release);
        Ok(Self)
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        restore()
    }
}
pub fn restore() {
    if ACTIVE.swap(false, Ordering::AcqRel) {
        let _ = terminal::disable_raw_mode();
        let _ = execute!(
            io::stderr(),
            DisableBracketedPaste,
            DisableMouseCapture,
            EnableLineWrap,
            Show,
            LeaveAlternateScreen
        );
    }
}
pub fn replay(s: &Session) -> Result<()> {
    let mut lines = std::collections::VecDeque::new();
    for row in history::read(&s.dir)? {
        let text = history::text(&row);
        if text.trim().is_empty() || text.starts_with("[harness]") {
            continue;
        }
        let shown = match row["role"].as_str() {
            Some("user") => format!("› {}", presentation::user_text(&text)),
            Some("assistant") => text,
            _ => continue,
        };
        for line in shown.lines() {
            if lines.len() == 5000 {
                lines.pop_front();
            }
            lines.push_back(line.to_owned());
        }
    }
    for line in lines {
        println!(
            "{}",
            line.chars()
                .filter(|c| !c.is_control() || *c == '\t')
                .collect::<String>()
        );
    }
    Ok(())
}
pub fn shortcuts() -> Result<bool> {
    struct Raw;
    impl Drop for Raw {
        fn drop(&mut self) {
            let _ = terminal::disable_raw_mode();
        }
    }
    terminal::enable_raw_mode()?;
    let _raw = Raw;
    let keys: Vec<(String, String)> =
        serde_json::from_str(include_str!("../../assets/shortcuts.json"))?;
    let mut pos: usize = 0;
    let mut out = io::stderr();
    loop {
        let (width, height) = terminal::size()?;
        let rows = (height as usize).saturating_sub(6).clamp(1, 8);
        let cols = if width >= 80 { 2 } else { 1 };
        let size = rows * cols;
        let pages = keys.len().div_ceil(size);
        pos = pos.min(pages - 1);
        queue!(
            out,
            Clear(ClearType::All),
            MoveTo(0, 0),
            Print("Keyboard shortcuts")
        )?;
        for (i, (key, label)) in keys.iter().skip(pos * size).take(size).enumerate() {
            queue!(
                out,
                MoveTo(
                    ((i / rows) * (width as usize / cols)) as u16,
                    (2 + i % rows) as u16
                ),
                Print(format!("{key:<11} {label}"))
            )?;
        }
        queue!(
            out,
            MoveTo(0, (2 + rows) as u16),
            Print(format!("{}/{} · ↑↓ more · esc close", pos + 1, pages))
        )?;
        out.flush()?;
        if let Event::Key(k) = event::read()?
            && k.kind != KeyEventKind::Release
        {
            match k.code {
                KeyCode::Char('d')
                    if k.modifiers
                        .contains(crossterm::event::KeyModifiers::CONTROL) =>
                {
                    return Ok(true);
                }
                KeyCode::Esc | KeyCode::Char('?') => break,
                KeyCode::Down | KeyCode::PageDown => pos = (pos + 1).min(pages - 1),
                KeyCode::Up | KeyCode::PageUp => pos = pos.saturating_sub(1),
                _ => {}
            }
        }
    }
    execute!(out, MoveTo(0, 0), Clear(ClearType::All))?;
    Ok(false)
}
