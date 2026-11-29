//! Mouse and keyboard injection into the virtual X display through XTEST.
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;
use tracing::{info, warn};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AutoRepeatMode, ChangeKeyboardControlAux, ConnectionExt as _, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT,
    KEY_PRESS_EVENT, KEY_RELEASE_EVENT, MOTION_NOTIFY_EVENT,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

#[derive(Debug)]
pub enum InEv {
    Move(i32, i32),
    Button(u8, bool),
    Wheel(f64, f64),
    Key(u32, bool),
    Type(String),
    PasteKey,
    /// Copy the current tab's address: Ctrl+L, Ctrl+C, Escape.
    CopyUrl,
    ReleaseAll,
}

#[derive(Clone)]
pub struct InputHandle(Sender<InEv>);

impl InputHandle {
    pub fn spawn(display: String) -> Self {
        let (tx, rx) = channel();
        std::thread::Builder::new()
            .name("input".into())
            .spawn(move || run(display, rx))
            .expect("spawn input thread");
        InputHandle(tx)
    }
    pub fn send(&self, ev: InEv) {
        let _ = self.0.send(ev);
    }
}

fn run(display: String, rx: Receiver<InEv>) {
    loop {
        match Injector::connect(&display) {
            Ok(mut inj) => {
                let d: &str = &display; info!("input connected to {d}");
                loop {
                    let ev = match rx.recv() {
                        Ok(e) => e,
                        Err(_) => return,
                    };
                    if let Err(e) = inj.handle(ev) {
                        warn!("input: {e:#}, reconnecting");
                        break;
                    }
                }
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(500));
                while rx.try_recv().is_ok() {}
            }
        }
    }
}

const SHIFT_L: u32 = 0xffe1;
const SHIFT_R: u32 = 0xffe2;
const CTRL_L: u32 = 0xffe3;
const CTRL_R: u32 = 0xffe4;
const WHEEL_STEP: f64 = 50.0;

struct Injector {
    conn: RustConnection,
    root: u32,
    per: u8,
    /// keysym -> (keycode, level) for the lowest level it appears on.
    map: HashMap<u32, (u8, usize)>,
    scratch: Vec<u8>,
    lru: VecDeque<(u8, u32)>,
    pressed: HashMap<u32, u8>,
    buttons: HashSet<u8>,
    wheel: (f64, f64),
}

