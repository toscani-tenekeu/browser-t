//! Runs and supervises the virtual desktop: Xvfb, PulseAudio and Chrome.
use crate::{config::Config, db::Db, Push};
use anyhow::{bail, Context, Result};
use rand::RngCore;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::sync::{broadcast, watch, Notify};
use tokio::time::sleep;
use tracing::{error, info, warn};

pub struct Desktop {
    cfg: Config,
    db: Db,
    ready: watch::Sender<Option<(u32, u32)>>,
    restart: Notify,
    restart_chrome: Notify,
    events: broadcast::Sender<Push>,
}

impl Desktop {
    pub fn spawn(cfg: Config, db: Db, events: broadcast::Sender<Push>) -> Arc<Self> {
        let (ready, _) = watch::channel(None);
        let d = Arc::new(Desktop { cfg, db, ready, restart: Notify::new(), restart_chrome: Notify::new(), events });
        tokio::spawn(d.clone().run());
        d
    }

    /// Restart everything (needed after a resolution change).
    pub fn restart(&self) {
        self.restart.notify_one();
    }

    /// Restart only Chrome, keeping the display.
    pub fn restart_chrome(&self) {
        self.restart_chrome.notify_one();
    }

    pub fn current(&self) -> Option<(u32, u32)> {
        *self.ready.borrow()
    }

    pub async fn wait_ready(&self) -> (u32, u32) {
        let mut rx = self.ready.subscribe();
        loop {
            if let Some(s) = *rx.borrow_and_update() {
                return s;
            }
            if rx.changed().await.is_err() {
                sleep(Duration::from_secs(1)).await;
            }
        }
    }

    async fn run(self: Arc<Self>) {
        loop {
            if let Err(e) = self.session().await {
                error!("desktop: {e:#}");
            }
            self.ready.send_replace(None);
            let _ = self.events.send(Push::Restart);
            sleep(Duration::from_secs(1)).await;
        }
    }

    async fn session(&self) -> Result<()> {
        let (w, h) = self.db.screen();
        let display = self.cfg.display;
        let sock = format!("/tmp/.X11-unix/X{display}");
        let _ = std::fs::remove_file(&sock);
        let _ = std::fs::remove_file(format!("/tmp/.X{display}-lock"));
        self.write_xauth().await?;

        let mut xvfb = Command::new("Xvfb")
            .arg(self.cfg.display_name())
            .args(["-screen", "0", &format!("{w}x{h}x24"), "-nolisten", "tcp", "-dpi", "96", "-noreset"])
            .arg("-auth")
            .arg(self.cfg.xauth())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("start Xvfb")?;
        for _ in 0..50 {
            if Path::new(&sock).exists() {
                break;
            }
            if let Some(s) = xvfb.try_wait()? {
                bail!("Xvfb exited at start: {s}");
            }
            sleep(Duration::from_millis(100)).await;
        }
        if !Path::new(&sock).exists() {
            bail!("Xvfb did not start");
        }
        info!("Xvfb ready at {w}x{h}");

        let mut pulse = self.spawn_pulse().await?;
        let mut chrome = self.spawn_chrome(w, h)?;
        self.ready.send_replace(Some((w, h)));

        loop {
            tokio::select! {
                r = xvfb.wait() => bail!("Xvfb exited: {r:?}"),
                r = chrome.wait() => {
                    warn!("Chrome exited ({r:?}), starting it again");
                    sleep(Duration::from_secs(1)).await;
                    chrome = self.spawn_chrome(w, h)?;
                }
                r = pulse.wait() => {
                    warn!("PulseAudio exited ({r:?}), starting it again");
                    sleep(Duration::from_secs(1)).await;
                    pulse = self.spawn_pulse().await?;
                }
                _ = self.restart_chrome.notified() => {
                    info!("restarting Chrome");
                    stop_group(&mut chrome).await;
                    chrome = self.spawn_chrome(w, h)?;
                }
                _ = self.restart.notified() => {
                    info!("restarting desktop");
                    stop_group(&mut chrome).await;
                    return Ok(());
                }
            }
        }
    }

