use crate::{settings::Config, shell};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{
    sync::atomic::Ordering,
    thread,
    time::{Duration, Instant, SystemTime},
};
pub struct Retries<'a> {
    config: &'a Config,
    http: u32,
    streams: u32,
    batches: u32,
    spent: f64,
    local: bool,
}
impl<'a> Retries<'a> {
    pub fn new(c: &'a Config) -> Self {
        let local = reqwest::Url::parse(&c.api_base)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .is_some_and(|h| {
                h == "localhost"
                    || h.trim_matches(['[', ']'])
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
            });
        Self {
            config: c,
            http: 0,
            streams: 0,
            batches: 0,
            spent: 0.,
            local,
        }
    }
    fn jitter(attempt: u32) -> f64 {
        let sample = f64::from(uuid::Uuid::new_v4().as_bytes()[0]) / 255.;
        0.2 * 2f64.powi(attempt.min(12) as i32) * (0.9 + 0.2 * sample)
    }
    pub fn request(&mut self, connection: bool, advice: Option<f64>) -> Option<(u32, f64)> {
        let limit = if connection && self.local {
            self.config.request_max_retries.min(2)
        } else {
            self.config.request_max_retries
        };
        if self.http < limit {
            let delay = Self::jitter(self.http);
            self.http += 1;
            return Some((self.http, advice.unwrap_or(delay)));
        }
        if connection && self.config.unbounded_connection_retries && !self.local {
            self.batches += 1;
            self.http = 0;
            return Some((
                self.batches,
                (5u64 << self.batches.saturating_sub(1).min(4)).min(60) as f64,
            ));
        }
        if !connection
            && self.batches < self.config.stream_max_retries
            && let Some(delay) = advice
        {
            self.batches += 1;
            self.http = 0;
            return Some((self.batches, delay));
        }
        None
    }
    pub fn stream(&mut self, advice: Option<f64>) -> Option<(u32, f64)> {
        if self.streams >= self.config.stream_max_retries {
            return None;
        }
        let delay = Self::jitter(self.streams);
        self.streams += 1;
        Some((self.streams, advice.unwrap_or(delay)))
    }
    pub fn wait(
        &mut self,
        attempt: u32,
        secs: f64,
        reason: &str,
        status: Option<u16>,
        event: &mut dyn FnMut(Value),
    ) -> Result<()> {
        ensure!(secs.is_finite() && secs >= 0., "invalid retry interval");
        self.spent += secs;
        if let Some(budget) = self.config.retry_budget_s {
            ensure!(self.spent <= budget, "retry wait budget exhausted")
        }
        event(
            json!({"type":"retry","attempt":attempt,"reason":reason,"status":status,"wait_s":secs}),
        );
        let duration = Duration::try_from_secs_f64(secs)?;
        let start = Instant::now();
        while start.elapsed() < duration {
            ensure!(!shell::INTERRUPTED.load(Ordering::Acquire), "interrupted");
            thread::sleep(
                duration
                    .saturating_sub(start.elapsed())
                    .min(Duration::from_millis(100)),
            );
        }
        Ok(())
    }
}
pub fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<f64> {
    let s = headers.get("retry-after")?.to_str().ok()?;
    s.parse::<f64>()
        .ok()
        .filter(|s| s.is_finite() && *s >= 0.)
        .or_else(|| {
            Some(
                httpdate::parse_http_date(s)
                    .ok()?
                    .duration_since(SystemTime::now())
                    .unwrap_or_default()
                    .as_secs_f64(),
            )
        })
}