impl Injector {
    fn connect(display: &str) -> anyhow::Result<Self> {
        let (conn, screen) = x11rb::connect(Some(display))?;
        let root = conn.setup().roots[screen].root;
        conn.xtest_get_version(2, 2)?.reply()?;
        // We forward the client's own key repeats, so turn off server-side repeat.
        conn.change_keyboard_control(&ChangeKeyboardControlAux::new().auto_repeat_mode(AutoRepeatMode::OFF))?;
        let min = conn.setup().min_keycode;
        let max = conn.setup().max_keycode;
        let km = conn.get_keyboard_mapping(min, max - min + 1)?.reply()?;
        let per = km.keysyms_per_keycode;
        let mut map = HashMap::new();
        let mut scratch = Vec::new();
        for (i, chunk) in km.keysyms.chunks(per as usize).enumerate() {
            let kc = min + i as u8;
            if chunk.iter().all(|&k| k == 0) {
                scratch.push(kc);
                continue;
            }
            for (level, &ks) in chunk.iter().enumerate().take(2) {
                if ks != 0 {
                    map.entry(ks).or_insert((kc, level));
                }
            }
        }
        // Keep the highest spare keycodes; 10 is plenty for an LRU of unusual characters.
        scratch.reverse();
        scratch.truncate(10);
        conn.flush()?;
        Ok(Injector { conn, root, per, map, scratch, lru: VecDeque::new(), pressed: HashMap::new(), buttons: HashSet::new(), wheel: (0.0, 0.0) })
    }

    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) -> anyhow::Result<()> {
        self.conn.xtest_fake_input(kind, detail, 0, self.root, x, y, 0)?;
        Ok(())
    }

    fn shift(&self) -> bool {
        self.pressed.contains_key(&SHIFT_L) || self.pressed.contains_key(&SHIFT_R)
    }

    fn keycode_for(&mut self, ks: u32) -> anyhow::Result<u8> {
        let special = ks >= 0xfe00 && ks <= 0xffff;
        if let Some(&(kc, level)) = self.map.get(&ks) {
            if special || (level == 0 && !self.shift()) || (level == 1 && self.shift()) {
                return Ok(kc);
            }
        }
        // Map the keysym onto a spare keycode at every level, so modifiers can't change it.
        if let Some(pos) = self.lru.iter().position(|&(_, k)| k == ks) {
            let e = self.lru.remove(pos).unwrap();
            self.lru.push_back(e);
            return Ok(e.0);
        }
        let kc = if self.lru.len() < self.scratch.len() {
            self.scratch[self.lru.len()]
        } else {
            let pressed: HashSet<u8> = self.pressed.values().copied().collect();
            let pos = self.lru.iter().position(|(kc, _)| !pressed.contains(kc)).unwrap_or(0);
            self.lru.remove(pos).map(|e| e.0).unwrap_or(255)
        };
        let syms = vec![ks; self.per as usize];
        self.conn.change_keyboard_mapping(1, kc, self.per, &syms)?;
        self.conn.get_input_focus()?.reply()?; // round trip so the new mapping is in place
        self.lru.push_back((kc, ks));
        Ok(kc)
    }

    fn key(&mut self, ks: u32, down: bool) -> anyhow::Result<()> {
        if down {
            if let Some(&kc) = self.pressed.get(&ks) {
                // Repeat from the client: release + press, like X's own auto-repeat.
                self.fake(KEY_RELEASE_EVENT, kc, 0, 0)?;
                self.fake(KEY_PRESS_EVENT, kc, 0, 0)?;
                return Ok(());
            }
            let kc = self.keycode_for(ks)?;
            self.fake(KEY_PRESS_EVENT, kc, 0, 0)?;
            self.pressed.insert(ks, kc);
        } else if let Some(kc) = self.pressed.remove(&ks) {
            self.fake(KEY_RELEASE_EVENT, kc, 0, 0)?;
        }
        Ok(())
    }

    fn tap(&mut self, ks: u32) -> anyhow::Result<()> {
        self.key(ks, true)?;
        self.key(ks, false)
    }

    fn handle(&mut self, ev: InEv) -> anyhow::Result<()> {
        match ev {
            InEv::Move(x, y) => self.fake(MOTION_NOTIFY_EVENT, 0, x.clamp(0, 16000) as i16, y.clamp(0, 16000) as i16)?,
            InEv::Button(b, down) => {
                if down {
                    if self.buttons.insert(b) {
                        self.fake(BUTTON_PRESS_EVENT, b, 0, 0)?;
                    }
                } else if self.buttons.remove(&b) {
                    self.fake(BUTTON_RELEASE_EVENT, b, 0, 0)?;
                }
            }
            InEv::Wheel(dx, dy) => {
                self.wheel.0 += dx;
                self.wheel.1 += dy;
                let mut clicks = Vec::new();
                while self.wheel.1 >= WHEEL_STEP { clicks.push(5); self.wheel.1 -= WHEEL_STEP; }
                while self.wheel.1 <= -WHEEL_STEP { clicks.push(4); self.wheel.1 += WHEEL_STEP; }
                while self.wheel.0 >= WHEEL_STEP { clicks.push(7); self.wheel.0 -= WHEEL_STEP; }
                while self.wheel.0 <= -WHEEL_STEP { clicks.push(6); self.wheel.0 += WHEEL_STEP; }
                for b in clicks.into_iter().take(20) {
                    self.fake(BUTTON_PRESS_EVENT, b, 0, 0)?;
                    self.fake(BUTTON_RELEASE_EVENT, b, 0, 0)?;
                }
            }
            InEv::Key(ks, down) => self.key(ks, down)?,
            InEv::Type(text) => {
                for c in text.chars().take(20_000) {
                    let ks = match c {
                        '\n' => 0xff0d,
                        '\t' => 0xff09,
                        '\r' => continue,
                        c => char_keysym(c),
                    };
                    self.tap(ks)?;
                }
            }
            InEv::CopyUrl => {
                for (_, kc) in std::mem::take(&mut self.pressed) {
                    self.fake(KEY_RELEASE_EVENT, kc, 0, 0)?;
                }
                self.key(CTRL_L, true)?;
                self.tap('l' as u32)?;
                self.conn.flush()?;
                std::thread::sleep(Duration::from_millis(60));
                self.tap('c' as u32)?;
                self.key(CTRL_L, false)?;
                self.conn.flush()?;
                std::thread::sleep(Duration::from_millis(60));
                self.tap(0xff1b)?; // Escape: leave the address bar
            }
            InEv::PasteKey => {
                let had_ctrl = self.pressed.contains_key(&CTRL_L) || self.pressed.contains_key(&CTRL_R);
                if !had_ctrl { self.key(CTRL_L, true)?; }
                self.tap('v' as u32)?;
                if !had_ctrl { self.key(CTRL_L, false)?; }
            }
            InEv::ReleaseAll => {
                for (_, kc) in std::mem::take(&mut self.pressed) {
                    self.fake(KEY_RELEASE_EVENT, kc, 0, 0)?;
                }
                for b in std::mem::take(&mut self.buttons) {
                    self.fake(BUTTON_RELEASE_EVENT, b, 0, 0)?;
                }
            }
        }
        self.conn.flush()?;
        Ok(())
    }
}

pub fn char_keysym(c: char) -> u32 {
    let cp = c as u32;
    if (0x20..=0x7e).contains(&cp) || (0xa0..=0xff).contains(&cp) {
        cp
    } else {
        0x0100_0000 | cp
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn keysyms() {
        assert_eq!(super::char_keysym('a'), 0x61);
        assert_eq!(super::char_keysym('é'), 0xe9);
        assert_eq!(super::char_keysym('€'), 0x0100_20ac);
    }
}
