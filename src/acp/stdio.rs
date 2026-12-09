use anyhow::{Result, bail};
use serde_json::Value;
use std::{
    io::{self, BufRead, Read, Write},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const STALL: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(30);
static WIRE: OnceLock<Wire> = OnceLock::new();
struct Progress {
    clock: Instant,
    writing: AtomicBool,
    last: AtomicU64,
    stopped: AtomicBool,
    pending: AtomicUsize,
}
impl Progress {
    fn tick(&self) {
        self.last
            .store(self.clock.elapsed().as_millis() as u64, Ordering::Release);
    }
    fn stopped(&self) -> bool {
        if self.writing.load(Ordering::Acquire)
            && self
                .clock
                .elapsed()
                .as_millis()
                .saturating_sub(self.last.load(Ordering::Acquire) as u128)
                > STALL.as_millis()
        {
            self.stopped.store(true, Ordering::Release);
        }
        self.stopped.load(Ordering::Acquire)
    }
}
struct Wire {
    tx: mpsc::SyncSender<Vec<u8>>,
    progress: Arc<Progress>,
}
pub fn input() -> Result<mpsc::Receiver<io::Result<Vec<u8>>>> {
    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(128);
    let progress = Arc::new(Progress {
        clock: Instant::now(),
        writing: false.into(),
        last: 0.into(),
        stopped: false.into(),
        pending: 0.into(),
    });
    WIRE.set(Wire {
        tx,
        progress: progress.clone(),
    })
    .map_err(|_| anyhow::anyhow!("ACP stdio is already active"))?;
    thread::spawn(move || {
        let mut out = io::stdout().lock();
        for bytes in rx {
            progress.tick();
            progress.writing.store(true, Ordering::Release);
            let mut remaining = &bytes[..];
            while !remaining.is_empty() {
                match out.write(remaining) {
                    Ok(0) | Err(_) => {
                        progress.stopped.store(true, Ordering::Release);
                        return;
                    }
                    Ok(n) => {
                        remaining = &remaining[n..];
                        progress.tick();
                    }
                }
            }
            if out.flush().is_err() {
                progress.stopped.store(true, Ordering::Release);
                return;
            }
            progress.writing.store(false, Ordering::Release);
            progress.pending.fetch_sub(1, Ordering::AcqRel);
        }
    });
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        loop {
            let mut frame = Vec::new();
            let result = (&mut stdin)
                .take(super::MAX_FRAME + 1)
                .read_until(b'\n', &mut frame);
            match result {
                Ok(0) => break,
                Ok(_) => {
                    let oversized = frame.len() as u64 > super::MAX_FRAME;
                    if tx.send(Ok(frame)).is_err() || oversized {
                        break;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e));
                    break;
                }
            }
        }
    });
    Ok(rx)
}
pub fn send(value: Value) -> Result<()> {
    let wire = WIRE.get().expect("ACP output initialized");
    let mut bytes = serde_json::to_vec(&value)?;
    bytes.push(b'\n');
    wire.progress.pending.fetch_add(1, Ordering::AcqRel);
    loop {
        if wire.progress.stopped() {
            bail!("ACP client stopped reading")
        }
        match wire.tx.try_send(bytes) {
            Ok(()) => return Ok(()),
            Err(mpsc::TrySendError::Disconnected(_)) => bail!("ACP output closed"),
            Err(mpsc::TrySendError::Full(v)) => {
                bytes = v;
                thread::sleep(POLL);
            }
        }
    }
}
pub fn stopped() -> bool {
    WIRE.get().is_some_and(|w| w.progress.stopped())
}
pub fn flush() {
    if let Some(w) = WIRE.get() {
        while w.progress.pending.load(Ordering::Acquire) > 0 && !w.progress.stopped() {
            thread::sleep(POLL)
        }
    }
}
