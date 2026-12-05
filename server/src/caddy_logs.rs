//! Caddy access logs, streamed to Panoptikon.
//!
//! When `caddy_access_log_target` is set (e.g. `udp/192.0.2.22:5514`) the
//! generated config adds a `net` log writer that sends every access-log entry
//! of the host servers there as JSON; nothing is written to the Caddy host's
//! disk. Panoptikon listens on `caddy_access_log_listen` (e.g. `0.0.0.0:5514`)
//! and keeps, per hostname, the last lines and per-minute counters for the
//! last hour in memory.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;
use tokio::sync::{Mutex, RwLock};
use tracing::{info, warn};

use crate::api::AppState;

/// Logger name used in the generated config.
pub const LOGGER: &str = "panoptikon";
const LINES_PER_HOST: usize = 200;
const MINUTES_KEPT: i64 = 60;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct AccessLine {
    pub ts: f64,
    pub host: String,
    pub method: String,
    pub uri: String,
    pub status: u16,
    pub duration_ms: f64,
    pub size: u64,
    pub remote_ip: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct MinuteStats {
    pub minute: i64,
    pub count: u64,
    pub s2xx: u64,
    pub s3xx: u64,
    pub s4xx: u64,
    pub s5xx: u64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    #[serde(skip)]
    durations: Vec<f64>,
}

#[derive(Debug, Default)]
pub struct AccessLogStore {
    lines: HashMap<String, VecDeque<AccessLine>>,
    minutes: HashMap<String, BTreeMap<i64, MinuteStats>>,
    pub received: u64,
}

#[derive(Default)]
pub struct AccessLogState {
    pub store: RwLock<AccessLogStore>,
    /// Address the listener is bound to (None = not listening).
    pub listening: Mutex<Option<(String, tokio::task::JoinHandle<()>)>>,
}

impl std::fmt::Debug for AccessLogState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccessLogState").finish_non_exhaustive()
    }
}

pub type SharedAccessLogs = Arc<AccessLogState>;