    /// Writes the Xauthority file with a FamilyWild entry so the cookie
    /// matches any hostname. `xauth add` keys the entry to the current
    /// hostname, which breaks every new X client once the host is renamed.
    async fn write_xauth(&self) -> Result<()> {
        let path = self.cfg.xauth();
        let _ = std::fs::remove_file(&path);
        let mut cookie = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut cookie);
        let data = xauth_entry(&self.cfg.display.to_string(), &cookie);
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .context("create Xauthority")?;
        f.write_all(&data).context("write Xauthority")?;
        Ok(())
    }

    async fn spawn_pulse(&self) -> Result<Child> {
        let sock = self.cfg.pulse_socket();
        let _ = std::fs::remove_file(&sock);
        let child = Command::new("pulseaudio")
            .args([
                "--daemonize=no",
                "--exit-idle-time=-1",
                "--disallow-exit",
                "--use-pid-file=false",
                "-n",
                "--load=module-null-sink sink_name=browser rate=48000 sink_properties=device.description=Browser",
                &format!("--load=module-native-protocol-unix socket={} auth-anonymous=1", sock.display()),
                "--log-target=stderr",
                "--log-level=error",
            ])
            .env("XDG_RUNTIME_DIR", &self.cfg.run_dir)
            .env_remove("DISPLAY")
            .stdout(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("start pulseaudio")?;
        for _ in 0..50 {
            if sock.exists() {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
        if !sock.exists() {
            warn!("PulseAudio socket missing; the stream will have no sound");
        }
        Ok(child)
    }

    fn spawn_chrome(&self, w: u32, h: u32) -> Result<Child> {
        let profile = self.cfg.profile();
        std::fs::create_dir_all(&profile)?;
        for f in ["SingletonLock", "SingletonSocket", "SingletonCookie"] {
            let _ = std::fs::remove_file(profile.join(f));
        }
        if let Err(e) = prepare_prefs(&profile, &self.cfg.downloads()) {
            warn!("could not write Chrome preferences: {e:#}");
        }
        let verbose = std::env::var("BT_DEBUG").is_ok();
        let scale = self.db.scale();
        let child = Command::new(&self.cfg.chrome)
            .arg(format!("--user-data-dir={}", profile.display()))
            .args([
                "--no-first-run",
                "--no-default-browser-check",
                "--password-store=basic",
                "--ozone-platform=x11",
                "--window-position=0,0",
                &format!("--window-size={w},{h}"),
                "--start-maximized",
                "--disable-features=DialMediaRouteProvider,MediaRouter",
            ])
            .arg(format!("--force-device-scale-factor={scale}"))
            .env("DISPLAY", self.cfg.display_name())
            .env("XAUTHORITY", self.cfg.xauth())
            .env("PULSE_SERVER", format!("unix:{}", self.cfg.pulse_socket().display()))
            .stdout(if verbose { Stdio::inherit() } else { Stdio::null() })
            .stderr(if verbose { Stdio::inherit() } else { Stdio::null() })
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("start {}", self.cfg.chrome))?;
        info!("Chrome started (pid {:?})", child.id());
        Ok(child)
    }
}

/// SIGTERM the whole process group, then SIGKILL after 4 seconds.
async fn stop_group(child: &mut Child) {
    if let Some(pid) = child.id() {
        unsafe { libc::kill(-(pid as i32), libc::SIGTERM) };
        if tokio::time::timeout(Duration::from_secs(4), child.wait()).await.is_err() {
            unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
            let _ = child.wait().await;
        }
    }
}

/// Point Chrome downloads at our folder and mark the last exit as clean (no "restore?" bubble).
fn prepare_prefs(profile: &Path, downloads: &Path) -> Result<()> {
    let dir = profile.join("Default");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("Preferences");
    let mut v: serde_json::Value = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    let dl = downloads.display().to_string();
    let set = |v: &mut serde_json::Value, path: &[&str], val: serde_json::Value| {
        let mut cur = v;
        for k in &path[..path.len() - 1] {
            if !cur.get(*k).map(|x| x.is_object()).unwrap_or(false) {
                cur[*k] = serde_json::json!({});
            }
            cur = cur.get_mut(*k).unwrap();
        }
        cur[path[path.len() - 1]] = val;
    };
    set(&mut v, &["download", "default_directory"], dl.clone().into());
    set(&mut v, &["download", "prompt_for_download"], false.into());
    set(&mut v, &["download", "directory_upgrade"], true.into());
    set(&mut v, &["savefile", "default_directory"], dl.into());
    set(&mut v, &["profile", "exit_type"], "Normal".into());
    set(&mut v, &["profile", "exited_cleanly"], true.into());
    set(&mut v, &["session", "restore_on_startup"], 1.into());
    set(&mut v, &["browser", "has_seen_welcome_page"], true.into());
    std::fs::write(&path, serde_json::to_vec(&v)?)?;
    Ok(())
}

/// One Xauthority record: FamilyWild (any address), the display number and
/// an MIT-MAGIC-COOKIE-1 cookie. All lengths are big-endian u16.
fn xauth_entry(display: &str, cookie: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0xffffu16.to_be_bytes());
    for field in [&b""[..], display.as_bytes(), b"MIT-MAGIC-COOKIE-1", cookie] {
        out.extend_from_slice(&(field.len() as u16).to_be_bytes());
        out.extend_from_slice(field);
    }
    out
}

#[cfg(test)]
mod xauth_tests {
    #[test]
    fn wild_entry_layout() {
        let e = super::xauth_entry("99", &[0xab; 16]);
        assert_eq!(&e[..4], &[0xff, 0xff, 0, 0]);
        assert_eq!(&e[4..8], &[0, 2, b'9', b'9']);
        assert_eq!(&e[8..10], &[0, 18]);
        assert_eq!(&e[10..28], b"MIT-MAGIC-COOKIE-1");
        assert_eq!(&e[28..30], &[0, 16]);
        assert_eq!(e.len(), 46);
    }
}
