use crate::config::{read_cpu_sample, AppConfig, CpuSample};
use crate::cups::{enable_queue, list_queues, QueueState};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio::sync::broadcast;
use tracing::{error, info, warn};

const MONITORED_FILTERS: &[&str] = &[
    "gs.real",
    "foomatic-rip",
    "foo2xqx",
    "foo2zjs",
    "foo2hp",
    "foo2oak",
    "foo2hiperc",
    "pdftopdf",
    "pdftops",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchdogAlert {
    pub timestamp: String,
    pub severity: String,
    pub message: String,
}

#[derive(Debug, Clone)]
struct ProcCpuRecord {
    proc_ticks: u64,
    high_cpu_since: Option<Instant>,
}

pub fn spawn_watchdog(
    config: AppConfig,
    alert_tx: broadcast::Sender<WatchdogAlert>,
) {
    tokio::spawn(async move {
        let interval_secs = config.watchdog_interval_secs.max(5);
        let mut interval = tokio::time::interval(Duration::from_secs(interval_secs));
        let mut prev_sys_cpu: Option<CpuSample> = read_cpu_sample();
        let mut tracked_procs: HashMap<u32, ProcCpuRecord> = HashMap::new();
        let cpu_cores = std::thread::available_parallelism()
            .map(|n| n.get() as f32)
            .unwrap_or(1.0);

        loop {
            interval.tick().await;

            // 1. Auto-recover paused CUPS queues
            if config.auto_enable_queues {
                let queues = list_queues(config.default_page_size).await;
                for q in queues {
                    if q.state == QueueState::Paused || !q.accepting_jobs {
                        warn!(queue = %q.name, reason = %q.state_reason, "watchdog detected paused queue; re-enabling");
                        if enable_queue(&q.name).await.is_ok() {
                            let _ = alert_tx.send(WatchdogAlert {
                                timestamp: chrono::Utc::now().to_rfc3339(),
                                severity: "warn".to_string(),
                                message: format!("Auto-recovered paused queue '{}'", q.name),
                            });
                        }
                    }
                }
            }

            // 2. Monitor /proc filter processes for runaway CPU hangs
            let curr_sys_cpu = read_cpu_sample();
            let sys_delta = match (prev_sys_cpu, curr_sys_cpu) {
                (Some(p), Some(c)) if c.total > p.total => Some(c.total - p.total),
                _ => None,
            };
            prev_sys_cpu = curr_sys_cpu;

            let current_filters = scan_proc_filters(Path::new("/proc"));
            let mut next_tracked: HashMap<u32, ProcCpuRecord> = HashMap::new();

            for (pid, comm, ticks) in current_filters {
                let mut high_since = None;
                if let (Some(prev), Some(delta_total)) = (tracked_procs.get(&pid), sys_delta) {
                    let proc_delta = ticks.saturating_sub(prev.proc_ticks) as f32;
                    let cpu_pct = (proc_delta / delta_total as f32) * cpu_cores * 100.0;

                    if cpu_pct >= config.runaway_cpu_threshold_pct {
                        let started = prev.high_cpu_since.unwrap_or_else(Instant::now);
                        high_since = Some(started);
                        let elapsed = started.elapsed().as_secs();
                        if elapsed >= config.runaway_duration_secs {
                            error!(
                                pid,
                                %comm,
                                cpu_pct,
                                elapsed_secs = elapsed,
                                "terminating runaway print filter process"
                            );
                            terminate_pid(pid).await;
                            let _ = alert_tx.send(WatchdogAlert {
                                timestamp: chrono::Utc::now().to_rfc3339(),
                                severity: "error".to_string(),
                                message: format!(
                                    "Recovered runaway filter '{}' (PID {}, {:.1}% CPU for {}s)",
                                    comm, pid, cpu_pct, elapsed
                                ),
                            });
                            continue;
                        }
                    }
                }

                next_tracked.insert(
                    pid,
                    ProcCpuRecord {
                        proc_ticks: ticks,
                        high_cpu_since: high_since,
                    },
                );
            }

            tracked_procs = next_tracked;
        }
    });
}

async fn terminate_pid(pid: u32) {
    let pid_str = pid.to_string();
    let _ = Command::new("kill").args(["-TERM", &pid_str]).status().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    if Path::new(&format!("/proc/{pid}")).exists() {
        let _ = Command::new("kill").args(["-KILL", &pid_str]).status().await;
        info!(pid, "sent SIGKILL to unresponsive print filter");
    }
}

pub fn scan_proc_filters(proc_root: &Path) -> Vec<(u32, String, u64)> {
    let mut results = Vec::new();
    let Ok(entries) = fs::read_dir(proc_root) else {
        return results;
    };

    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        let stat_path = entry.path().join("stat");
        let Ok(stat) = fs::read_to_string(&stat_path) else {
            continue;
        };
        if let Some((comm, ticks)) = parse_proc_stat_line(&stat) {
            if MONITORED_FILTERS.iter().any(|f| comm.eq_ignore_ascii_case(f)) {
                results.push((pid, comm, ticks));
            }
        }
    }
    results
}

pub fn parse_proc_stat_line(stat: &str) -> Option<(String, u64)> {
    let start_paren = stat.find('(')?;
    let end_paren = stat.rfind(')')?;
    if end_paren <= start_paren {
        return None;
    }
    let comm = stat[start_paren + 1..end_paren].to_string();
    let rest = stat[end_paren + 1..].trim();
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // In /proc/<pid>/stat after '(comm)', field index 0 is state (3rd field overall),
    // utime is overall field 14 -> index 11, stime is overall field 15 -> index 12.
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    Some((comm, utime + stime))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn parses_proc_stat_and_filters() {
        let dir = TempDir::new().unwrap();
        let p_dir = dir.path().join("1234");
        fs::create_dir_all(&p_dir).unwrap();
        // Fields after (gs.real): S(0) ppid(1) pgrp(2) session(3) tty(4) tpgid(5) flags(6) minflt(7) cminflt(8) majflt(9) cmajflt(10) utime(11) stime(12)
        let stat_line = "1234 (gs.real) R 1 1234 1234 0 -1 4194304 100 0 0 0 450 50 0 0 20 0 1 0 1000 1024 100\n";
        fs::write(p_dir.join("stat"), stat_line).unwrap();

        let other_dir = dir.path().join("9999");
        fs::create_dir_all(&other_dir).unwrap();
        fs::write(
            other_dir.join("stat"),
            "9999 (systemd) S 0 1 1 0 -1 4194304 0 0 0 0 10 5 0 0 20 0 1 0 10 1024 100\n",
        )
        .unwrap();

        let found = scan_proc_filters(dir.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, 1234);
        assert_eq!(found[0].1, "gs.real");
        assert_eq!(found[0].2, 500);
    }
}
