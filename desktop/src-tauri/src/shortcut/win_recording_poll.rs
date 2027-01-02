//! Windows shortcut-recording key sampler.
//!
//! Mapping and edge detection are plain Rust so they compile and run on Linux
//! CI. Live `GetAsyncKeyState` sampling is Windows-only.

use handy_keys::{Key, KeyEvent, Modifiers};
use std::collections::HashSet;

/// Virtual-key codes polled while recording. Side-specific modifiers only:
/// generic `VK_SHIFT` / `VK_CONTROL` / `VK_MENU` would double-count.
pub const WATCHED_VKS: &[u16] = &[
    0x08, // Backspace
    0x09, // Tab
    0x0C, // Clear / keypad 5 with NumLock off
    0x0D, // Return
    0x1B, // Escape
    0x20, // Space
    0x21, // PageUp
    0x22, // PageDown
    0x23, // End
    0x24, // Home
    0x25, // Left
    0x26, // Up
    0x27, // Right
    0x28, // Down
    0x2D, // Insert
    0x2E, // Delete
    0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, // 0-9
    0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, // A-J
    0x4B, 0x4C, 0x4D, 0x4E, 0x4F, 0x50, 0x51, 0x52, 0x53, 0x54, // K-T
    0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, // U-Z
    0x5B, // LWin
    0x5C, // RWin
    0x60, 0x61, 0x62, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, // keypad 0-9
    0x6A, // keypad *
    0x6B, // keypad +
    0x6D, // keypad -
    0x6E, // keypad .
    0x6F, // keypad /
    0x70, 0x71, 0x72, 0x73, 0x74, 0x75, 0x76, 0x77, // F1-F8
    0x78, 0x79, 0x7A, 0x7B, 0x7C, 0x7D, 0x7E, 0x7F, // F9-F16
    0x80, 0x81, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, // F17-F24
    0xA0, // LShift
    0xA1, // RShift
    0xA2, // LControl
    0xA3, // RControl
    0xA4, // LMenu
    0xA5, // RMenu
    0xBA, // OEM_1 ;
    0xBB, // OEM_PLUS =
    0xBC, // OEM_COMMA ,
    0xBD, // OEM_MINUS -
    0xBE, // OEM_PERIOD .
    0xBF, // OEM_2 /
    0xC0, // OEM_3 `
    0xDB, // OEM_4 [
    0xDC, // OEM_5 \
    0xDD, // OEM_6 ]
    0xDE, // OEM_7 '
    0xE2, // OEM_102
    // Keys commonly emitted by remapping and macro tools.
    0x03, // Cancel / Ctrl+Pause
    0x04, // Middle mouse
    0x05, // XButton1
    0x06, // XButton2
    0x13, // Pause
    0x14, // CapsLock
    0x2C, // PrintScreen
    0x5D, // Apps
    0x90, // NumLock
    0x91, // ScrollLock
    0xB0, // Media next
    0xB1, // Media previous
    0xB2, // Media stop
    0xB3, // Media play/pause
];

pub const VK_LWIN: u16 = 0x5B;
pub const VK_LMENU: u16 = 0xA4;
pub const VK_LCONTROL: u16 = 0xA2;
pub const VK_LSHIFT: u16 = 0xA0;
pub const VK_F6: u16 = 0x75;
pub const VK_F7: u16 = 0x76;
pub const VK_F9: u16 = 0x78;
pub const VK_ESCAPE: u16 = 0x1B;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MappedVk {
    Modifier(Modifiers),
    Key(Key),
}

