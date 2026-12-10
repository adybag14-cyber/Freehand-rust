use crate::shell;
use anyhow::{Result, ensure};
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    terminal,
};
use std::{
    collections::VecDeque,
    io::{self, Write},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

pub const APPROVAL_OPTIONS: &str = "[y] allow once / [a] allow all for this session / [N] deny";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Approval {
    Deny,
    Once,
    Session,
}

impl Approval {
    pub fn parse(answer: &str) -> Self {
        match answer.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => Self::Once,
            "a" | "all" => Self::Session,
            _ => Self::Deny,
        }
    }
}

#[derive(Default)]
pub struct Input {
    pub streamed: AtomicBool,
    pub thinking: String,
    pub first_thought: AtomicBool,
    pub partial: Mutex<String>,
    queue: Mutex<VecDeque<(u64, String)>>,
    next: std::sync::atomic::AtomicU64,
    confirm: Mutex<Option<mpsc::Sender<Approval>>>,
    done: AtomicBool,
}
impl Input {
    pub fn pending(&self) -> Vec<(u64, String)> {
        self.queue.lock().unwrap().iter().cloned().collect()
    }
    pub fn consumed(&self, id: u64) {
        self.queue.lock().unwrap().retain(|(n, _)| *n != id);
    }
    pub fn drain(&self) -> Vec<String> {
        self.queue
            .lock()
            .unwrap()
            .drain(..)
            .map(|(_, s)| s)
            .collect()
    }
    pub fn approve(&self, cwd: &Path, cmd: &str) -> Result<Approval> {
        let (tx, rx) = mpsc::channel();
        *self.confirm.lock().unwrap() = Some(tx);
        eprint!(
            "\r\nRun this command in {}?\r\n  {}\r\n{APPROVAL_OPTIONS} ",
            cwd.display(),
            cmd.escape_debug()
        );
        io::stderr().flush()?;
        loop {
            ensure!(!shell::INTERRUPTED.load(Ordering::Acquire), "interrupted");
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(v) => return Ok(v),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => return Ok(Approval::Deny),
            }
        }
    }
    pub(crate) fn submit(&self, text: String) {
        if let Some(tx) = self.confirm.lock().unwrap().take() {
            let _ = tx.send(Approval::parse(&text));
            return;
        }
        if !text.trim().is_empty() {
            self.queue
                .lock()
                .unwrap()
                .push_back((self.next.fetch_add(1, Ordering::Relaxed), text));
        }
    }
}
pub struct Console {
    pub input: Arc<Input>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Console {
    pub fn start(home: &Path) -> Result<Self> {
        let thinking = crate::settings::optional(&home.join("config.json"))?["show_thinking"]
            .as_str()
            .unwrap_or("titles")
            .to_owned();
        terminal::enable_raw_mode()?;
        let input = Arc::new(Input {
            thinking,
            ..Default::default()
        });
        let shared = Arc::clone(&input);
        let worker = thread::spawn(move || {
            let mut line = String::new();
            while !shared.done.load(Ordering::Acquire) {
                if !event::poll(Duration::from_millis(35)).unwrap_or(false) {
                    continue;
                }
                match event::read() {
                    Ok(Event::Key(k)) if k.kind != KeyEventKind::Release => match k.code {
                        KeyCode::Esc | KeyCode::Char('c')
                            if k.code == KeyCode::Esc
                                || k.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            shell::INTERRUPTED.store(true, Ordering::Release);
                            eprint!("\r\n");
                            break;
                        }
                        KeyCode::Up if line.is_empty() => {
                            if let Some((_, s)) = shared.queue.lock().unwrap().pop_back() {
                                eprint!("{}", s.escape_debug());
                                line = s;
                            }
                        }
                        KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => {
                            line.push(c);
                            eprint!("{c}");
                        }
                        KeyCode::Backspace => {
                            if line.pop().is_some() {
                                eprint!("\x08 \x08")
                            }
                        }
                        KeyCode::Enter => {
                            eprint!("\r\n");
                            shared.submit(std::mem::take(&mut line));
                        }
                        _ => {}
                    },
                    Ok(Event::Paste(s)) => {
                        line.push_str(&s);
                        eprint!("{}", s.escape_debug());
                    }
                    _ => {}
                }
                let _ = io::stderr().flush();
            }
        });
        Ok(Self {
            input,
            worker: Some(worker),
        })
    }
}
impl Drop for Console {
    fn drop(&mut self) {
        self.input.done.store(true, Ordering::Release);
        if let Some(t) = self.worker.take() {
            let _ = t.join();
        }
        let _ = terminal::disable_raw_mode();
    }
}
