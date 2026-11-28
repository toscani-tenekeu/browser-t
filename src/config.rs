use std::path::PathBuf;

/// Runtime configuration, read from environment variables (see README).
#[derive(Clone, Debug)]
pub struct Config {
    pub bind: String,
    pub data_dir: PathBuf,
    pub run_dir: PathBuf,
    pub display: u32,
    pub chrome: String,
    pub rtp_min: u32,
    pub rtp_max: u32,
    pub stun: Option<String>,
    pub quota_bytes: u64,
    pub keep_days: u64,
    pub min_free_bytes: u64,
}

fn env(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

const GB: u64 = 1024 * 1024 * 1024;

impl Config {
    pub fn from_env() -> Self {
        let ports = env("BT_RTP_PORTS", "50000-50100");
        let (rtp_min, rtp_max) = ports
            .split_once('-')
            .and_then(|(a, b)| Some((a.trim().parse().ok()?, b.trim().parse().ok()?)))
            .unwrap_or((50000, 50100));
        let stun = env("BT_STUN", "stun:stun.l.google.com:19302");
        let gb = |k: &str, d: &str| (env(k, d).parse::<f64>().unwrap_or(0.0) * GB as f64) as u64;
        Config {
            bind: env("BT_BIND", "127.0.0.1:3270"),
            data_dir: env("BT_DATA", "/var/lib/browser-t").into(),
            run_dir: env("BT_RUN", "/run/browser-t").into(),
            display: env("BT_DISPLAY", "99").parse().unwrap_or(99),
            chrome: env("BT_CHROME", "google-chrome-stable"),
            rtp_min,
            rtp_max,
            stun: if stun.is_empty() { None } else { Some(stun) },
            quota_bytes: gb("BT_QUOTA_GB", "3"),
            keep_days: env("BT_KEEP_DAYS", "7").parse().unwrap_or(7),
            min_free_bytes: gb("BT_MIN_FREE_GB", "2"),
        }
    }

    pub fn downloads(&self) -> PathBuf {
        self.data_dir.join("downloads")
    }
    pub fn profile(&self) -> PathBuf {
        self.data_dir.join("profile")
    }
    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("browser-t.db")
    }
    pub fn xauth(&self) -> PathBuf {
        self.run_dir.join("Xauthority")
    }
    pub fn pulse_socket(&self) -> PathBuf {
        self.run_dir.join("pulse.sock")
    }
    pub fn display_name(&self) -> String {
        format!(":{}", self.display)
    }
}
