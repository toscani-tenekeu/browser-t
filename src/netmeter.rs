//! Server network meter: live speed of the main interface and data used this calendar month.
use crate::db::{now, Db};
use crate::Push;
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use tracing::{info, warn};

/// Interface carrying the default route, unless BT_NET_IFACE is set.
fn default_iface() -> Option<String> {
    if let Ok(i) = std::env::var("BT_NET_IFACE") {
        return Some(i);
    }
    let route = std::fs::read_to_string("/proc/net/route").ok()?;
    route
        .lines()
        .skip(1)
        .map(|l| l.split_whitespace().collect::<Vec<_>>())
        .find(|c| c.len() > 2 && c[1] == "00000000")
        .map(|c| c[0].to_string())
}

/// (rx_bytes, tx_bytes) for `iface` since boot.
fn counters(iface: &str) -> Option<(u64, u64)> {
    let dev = std::fs::read_to_string("/proc/net/dev").ok()?;
    for line in dev.lines() {
        let Some((name, rest)) = line.split_once(':') else { continue };
        if name.trim() == iface {
            let f: Vec<u64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
            if f.len() >= 9 {
                return Some((f[0], f[8]));
            }
        }
    }
    None
}

fn boot_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id").map(|s| s.trim().to_string()).unwrap_or_default()
}

fn boot_time() -> i64 {
    std::fs::read_to_string("/proc/stat")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("btime ")).and_then(|l| l[6..].trim().parse().ok()))
        .unwrap_or(0)
}

/// "YYYY-MM" and the unix time of the first second of that month (UTC).
pub fn month_of(ts: i64) -> (String, i64) {
    // civil-from-days (Howard Hinnant), enough for month boundaries without a date crate
    let days = ts.div_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    let start = ts - ((d - 1) * 86400 + ts.rem_euclid(86400));
    (format!("{y:04}-{m:02}"), start)
}

pub fn spawn(db: Db, events: broadcast::Sender<Push>) {
    let Some(iface) = default_iface() else {
        warn!("net meter: no default network interface found");
        return;
    };
    info!("net meter on {iface}");
    tokio::spawn(run(iface, db, events));
}

async fn run(iface: String, db: Db, events: broadcast::Sender<Push>) {
    let boot = boot_id();
    let Some(mut last) = counters(&iface) else { return };
    let mut last_at = Instant::now();

    // Totals for this month. Counters reset on reboot, so we add deltas and remember where we were.
    let (mut month, mut month_start) = month_of(now());
    let mut rx_total: u64 = db.get(&format!("net:{month}:rx")).and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut tx_total: u64 = db.get(&format!("net:{month}:tx")).and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut since: i64 = db.get(&format!("net:{month}:since")).and_then(|v| v.parse().ok()).unwrap_or(0);
    let same_boot = db.get("net:boot").as_deref() == Some(boot.as_str()) && db.get("net:iface").as_deref() == Some(iface.as_str());
    if same_boot {
        // Service restart: add what moved while we were stopped.
        let prx: u64 = db.get("net:last_rx").and_then(|v| v.parse().ok()).unwrap_or(last.0);
        let ptx: u64 = db.get("net:last_tx").and_then(|v| v.parse().ok()).unwrap_or(last.1);
        rx_total += last.0.saturating_sub(prx);
        tx_total += last.1.saturating_sub(ptx);
    } else if since == 0 {
        // First run this month: if the server booted this month, its counters cover the month so far.
        let bt = boot_time();
        if bt >= month_start {
            rx_total += last.0;
            tx_total += last.1;
            since = month_start;
        } else {
            since = now();
        }
    } else {
        // Rebooted: everything since boot is new.
        rx_total += last.0;
        tx_total += last.1;
    }
    if since == 0 {
        since = now();
    }
    let save = |db: &Db, month: &str, rx: u64, tx: u64, since: i64, cur: (u64, u64)| {
        let _ = db.set(&format!("net:{month}:rx"), &rx.to_string());
        let _ = db.set(&format!("net:{month}:tx"), &tx.to_string());
        let _ = db.set(&format!("net:{month}:since"), &since.to_string());
        let _ = db.set("net:boot", &boot);
        let _ = db.set("net:iface", &iface);
        let _ = db.set("net:last_rx", &cur.0.to_string());
        let _ = db.set("net:last_tx", &cur.1.to_string());
    };
    save(&db, &month, rx_total, tx_total, since, last);

    let mut tick: u64 = 0;
    let mut interval = tokio::time::interval(Duration::from_secs(1));
    loop {
        interval.tick().await;
        let Some(cur) = counters(&iface) else { continue };
        let dt = last_at.elapsed().as_secs_f64().max(0.001);
        last_at = Instant::now();
        let drx = cur.0.saturating_sub(last.0);
        let dtx = cur.1.saturating_sub(last.1);
        last = cur;

        let (m, ms) = month_of(now());
        if m != month {
            save(&db, &month, rx_total, tx_total, since, cur);
            month = m;
            month_start = ms;
            rx_total = 0;
            tx_total = 0;
            since = month_start;
        }
        rx_total += drx;
        tx_total += dtx;

        // Only build messages while someone is watching.
        if events.receiver_count() > 0 {
            let msg = serde_json::json!({
                "t": "net",
                "rx": (drx as f64 * 8.0 / dt) as u64,
                "tx": (dtx as f64 * 8.0 / dt) as u64,
                "mrx": rx_total,
                "mtx": tx_total,
                "since": since,
                "month": month,
            })
            .to_string();
            let _ = events.send(Push::Msg(msg.into()));
        }
        tick += 1;
        if tick % 60 == 0 {
            save(&db, &month, rx_total, tx_total, since, cur);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn months() {
        assert_eq!(super::month_of(1795910400).0, "2026-11"); // 2026-11-29
        let (m, start) = super::month_of(1795910400);
        assert_eq!(m, "2026-11");
        assert_eq!(start, 1793491200); // 2026-11-01 00:00 UTC
        assert_eq!(super::month_of(1793491199).0, "2026-10");
    }
}