/// Map a Windows virtual-key code to a handy-keys modifier or key.
pub fn map_vk(vk: u16) -> Option<MappedVk> {
    match vk {
        0xA0 => Some(MappedVk::Modifier(Modifiers::SHIFT_LEFT)),
        0xA1 => Some(MappedVk::Modifier(Modifiers::SHIFT_RIGHT)),
        0xA2 => Some(MappedVk::Modifier(Modifiers::CTRL_LEFT)),
        0xA3 => Some(MappedVk::Modifier(Modifiers::CTRL_RIGHT)),
        0xA4 => Some(MappedVk::Modifier(Modifiers::OPT_LEFT)),
        0xA5 => Some(MappedVk::Modifier(Modifiers::OPT_RIGHT)),
        0x5B => Some(MappedVk::Modifier(Modifiers::CMD_LEFT)),
        0x5C => Some(MappedVk::Modifier(Modifiers::CMD_RIGHT)),
        0x41 => Some(MappedVk::Key(Key::A)),
        0x42 => Some(MappedVk::Key(Key::B)),
        0x43 => Some(MappedVk::Key(Key::C)),
        0x44 => Some(MappedVk::Key(Key::D)),
        0x45 => Some(MappedVk::Key(Key::E)),
        0x46 => Some(MappedVk::Key(Key::F)),
        0x47 => Some(MappedVk::Key(Key::G)),
        0x48 => Some(MappedVk::Key(Key::H)),
        0x49 => Some(MappedVk::Key(Key::I)),
        0x4A => Some(MappedVk::Key(Key::J)),
        0x4B => Some(MappedVk::Key(Key::K)),
        0x4C => Some(MappedVk::Key(Key::L)),
        0x4D => Some(MappedVk::Key(Key::M)),
        0x4E => Some(MappedVk::Key(Key::N)),
        0x4F => Some(MappedVk::Key(Key::O)),
        0x50 => Some(MappedVk::Key(Key::P)),
        0x51 => Some(MappedVk::Key(Key::Q)),
        0x52 => Some(MappedVk::Key(Key::R)),
        0x53 => Some(MappedVk::Key(Key::S)),
        0x54 => Some(MappedVk::Key(Key::T)),
        0x55 => Some(MappedVk::Key(Key::U)),
        0x56 => Some(MappedVk::Key(Key::V)),
        0x57 => Some(MappedVk::Key(Key::W)),
        0x58 => Some(MappedVk::Key(Key::X)),
        0x59 => Some(MappedVk::Key(Key::Y)),
        0x5A => Some(MappedVk::Key(Key::Z)),
        0x30 => Some(MappedVk::Key(Key::Num0)),
        0x31 => Some(MappedVk::Key(Key::Num1)),
        0x32 => Some(MappedVk::Key(Key::Num2)),
        0x33 => Some(MappedVk::Key(Key::Num3)),
        0x34 => Some(MappedVk::Key(Key::Num4)),
        0x35 => Some(MappedVk::Key(Key::Num5)),
        0x36 => Some(MappedVk::Key(Key::Num6)),
        0x37 => Some(MappedVk::Key(Key::Num7)),
        0x38 => Some(MappedVk::Key(Key::Num8)),
        0x39 => Some(MappedVk::Key(Key::Num9)),
        0x70 => Some(MappedVk::Key(Key::F1)),
        0x71 => Some(MappedVk::Key(Key::F2)),
        0x72 => Some(MappedVk::Key(Key::F3)),
        0x73 => Some(MappedVk::Key(Key::F4)),
        0x74 => Some(MappedVk::Key(Key::F5)),
        0x75 => Some(MappedVk::Key(Key::F6)),
        0x76 => Some(MappedVk::Key(Key::F7)),
        0x77 => Some(MappedVk::Key(Key::F8)),
        0x78 => Some(MappedVk::Key(Key::F9)),
        0x79 => Some(MappedVk::Key(Key::F10)),
        0x7A => Some(MappedVk::Key(Key::F11)),
        0x7B => Some(MappedVk::Key(Key::F12)),
        0x7C => Some(MappedVk::Key(Key::F13)),
        0x7D => Some(MappedVk::Key(Key::F14)),
        0x7E => Some(MappedVk::Key(Key::F15)),
        0x7F => Some(MappedVk::Key(Key::F16)),
        0x80 => Some(MappedVk::Key(Key::F17)),
        0x81 => Some(MappedVk::Key(Key::F18)),
        0x82 => Some(MappedVk::Key(Key::F19)),
        0x83 => Some(MappedVk::Key(Key::F20)),
        0x84 => Some(MappedVk::Key(Key::F21)),
        0x85 => Some(MappedVk::Key(Key::F22)),
        0x86 => Some(MappedVk::Key(Key::F23)),
        0x87 => Some(MappedVk::Key(Key::F24)),
        0x08 => Some(MappedVk::Key(Key::Delete)),
        0x2E => Some(MappedVk::Key(Key::ForwardDelete)),
        0x2D => Some(MappedVk::Key(Key::Insert)),
        0x09 => Some(MappedVk::Key(Key::Tab)),
        0x1B => Some(MappedVk::Key(Key::Escape)),
        0x20 => Some(MappedVk::Key(Key::Space)),
        0x0D => Some(MappedVk::Key(Key::Return)),
        0x21 => Some(MappedVk::Key(Key::PageUp)),
        0x22 => Some(MappedVk::Key(Key::PageDown)),
        0x23 => Some(MappedVk::Key(Key::End)),
        0x24 => Some(MappedVk::Key(Key::Home)),
        0x25 => Some(MappedVk::Key(Key::LeftArrow)),
        0x26 => Some(MappedVk::Key(Key::UpArrow)),
        0x27 => Some(MappedVk::Key(Key::RightArrow)),
        0x28 => Some(MappedVk::Key(Key::DownArrow)),
        0x60 => Some(MappedVk::Key(Key::Keypad0)),
        0x61 => Some(MappedVk::Key(Key::Keypad1)),
        0x62 => Some(MappedVk::Key(Key::Keypad2)),
        0x63 => Some(MappedVk::Key(Key::Keypad3)),
        0x64 => Some(MappedVk::Key(Key::Keypad4)),
        0x65 => Some(MappedVk::Key(Key::Keypad5)),
        0x66 => Some(MappedVk::Key(Key::Keypad6)),
        0x67 => Some(MappedVk::Key(Key::Keypad7)),
        0x68 => Some(MappedVk::Key(Key::Keypad8)),
        0x69 => Some(MappedVk::Key(Key::Keypad9)),
        0x6A => Some(MappedVk::Key(Key::KeypadMultiply)),
        0x6B => Some(MappedVk::Key(Key::KeypadPlus)),
        0x6D => Some(MappedVk::Key(Key::KeypadMinus)),
        0x6E => Some(MappedVk::Key(Key::KeypadDecimal)),
        0x6F => Some(MappedVk::Key(Key::KeypadDivide)),
        0x0C => Some(MappedVk::Key(Key::KeypadClear)),
        0xBA => Some(MappedVk::Key(Key::Semicolon)),
        0xBB => Some(MappedVk::Key(Key::Equal)),
        0xBC => Some(MappedVk::Key(Key::Comma)),
        0xBD => Some(MappedVk::Key(Key::Minus)),
        0xBE => Some(MappedVk::Key(Key::Period)),
        0xBF => Some(MappedVk::Key(Key::Slash)),
        0xC0 => Some(MappedVk::Key(Key::Grave)),
        0xDB => Some(MappedVk::Key(Key::LeftBracket)),
        0xDC => Some(MappedVk::Key(Key::Backslash)),
        0xDD => Some(MappedVk::Key(Key::RightBracket)),
        0xDE => Some(MappedVk::Key(Key::Quote)),
        0xE2 => Some(MappedVk::Key(Key::Section)),
        0x03 | 0x13 => Some(MappedVk::Key(Key::Pause)),
        0x04 => Some(MappedVk::Key(Key::MouseMiddle)),
        0x05 => Some(MappedVk::Key(Key::MouseX1)),
        0x06 => Some(MappedVk::Key(Key::MouseX2)),
        0x14 => Some(MappedVk::Key(Key::CapsLock)),
        0x2C => Some(MappedVk::Key(Key::PrintScreen)),
        0x5D => Some(MappedVk::Key(Key::ContextMenu)),
        0x90 => Some(MappedVk::Key(Key::NumLock)),
        0x91 => Some(MappedVk::Key(Key::ScrollLock)),
        0xB0 => Some(MappedVk::Key(Key::NextTrack)),
        0xB1 => Some(MappedVk::Key(Key::PrevTrack)),
        0xB2 => Some(MappedVk::Key(Key::Stop)),
        0xB3 => Some(MappedVk::Key(Key::PlayPause)),
        _ => None,
    }
}

