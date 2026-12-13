//! Input for desktops that inject events themselves (GNOME's Mutter, KDE's KWin): the
//! compositor applies its own keymap, so nothing here uploads one. Mac modifiers and keys
//! with a fixed position become evdev codes; every other character goes over as a keysym
//! and the compositor finds the key and the Shift or AltGr level that types it.
//!
//! Typing therefore follows the desktop's layout, not `keyboard.layout`, the same as a
//! keyboard plugged into that machine.

use std::collections::HashMap;

use anyhow::Result;

use super::keyboard::{KeyboardConfig, modifier_evdev};
use super::pointer::{PointerConfig, PointerEngine, PtrAction};
use super::{InputSink, ScrollEvent, keysym, kvk};

/// What a compositor-side injector is asked to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    /// An evdev key code, read through the desktop's keymap.
    Code(u32),
    /// A keysym the compositor maps to a key itself.
    Sym(u32),
}

/// The compositor end: GNOME's remote-desktop session or KDE's fake-input.
pub trait Injector: Send {
    fn key(&mut self, key: Key, down: bool) -> Result<()>;
    fn pointer(&mut self, actions: &[PtrAction]) -> Result<()>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum KeyId {
    Sym(u32),
    Kvk(u16),
    Evdev(u32),
}

/// Pairs presses with releases and counts keys held by more than one source, so a key goes
/// up only when the last thing holding it lets go.
pub struct KeyMapper {
    cfg: KeyboardConfig,
    pressed: HashMap<KeyId, Key>,
    refs: HashMap<Key, u32>,
}

impl KeyMapper {
    pub fn new(cfg: KeyboardConfig) -> Self {
        Self {
            cfg,
            pressed: HashMap::new(),
            refs: HashMap::new(),
        }
    }

    pub fn key(&mut self, down: bool, keysym: u32, mac_keycode: Option<u16>) -> Vec<(Key, bool)> {
        if mac_keycode == Some(kvk::KVK_FUNCTION) {
            return vec![];
        }
        let id = match mac_keycode {
            Some(k) if kvk::modifier(k).is_some() || kvk::to_evdev(k).is_some() => KeyId::Kvk(k),
            // A dead key's placeholder with no usable key code: nothing to type.
            _ if keysym == 0 => return vec![],
            _ => KeyId::Sym(keysym::fold(keysym)),
        };
        if down {
            let key = self.resolve(id, keysym);
            self.press(id, key)
        } else {
            self.release(id)
        }
    }

    pub fn physical_key(&mut self, down: bool, code: u32) -> Vec<(Key, bool)> {
        let id = KeyId::Evdev(code);
        if down {
            self.press(id, Key::Code(code))
        } else {
            self.release(id)
        }
    }

    pub fn release_all(&mut self) -> Vec<(Key, bool)> {
        self.pressed.clear();
        let mut out: Vec<_> = self.refs.drain().map(|(k, _)| (k, false)).collect();
        out.sort_by_key(|(k, _)| matches!(k, Key::Code(_)));
        out
    }

    fn resolve(&self, id: KeyId, keysym: u32) -> Key {
        match id {
            KeyId::Evdev(c) => Key::Code(c),
            KeyId::Kvk(k) => match kvk::modifier(k) {
                Some(m) => Key::Code(modifier_evdev(&self.cfg, m)),
                None => Key::Code(kvk::to_evdev(k).expect("checked in key()")),
            },
            KeyId::Sym(_) => {
                if let Some(m) = keysym::modifier(keysym) {
                    Key::Code(modifier_evdev(&self.cfg, m))
                } else if let Some(c) = keysym::fixed(keysym) {
                    Key::Code(c)
                } else {
                    Key::Sym(keysym)
                }
            }
        }
    }

    fn press(&mut self, id: KeyId, key: Key) -> Vec<(Key, bool)> {
        if self.pressed.contains_key(&id) {
            // Auto-repeat: the desktop repeats on its own.
            return vec![];
        }
        self.pressed.insert(id, key);
        let n = self.refs.entry(key).or_insert(0);
        *n += 1;
        if *n == 1 { vec![(key, true)] } else { vec![] }
    }

    fn release(&mut self, id: KeyId) -> Vec<(Key, bool)> {
        let Some(key) = self.pressed.remove(&id) else {
            return vec![];
        };
        let n = self.refs.entry(key).or_insert(1);
        *n -= 1;
        if *n > 0 {
            return vec![];
        }
        self.refs.remove(&key);
        vec![(key, false)]
    }
}

/// `InputSink` over any `Injector`.
pub struct DesktopInput<I: Injector> {
    keys: KeyMapper,
    ptr: PointerEngine,
    inj: I,
}

impl<I: Injector> DesktopInput<I> {
    pub fn new(inj: I, keyboard: KeyboardConfig, width: u32, height: u32) -> Self {
        Self {
            keys: KeyMapper::new(keyboard),
            ptr: PointerEngine::new(PointerConfig::default(), width, height),
            inj,
        }
    }

    fn keys(&mut self, keys: Vec<(Key, bool)>) -> Result<()> {
        for (k, down) in keys {
            self.inj.key(k, down)?;
        }
        Ok(())
    }