/// Parse one Caddy JSON access-log entry.
pub fn parse_line(raw: &str) -> Option<AccessLine> {
    let v: Value = serde_json::from_str(raw.trim()).ok()?;
    let req = v.get("request")?;
    let host = req.get("host")?.as_str()?.to_ascii_lowercase();
    let host = host.split(':').next().unwrap_or(&host).to_string();
    Some(AccessLine {
        ts: v.get("ts").and_then(Value::as_f64).unwrap_or(0.0),
        host,
        method: req
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("")
            .into(),
        uri: req.get("uri").and_then(Value::as_str).unwrap_or("").into(),
        status: v.get("status").and_then(Value::as_u64).unwrap_or(0) as u16,
        duration_ms: v.get("duration").and_then(Value::as_f64).unwrap_or(0.0) * 1000.0,
        size: v.get("size").and_then(Value::as_u64).unwrap_or(0),
        remote_ip: req
            .get("remote_ip")
            .and_then(Value::as_str)
            .unwrap_or("")
            .into(),
    })
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

impl AccessLogStore {
    pub fn ingest(&mut self, line: AccessLine) {
        self.received += 1;
        let minute = (line.ts as i64) / 60;
        let m = self
            .minutes
            .entry(line.host.clone())
            .or_default()
            .entry(minute)
            .or_insert_with(|| MinuteStats {
                minute,
                ..Default::default()
            });
        m.count += 1;
        match line.status {
            200..=299 => m.s2xx += 1,
            300..=399 => m.s3xx += 1,
            400..=499 => m.s4xx += 1,
            500..=599 => m.s5xx += 1,
            _ => {}
        }
        m.durations.push(line.duration_ms);
        let mut sorted = m.durations.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        m.p50_ms = percentile(&sorted, 0.5);
        m.p95_ms = percentile(&sorted, 0.95);
        if let Some(per_host) = self.minutes.get_mut(&line.host) {
            while per_host
                .keys()
                .next()
                .is_some_and(|first| *first < minute - MINUTES_KEPT)
            {
                per_host.pop_first();
            }
        }
        let q = self.lines.entry(line.host.clone()).or_default();
        q.push_back(line);
        while q.len() > LINES_PER_HOST {
            q.pop_front();
        }
    }

    /// Newest-first lines and per-minute stats for a set of hostnames.
    pub fn view(&self, names: &[String], limit: usize) -> (Vec<AccessLine>, Vec<MinuteStats>) {
        let mut lines: Vec<AccessLine> = names
            .iter()
            .filter_map(|n| self.lines.get(n))
            .flat_map(|q| q.iter().cloned())
            .collect();
        lines.sort_by(|a, b| b.ts.partial_cmp(&a.ts).unwrap_or(std::cmp::Ordering::Equal));
        lines.truncate(limit);
        let mut merged: BTreeMap<i64, MinuteStats> = BTreeMap::new();
        for n in names {
            for (k, m) in self.minutes.get(n).into_iter().flatten() {
                let e = merged.entry(*k).or_insert_with(|| MinuteStats {
                    minute: *k,
                    ..Default::default()
                });
                e.count += m.count;
                e.s2xx += m.s2xx;
                e.s3xx += m.s3xx;
                e.s4xx += m.s4xx;
                e.s5xx += m.s5xx;
                e.durations.extend(m.durations.iter().copied());
            }
        }
        let minutes = merged
            .into_values()
            .map(|mut m| {
                let mut sorted = std::mem::take(&mut m.durations);
                sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                m.p50_ms = percentile(&sorted, 0.5);
                m.p95_ms = percentile(&sorted, 0.95);
                m
            })
            .collect();
        (lines, minutes)
    }
}

/// Filter for the access log across every host.
#[derive(Debug, Default, Clone)]
pub struct LineFilter {
    /// Hostnames to keep (None = every host).
    pub names: Option<Vec<String>>,
    /// First digit of the status (2..=5).
    pub status_class: Option<u16>,
    /// Substring of the client address.
    pub client: Option<String>,
    /// Unix seconds, inclusive.
    pub since: Option<f64>,
    pub until: Option<f64>,
}

/// Lines per status class (`all` counts every class).
#[derive(Debug, Default, Clone, Serialize, PartialEq, Eq)]
pub struct ClassCounts {
    pub all: u64,
    pub s2xx: u64,
    pub s3xx: u64,
    pub s4xx: u64,
    pub s5xx: u64,
}

impl LineFilter {
    fn keeps_except_status(&self, l: &AccessLine) -> bool {
        if let Some(names) = &self.names {
            if !names.iter().any(|n| n == &l.host) {
                return false;
            }
        }
        if let Some(c) = self.client.as_deref().filter(|c| !c.is_empty()) {
            if !l.remote_ip.contains(c) {
                return false;
            }
        }
        if self.since.is_some_and(|s| l.ts < s) || self.until.is_some_and(|u| l.ts > u) {
            return false;
        }
        true
    }
}

impl AccessLogStore {
    /// Newest-first lines of every host that match `f`, and the per-class
    /// counts of the lines that match every filter except the status class
    /// (for the status chips).
    pub fn query(&self, f: &LineFilter, limit: usize) -> (Vec<AccessLine>, ClassCounts) {
        let mut counts = ClassCounts::default();
        let mut lines: Vec<AccessLine> = Vec::new();
        for l in self.lines.values().flatten() {
            if !f.keeps_except_status(l) {
                continue;
            }
            counts.all += 1;
            let class = l.status / 100;
            match class {
                2 => counts.s2xx += 1,
                3 => counts.s3xx += 1,
                4 => counts.s4xx += 1,
                5 => counts.s5xx += 1,
                _ => {}
            }
            if f.status_class.is_none_or(|c| c == class) {
                lines.push(l.clone());
            }
        }
        lines.sort_by(|a, b| b.ts.partial_cmp(&a.ts).unwrap_or(std::cmp::Ordering::Equal));
        lines.truncate(limit);
        (lines, counts)
    }
}

/// (Re)start the UDP listener to match `caddy_access_log_listen`.
pub async fn ensure_listener(state: &AppState) {
    let want = crate::api::caddy_admin::get_setting(state, "caddy_access_log_listen").await;
    let mut guard = state.caddy_logs.listening.lock().await;
    if guard.as_ref().map(|(a, _)| a.clone()) == want {
        return;
    }
    if let Some((addr, handle)) = guard.take() {
        handle.abort();
        info!(%addr, "Caddy access-log listener stopped");
    }
    let Some(addr) = want else { return };
    let socket = match tokio::net::UdpSocket::bind(&addr).await {
        Ok(s) => s,
        Err(e) => {
            warn!(%addr, "Caddy access-log listener cannot bind: {e}");
            return;
        }
    };
    info!(%addr, "Caddy access-log listener started");
    let logs = state.caddy_logs.clone();
    let handle = tokio::spawn(async move {
        let mut buf = vec![0u8; 65_536];
        loop {
            let Ok((n, _)) = socket.recv_from(&mut buf).await else {
                continue;
            };
            let text = String::from_utf8_lossy(&buf[..n]);
            let mut store = logs.store.write().await;
            for line in text.lines() {
                if let Some(l) = parse_line(line) {
                    store.ingest(l);
                }
            }
        }
    });
    *guard = Some((addr, handle));
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: &str = r#"{"level":"info","ts":1796369932.5,"logger":"http.log.access.panoptikon","msg":"handled request","request":{"remote_ip":"10.0.0.5","remote_port":"5000","client_ip":"10.0.0.5","proto":"HTTP/2.0","method":"GET","host":"Git.Example.com:443","uri":"/api/v1/x","headers":{}},"bytes_read":0,"user_id":"","duration":0.012,"size":512,"status":200,"resp_headers":{}}"#;

    #[test]
    fn parses_caddy_access_log() {
        let l = parse_line(LINE).unwrap();
        assert_eq!(l.host, "git.example.com");
        assert_eq!(l.status, 200);
        assert_eq!(l.method, "GET");
        assert!((l.duration_ms - 12.0).abs() < 0.001);
        assert!(parse_line("not json").is_none());
    }

    #[test]
    fn store_keeps_lines_and_minutes() {
        let mut s = AccessLogStore::default();
        for i in 0..250 {
            let mut l = parse_line(LINE).unwrap();
            l.ts += i as f64;
            l.status = if i % 10 == 0 { 502 } else { 200 };
            s.ingest(l);
        }
        let (lines, minutes) = s.view(&["git.example.com".into()], 50);
        assert_eq!(lines.len(), 50);
        assert!(lines[0].ts > lines[1].ts);
        let total: u64 = minutes.iter().map(|m| m.count).sum();
        assert_eq!(total, 250);
        assert_eq!(minutes.iter().map(|m| m.s5xx).sum::<u64>(), 25);
        assert!(minutes[0].p95_ms >= minutes[0].p50_ms);
    }

    #[test]
    fn query_filters_across_hosts() {
        let mut s = AccessLogStore::default();
        let base = parse_line(LINE).unwrap();
        let mk = |host: &str, ts: f64, status: u16, ip: &str| AccessLine {
            host: host.into(),
            ts,
            status,
            remote_ip: ip.into(),
            ..base.clone()
        };
        s.ingest(mk("a.example.com", 100.0, 200, "10.0.0.5"));
        s.ingest(mk("a.example.com", 101.0, 502, "10.0.0.6"));
        s.ingest(mk("b.example.com", 102.0, 404, "10.0.0.5"));
        s.ingest(mk("b.example.com", 103.0, 301, "192.0.2.9"));

        let (all, counts) = s.query(&LineFilter::default(), 100);
        assert_eq!(all.len(), 4);
        assert_eq!(all[0].ts, 103.0, "newest first across hosts");
        assert_eq!(
            counts,
            ClassCounts {
                all: 4,
                s2xx: 1,
                s3xx: 1,
                s4xx: 1,
                s5xx: 1
            }
        );

        // Status class narrows the lines, not the chip counts.
        let f = LineFilter {
            status_class: Some(5),
            ..Default::default()
        };
        let (lines, counts) = s.query(&f, 100);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].status, 502);
        assert_eq!(counts.all, 4);

        let f = LineFilter {
            names: Some(vec!["b.example.com".into()]),
            ..Default::default()
        };
        let (lines, counts) = s.query(&f, 100);
        assert_eq!(lines.len(), 2);
        assert_eq!(counts.all, 2);

        let f = LineFilter {
            client: Some("10.0.0.5".into()),
            ..Default::default()
        };
        assert_eq!(s.query(&f, 100).0.len(), 2);

        let f = LineFilter {
            since: Some(101.0),
            until: Some(102.0),
            ..Default::default()
        };
        let (lines, _) = s.query(&f, 100);
        assert_eq!(
            lines.iter().map(|l| l.ts).collect::<Vec<_>>(),
            vec![102.0, 101.0]
        );

        assert_eq!(s.query(&LineFilter::default(), 2).0.len(), 2);
    }
}