/// Edge detector for recording. Keys held when recording starts stay ignored
/// until they are released.
#[derive(Debug)]
pub struct RecordingPoller {
    prev_down: HashSet<u16>,
    ignore_until_up: HashSet<u16>,
    modifiers: Modifiers,
}

impl RecordingPoller {
    pub fn new() -> Self {
        Self {
            prev_down: HashSet::new(),
            ignore_until_up: HashSet::new(),
            modifiers: Modifiers::empty(),
        }
    }

    pub fn begin_recording(&mut self, currently_down: impl IntoIterator<Item = u16>) {
        self.prev_down = currently_down.into_iter().collect();
        self.ignore_until_up = self.prev_down.clone();
        self.modifiers = Modifiers::empty();
    }

    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub fn reset(&mut self) {
        self.prev_down.clear();
        self.ignore_until_up.clear();
        self.modifiers = Modifiers::empty();
    }

    pub fn apply_sample(&mut self, currently_down: &HashSet<u16>) -> Vec<KeyEvent> {
        let mut downs = Vec::new();
        let mut ups = Vec::new();

        for &vk in WATCHED_VKS {
            let now_down = currently_down.contains(&vk);
            let was_down = self.prev_down.contains(&vk);
            if now_down == was_down {
                continue;
            }
            if self.ignore_until_up.contains(&vk) {
                if !now_down {
                    self.ignore_until_up.remove(&vk);
                }
                continue;
            }
            if now_down {
                downs.push(vk);
            } else {
                ups.push(vk);
            }
        }

        self.prev_down = currently_down
            .iter()
            .copied()
            .filter(|vk| map_vk(*vk).is_some())
            .collect();

        let mut events = Vec::new();

        for vk in &downs {
            if let Some(MappedVk::Modifier(changed)) = map_vk(*vk) {
                self.modifiers |= changed;
                events.push(KeyEvent {
                    modifiers: self.modifiers,
                    key: None,
                    is_key_down: true,
                    changed_modifier: Some(changed),
                });
            }
        }
        for vk in &downs {
            if let Some(MappedVk::Key(key)) = map_vk(*vk) {
                events.push(KeyEvent {
                    modifiers: self.modifiers,
                    key: Some(key),
                    is_key_down: true,
                    changed_modifier: None,
                });
            }
        }
        for vk in &ups {
            if let Some(MappedVk::Key(key)) = map_vk(*vk) {
                events.push(KeyEvent {
                    modifiers: self.modifiers,
                    key: Some(key),
                    is_key_down: false,
                    changed_modifier: None,
                });
            }
        }
        for vk in &ups {
            if let Some(MappedVk::Modifier(changed)) = map_vk(*vk) {
                self.modifiers &= !changed;
                events.push(KeyEvent {
                    modifiers: self.modifiers,
                    key: None,
                    is_key_down: false,
                    changed_modifier: Some(changed),
                });
            }
        }

        events
    }
}