    fn ptr(&mut self, actions: Vec<PtrAction>) -> Result<()> {
        if actions.is_empty() {
            return Ok(());
        }
        self.inj.pointer(&actions)
    }
}

impl<I: Injector> InputSink for DesktopInput<I> {
    fn key(&mut self, down: bool, keysym: u32, mac_keycode: Option<u16>) -> Result<()> {
        let k = self.keys.key(down, keysym, mac_keycode);
        self.keys(k)
    }

    fn physical_key(&mut self, down: bool, code: u32) -> Result<()> {
        let k = self.keys.physical_key(down, code);
        self.keys(k)
    }

    fn wheel(&mut self, x: i32, y: i32) -> Result<()> {
        let a = self.ptr.wheel(x, y);
        self.ptr(a)
    }

    fn extra_button(&mut self, button: u8, down: bool) -> Result<()> {
        let a = self.ptr.extra_button(button, down);
        self.ptr(a)
    }

    fn pointer(&mut self, x: i32, y: i32, buttons: u8) -> Result<()> {
        let a = self.ptr.pointer(x, y, buttons);
        self.ptr(a)
    }

    fn scroll(&mut self, ev: &ScrollEvent) -> Result<()> {
        let a = self.ptr.scroll(ev);
        self.ptr(a)
    }

    fn set_extent(&mut self, width: u32, height: u32) {
        self.ptr.set_extent(width, height);
    }

    fn set_input_source(&mut self, id: &str) -> Result<()> {
        tracing::debug!(
            id,
            "the desktop's own layout applies; ignoring the Mac input source"
        );
        Ok(())
    }

    fn release_all(&mut self) -> Result<()> {
        let k = self.keys.release_all();
        self.keys(k)?;
        let a = self.ptr.release_all();
        self.ptr(a)
    }
}

impl<I: Injector> Drop for DesktopInput<I> {
    fn drop(&mut self) {
        let _ = InputSink::release_all(self);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::evdev::*;

    fn mapper() -> KeyMapper {
        KeyMapper::new(KeyboardConfig::default())
    }

    #[test]
    fn printable_keysyms_go_to_the_compositor() {
        let mut m = mapper();
        assert_eq!(
            m.key(true, 'ñ' as u32, None),
            [(Key::Sym('ñ' as u32), true)]
        );
        assert_eq!(
            m.key(false, 'ñ' as u32, None),
            [(Key::Sym('ñ' as u32), false)]
        );
    }

    #[test]
    fn release_matches_the_press_across_case() {
        let mut m = mapper();
        assert_eq!(
            m.key(true, 'A' as u32, None),
            [(Key::Sym('A' as u32), true)]
        );
        // Shift went up first, so the release names the lower-case letter.
        assert_eq!(
            m.key(false, 'a' as u32, None),
            [(Key::Sym('A' as u32), false)]
        );
    }

    #[test]
    fn mac_modifiers_follow_the_mapping() {
        let mut m = mapper();
        // kVK_Command (0x37) is Super by default.
        assert_eq!(
            m.key(true, 0xffe7, Some(0x37)),
            [(Key::Code(KEY_LEFTMETA), true)]
        );
        // Control_L keysym without a keycode.
        assert_eq!(m.key(true, 0xffe3, None), [(Key::Code(KEY_LEFTCTRL), true)]);
    }

    #[test]
    fn positional_keys_and_fixed_keysyms_are_codes() {
        let mut m = mapper();
        // kVK_ANSI_A is 0x00.
        assert_eq!(
            m.key(true, 'a' as u32, Some(0x00)),
            [(Key::Code(KEY_A), true)]
        );
        // Return.
        assert_eq!(m.key(true, 0xff0d, None), [(Key::Code(KEY_ENTER), true)]);
    }

    #[test]
    fn dead_key_goes_by_position() {
        let mut m = mapper();
        // The Mac's dead acute: keysym 0 with kVK 0x21 (the key right of P), then á on A.
        assert_eq!(
            m.key(true, 0, Some(0x21)),
            [(Key::Code(KEY_LEFTBRACE), true)]
        );
        assert_eq!(
            m.key(false, 0, Some(0x21)),
            [(Key::Code(KEY_LEFTBRACE), false)]
        );
        assert_eq!(m.key(true, 0xe1, Some(0x00)), [(Key::Code(KEY_A), true)]);
        // Keysym 0 without a key code types nothing.
        assert!(m.key(true, 0, None).is_empty());
    }

    #[test]
    fn repeats_and_shared_keys_are_counted() {
        let mut m = mapper();
        assert_eq!(m.key(true, 0xffe3, None).len(), 1);
        assert!(m.key(true, 0xffe3, None).is_empty(), "auto-repeat");
        // Physical Left Control holds the same key.
        assert!(m.physical_key(true, KEY_LEFTCTRL).is_empty());
        assert!(m.key(false, 0xffe3, None).is_empty());
        assert_eq!(
            m.physical_key(false, KEY_LEFTCTRL),
            [(Key::Code(KEY_LEFTCTRL), false)]
        );
        assert!(m.key(false, 0xffe3, None).is_empty(), "already released");
    }

    #[test]
    fn release_all_lifts_symbols_before_modifiers() {
        let mut m = mapper();
        m.key(true, 0xffe1, None);
        m.key(true, 'B' as u32, None);
        let out = m.release_all();
        assert_eq!(out.first(), Some(&(Key::Sym('B' as u32), false)));
        assert_eq!(out.last(), Some(&(Key::Code(KEY_LEFTSHIFT), false)));
        assert!(m.release_all().is_empty());
    }
}
