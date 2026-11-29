//! Clipboard sync and cursor shape tracking for the virtual X display (XFIXES).
use crate::Push;
use base64::Engine;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::broadcast;
use tracing::{info, warn};
use x11rb::connection::Connection;
use x11rb::protocol::xfixes::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, SelectionNotifyEvent, WindowClass,
    SELECTION_NOTIFY_EVENT,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::CURRENT_TIME;

const MAX_CLIP: usize = 1 << 20;

#[derive(Clone, Copy)]
struct Atoms {
    clipboard: Atom,
    utf8: Atom,
    targets: Atom,
    text: Atom,
    incr: Atom,
    prop: Atom,
}

struct Live {
    conn: Arc<RustConnection>,
    win: u32,
    atoms: Atoms,
}

#[derive(Clone)]
pub struct ClipHandle {
    live: Arc<Mutex<Option<Live>>>,
    owned: Arc<Mutex<String>>,
    pub last_cursor: Arc<Mutex<Option<Arc<str>>>>,
    /// Last text copied inside the remote browser, with a counter that changes on every copy.
    remote: Arc<Mutex<(u64, String)>>,
}

impl ClipHandle {
    pub fn spawn(display: String, events: broadcast::Sender<Push>) -> Self {
        let h = ClipHandle {
            live: Arc::new(Mutex::new(None)),
            owned: Arc::new(Mutex::new(String::new())),
            last_cursor: Arc::new(Mutex::new(None)),
            remote: Arc::new(Mutex::new((0, String::new()))),
        };
        let h2 = h.clone();
        std::thread::Builder::new()
            .name("clipboard".into())
            .spawn(move || loop {
                if let Err(e) = h2.session(&display, &events) {
                    if !e.to_string().contains("connect") {
                        warn!("clipboard: {e:#}");
                    }
                }
                *h2.live.lock().unwrap() = None;
                std::thread::sleep(Duration::from_millis(700));
            })
            .expect("spawn clipboard thread");
        h
    }

    /// Make `text` the remote CLIPBOARD and PRIMARY selection.
    pub fn set(&self, text: String) -> bool {
        *self.owned.lock().unwrap() = text;
        let live = self.live.lock().unwrap();
        let Some(l) = live.as_ref() else { return false };
        let ok = (|| -> anyhow::Result<()> {
            l.conn.set_selection_owner(l.win, l.atoms.clipboard, CURRENT_TIME)?;
            l.conn.set_selection_owner(l.win, AtomEnum::PRIMARY.into(), CURRENT_TIME)?;
            l.conn.get_selection_owner(l.atoms.clipboard)?.reply()?;
            Ok(())
        })();
        ok.is_ok()
    }

    /// Last text copied inside the remote browser, if any.
    pub fn remote_text(&self) -> Option<String> {
        let rm = self.remote.lock().unwrap();
        (rm.0 > 0 && !rm.1.trim().is_empty()).then(|| rm.1.clone())
    }

    /// Counter of remote copies; compare before and after to see a new copy.
    pub fn remote_seq(&self) -> u64 {
        self.remote.lock().unwrap().0
    }