pub fn down_set(vks: &[u16]) -> HashSet<u16> {
    vks.iter().copied().collect()
}

/// Sample currently held watched keys. High bit of `GetAsyncKeyState` means down.
#[cfg(target_os = "windows")]
pub fn sample_held_vks() -> HashSet<u16> {
    #[link(name = "user32")]
    extern "system" {
        fn GetAsyncKeyState(vkey: i32) -> i16;
    }

    WATCHED_VKS
        .iter()
        .copied()
        .filter(|&vk| unsafe { GetAsyncKeyState(vk as i32) } < 0)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use handy_keys::Hotkey;

    fn handy(event: &KeyEvent) -> String {
        event
            .as_hotkey()
            .map(|hotkey| hotkey.to_handy_string())
            .unwrap_or_default()
    }

    #[test]
    fn remapping_keys_are_watched_and_round_trip() {
        for &vk in WATCHED_VKS {
            assert!(map_vk(vk).is_some(), "{vk:#x} is watched but unmapped");
        }
        for (vk, key) in [
            (0x03, Key::Pause),
            (0x13, Key::Pause),
            (0x14, Key::CapsLock),
            (0x2C, Key::PrintScreen),
            (0x5D, Key::ContextMenu),
            (0x90, Key::NumLock),
            (0x91, Key::ScrollLock),
            (0xB0, Key::NextTrack),
            (0xB1, Key::PrevTrack),
            (0xB2, Key::Stop),
            (0xB3, Key::PlayPause),
            (0x04, Key::MouseMiddle),
            (0x05, Key::MouseX1),
            (0x06, Key::MouseX2),
        ] {
            assert!(WATCHED_VKS.contains(&vk));
            let mut poller = RecordingPoller::new();
            poller.begin_recording([]);
            let events = poller.apply_sample(&down_set(&[vk]));
            assert_eq!(events[0].key, Some(key));
            let parsed: Hotkey = handy(&events[0]).parse().expect("round trip");
            assert_eq!(parsed.key, Some(key));
        }
    }

    #[test]
    fn maps_side_specific_modifiers_and_function_keys() {
        assert_eq!(
            map_vk(VK_LWIN),
            Some(MappedVk::Modifier(Modifiers::CMD_LEFT))
        );
        assert_eq!(
            map_vk(VK_LMENU),
            Some(MappedVk::Modifier(Modifiers::OPT_LEFT))
        );
        assert_eq!(map_vk(VK_F6), Some(MappedVk::Key(Key::F6)));
        assert_eq!(map_vk(VK_F7), Some(MappedVk::Key(Key::F7)));
        assert_eq!(map_vk(VK_ESCAPE), Some(MappedVk::Key(Key::Escape)));
        assert_eq!(map_vk(0x10), None);
        assert_eq!(map_vk(0x11), None);
        assert_eq!(map_vk(0x12), None);
    }

    #[test]
    fn left_win_left_alt_sequence_keeps_full_combo() {
        let mut poller = RecordingPoller::new();
        poller.begin_recording([]);

        let win_down = poller.apply_sample(&down_set(&[VK_LWIN]));
        assert_eq!(win_down.len(), 1);
        assert!(win_down[0].is_key_down);
        assert!(win_down[0].key.is_none());
        assert_eq!(handy(&win_down[0]), "super_left");

        let alt_down = poller.apply_sample(&down_set(&[VK_LWIN, VK_LMENU]));
        assert_eq!(alt_down.len(), 1);
        assert_eq!(handy(&alt_down[0]), "alt_left+super_left");
        alt_down[0]
            .as_hotkey()
            .unwrap()
            .to_handy_string()
            .parse::<Hotkey>()
            .expect("alt_left+super_left parses");

        let alt_up = poller.apply_sample(&down_set(&[VK_LWIN]));
        assert_eq!(alt_up.len(), 1);
        assert!(!alt_up[0].is_key_down);
        assert!(alt_up[0].key.is_none());
        assert!(
            alt_up[0].modifiers.intersects(Modifiers::CMD),
            "Left Win still held so modifiers must stay non-empty"
        );
        assert_eq!(handy(&alt_up[0]), "super_left");

        let win_up = poller.apply_sample(&down_set(&[]));
        assert_eq!(win_up.len(), 1);
        assert!(!win_up[0].is_key_down);
        assert!(win_up[0].modifiers.is_empty());
    }

    #[test]
    fn single_function_keys_emit_f6_and_f7() {
        let mut poller = RecordingPoller::new();
        poller.begin_recording([]);

        let f7_down = poller.apply_sample(&down_set(&[VK_F7]));
        assert_eq!(handy(&f7_down[0]), "f7");
        let f7_up = poller.apply_sample(&down_set(&[]));
        assert!(!f7_up[0].is_key_down);
        assert_eq!(f7_up[0].key, Some(Key::F7));

        let f6_down = poller.apply_sample(&down_set(&[VK_F6]));
        assert_eq!(handy(&f6_down[0]), "f6");
        let f6_up = poller.apply_sample(&down_set(&[]));
        assert_eq!(f6_up[0].key, Some(Key::F6));
    }

    #[test]
    fn ctrl_shift_f9_emits_parseable_hotkey() {
        let mut poller = RecordingPoller::new();
        poller.begin_recording([]);

        poller.apply_sample(&down_set(&[VK_LCONTROL]));
        poller.apply_sample(&down_set(&[VK_LCONTROL, VK_LSHIFT]));
        let f9_down = poller.apply_sample(&down_set(&[VK_LCONTROL, VK_LSHIFT, VK_F9]));
        assert_eq!(f9_down.len(), 1);
        assert_eq!(f9_down[0].key, Some(Key::F9));
        let hotkey = handy(&f9_down[0]);
        assert!(hotkey.ends_with("f9"), "{hotkey}");
        let parsed: Hotkey = hotkey.parse().expect("ctrl+shift+f9 parses");
        assert_eq!(parsed.key, Some(Key::F9));
        assert!(parsed.modifiers.intersects(Modifiers::CTRL));
        assert!(parsed.modifiers.intersects(Modifiers::SHIFT));
    }

    #[test]
    fn keys_held_when_recording_starts_are_ignored_until_release() {
        let mut poller = RecordingPoller::new();
        poller.begin_recording([VK_LWIN, VK_F7]);

        let still_held = poller.apply_sample(&down_set(&[VK_LWIN, VK_F7]));
        assert!(still_held.is_empty());

        let released = poller.apply_sample(&down_set(&[]));
        assert!(released.is_empty());

        let f7_down = poller.apply_sample(&down_set(&[VK_F7]));
        assert_eq!(f7_down.len(), 1);
        assert_eq!(handy(&f7_down[0]), "f7");
    }
}
