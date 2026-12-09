use anyhow::Result;
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute, queue,
    style::{Attribute, Print, SetAttribute},
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::io::{self, Write};
pub enum Select {
    Choose(usize),
    All,
    Rename(usize),
    Delete(usize),
    Cancel,
}
struct Screen(bool);
impl Drop for Screen {
    fn drop(&mut self) {
        if self.0 {
            let _ = execute!(io::stderr(), Show, LeaveAlternateScreen);
        } else {
            let _ = execute!(io::stderr(), Show, MoveTo(0, 0), Clear(ClearType::All));
        }
        let _ = terminal::disable_raw_mode();
    }
}
pub fn select(title: &str, rows: &[String], sessions: bool) -> Result<Select> {
    if rows.is_empty() {
        return Ok(Select::Cancel);
    }
    terminal::enable_raw_mode()?;
    let _screen = Screen(!super::screen::active());
    let mut out = io::stderr();
    if _screen.0 {
        execute!(out, EnterAlternateScreen)?;
    }
    execute!(out, Hide)?;
    let mut at = 0usize;
    let mut filter = String::new();
    loop {
        let (width, height) = terminal::size().unwrap_or((80, 24));
        let page = usize::from(height.saturating_sub(4)).max(1);
        let q = filter.to_lowercase();
        let visible: Vec<_> = rows
            .iter()
            .enumerate()
            .filter(|(_, s)| s.to_lowercase().contains(&q))
            .collect();
        at = at.min(visible.len().saturating_sub(1));
        let start = at.saturating_sub(page - 1);
        queue!(
            out,
            MoveTo(0, 0),
            Clear(ClearType::All),
            Print(title),
            MoveTo(0, 1),
            Print(format!("Filter: {filter}"))
        )?;
        for (i, (_, text)) in visible.iter().enumerate().skip(start).take(page) {
            let text: String = text
                .chars()
                .filter(|c| !c.is_control())
                .take(usize::from(width.saturating_sub(3)))
                .collect();
            queue!(out, MoveTo(0, (2 + i - start) as u16))?;
            if i == at {
                queue!(out, SetAttribute(Attribute::Reverse))?
            }
            queue!(
                out,
                Print(format!("{} {text}", if i == at { "❯" } else { " " })),
                SetAttribute(Attribute::Reset)
            )?;
        }
        if !sessions {
            queue!(
                out,
                MoveTo(0, height.saturating_sub(1)),
                Print("↑↓ move · enter select · esc cancel")
            )?;
        }
        if sessions {
            queue!(
                out,
                MoveTo(0, height.saturating_sub(1)),
                Print(
                    "Enter open   Ctrl-A all folders   Ctrl-R rename   Ctrl-D trash   Esc cancel"
                )
            )?
        }
        out.flush()?;
        if let Event::Key(k) = event::read()?
            && k.kind != KeyEventKind::Release
        {
            let pick = visible.get(at).map(|(i, _)| *i);
            match k.code {
                KeyCode::Esc => return Ok(Select::Cancel),
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Ok(Select::Cancel);
                }
                KeyCode::Char('a') if sessions && k.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Ok(Select::All);
                }
                KeyCode::Char('r') if sessions && k.modifiers.contains(KeyModifiers::CONTROL) => {
                    if let Some(i) = pick {
                        return Ok(Select::Rename(i));
                    }
                }
                KeyCode::Char('d') if sessions && k.modifiers.contains(KeyModifiers::CONTROL) => {
                    if let Some(i) = pick {
                        return Ok(Select::Delete(i));
                    }
                }
                KeyCode::Up => at = at.saturating_sub(1),
                KeyCode::Down => at += 1,
                KeyCode::PageUp => at = at.saturating_sub(page),
                KeyCode::PageDown => at += page,
                KeyCode::Enter => {
                    if let Some(i) = pick {
                        return Ok(Select::Choose(i));
                    }
                }
                KeyCode::Backspace => {
                    filter.pop();
                    at = 0
                }
                KeyCode::Char(c) => {
                    filter.push(c);
                    at = 0
                }
                _ => {}
            }
        }
    }
}
pub fn value(title: &str, rows: &[String]) -> Result<Option<String>> {
    Ok(match select(title, rows, false)? {
        Select::Choose(i) => Some(rows[i].clone()),
        _ => None,
    })
}