    /// Wait up to `timeout` for a remote copy newer than `seq`.
    pub async fn wait_remote(&self, seq: u64, timeout: std::time::Duration) -> Option<String> {
        let end = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < end {
            {
                let rm = self.remote.lock().unwrap();
                if rm.0 > seq {
                    return Some(rm.1.clone());
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        }
        None
    }

    fn session(&self, display: &str, events: &broadcast::Sender<Push>) -> anyhow::Result<()> {
        let (conn, screen) = x11rb::connect(Some(display)).map_err(|e| anyhow::anyhow!("connect: {e}"))?;
        let conn = Arc::new(conn);
        let root = conn.setup().roots[screen].root;
        conn.xfixes_query_version(5, 0)?.reply()?;
        let win = conn.generate_id()?;
        conn.create_window(0, win, root, 0, 0, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &CreateWindowAux::new())?;
        let atom = |n: &[u8]| -> anyhow::Result<Atom> { Ok(conn.intern_atom(false, n)?.reply()?.atom) };
        let atoms = Atoms {
            clipboard: atom(b"CLIPBOARD")?,
            utf8: atom(b"UTF8_STRING")?,
            targets: atom(b"TARGETS")?,
            text: atom(b"TEXT")?,
            incr: atom(b"INCR")?,
            prop: atom(b"BT_CLIP")?,
        };
        conn.xfixes_select_selection_input(win, atoms.clipboard, xfixes::SelectionEventMask::SET_SELECTION_OWNER)?;
        conn.xfixes_select_cursor_input(root, xfixes::CursorNotifyMask::DISPLAY_CURSOR)?;
        conn.flush()?;
        *self.live.lock().unwrap() = Some(Live { conn: conn.clone(), win, atoms });
        let d: &str = display; info!("clipboard connected to {d}");
        self.push_cursor(&conn, events);

        loop {
            let ev = conn.wait_for_event()?;
            match ev {
                Event::SelectionRequest(e) => {
                    let prop = if e.property == 0 { e.target } else { e.property };
                    let mut reply_prop = prop;
                    if e.target == atoms.targets {
                        conn.change_property32(PropMode::REPLACE, e.requestor, prop, AtomEnum::ATOM,
                            &[atoms.targets, atoms.utf8, AtomEnum::STRING.into(), atoms.text])?;
                    } else if e.target == atoms.utf8 || e.target == atoms.text || e.target == u32::from(AtomEnum::STRING) {
                        let text = self.owned.lock().unwrap().clone();
                        let ty = if e.target == u32::from(AtomEnum::STRING) { AtomEnum::STRING.into() } else { atoms.utf8 };
                        conn.change_property8(PropMode::REPLACE, e.requestor, prop, ty, text.as_bytes())?;
                    } else {
                        reply_prop = 0;
                    }
                    let n = SelectionNotifyEvent {
                        response_type: SELECTION_NOTIFY_EVENT,
                        sequence: 0,
                        time: e.time,
                        requestor: e.requestor,
                        selection: e.selection,
                        target: e.target,
                        property: reply_prop,
                    };
                    conn.send_event(false, e.requestor, EventMask::NO_EVENT, n)?;
                    conn.flush()?;
                }
                Event::XfixesSelectionNotify(e) => {
                    if e.owner != win && e.owner != 0 {
                        conn.convert_selection(win, atoms.clipboard, atoms.utf8, atoms.prop, CURRENT_TIME)?;
                        conn.flush()?;
                    }
                }
                Event::SelectionNotify(e) if e.requestor == win && e.property != 0 => {
                    let r = conn.get_property(true, win, atoms.prop, AtomEnum::ANY, 0, (MAX_CLIP / 4) as u32)?.reply()?;
                    if r.type_ != atoms.incr && !r.value.is_empty() {
                        let text = String::from_utf8_lossy(&r.value).into_owned();
                        {
                            let mut rm = self.remote.lock().unwrap();
                            rm.0 += 1;
                            rm.1 = text.clone();
                        }
                        let msg = serde_json::json!({"t": "clip", "text": text}).to_string();
                        let _ = events.send(Push::Msg(msg.into()));
                    }
                }
                Event::XfixesCursorNotify(_) => self.push_cursor(&conn, events),
                _ => {}
            }
        }
    }

    fn push_cursor(&self, conn: &RustConnection, events: &broadcast::Sender<Push>) {
        let Ok(Ok(img)) = conn.xfixes_get_cursor_image().map(|c| c.reply()) else { return };
        if img.width == 0 || img.width > 128 || img.height > 128 {
            return;
        }
        let mut rgba = Vec::with_capacity(img.cursor_image.len() * 4);
        for p in &img.cursor_image {
            let a = (p >> 24) & 0xff;
            let un = |c: u32| if a == 0 { 0 } else { ((c * 255 + a / 2) / a).min(255) as u8 };
            rgba.extend_from_slice(&[un((p >> 16) & 0xff), un((p >> 8) & 0xff), un(p & 0xff), a as u8]);
        }
        let msg: Arc<str> = serde_json::json!({
            "t": "cursor", "w": img.width, "h": img.height, "hx": img.xhot, "hy": img.yhot,
            "rgba": base64::engine::general_purpose::STANDARD.encode(rgba),
        })
        .to_string()
        .into();
        *self.last_cursor.lock().unwrap() = Some(msg.clone());
        let _ = events.send(Push::Msg(msg));
    }
}
