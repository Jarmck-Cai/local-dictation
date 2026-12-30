//! Narrow, ephemeral F13–F24 state. No text, timestamps of typed keys or I/O.
use std::fmt;

pub(crate) const FIRST_HIGH: u16 = 0x7c;
pub(crate) const LAST_HIGH: u16 = 0x87;
const MAX_DEVICES: usize = 32;

pub(crate) fn high_index(vk: u16) -> Option<u8> {
    (FIRST_HIGH..=LAST_HIGH)
        .contains(&vk)
        .then(|| (vk - FIRST_HIGH) as u8)
}

pub(crate) fn configured_mask<'a>(bindings: impl IntoIterator<Item = &'a str>) -> u16 {
    let mut mask = 0;
    for binding in bindings {
        for token in binding.split('+').map(str::trim) {
            if let Some(number) = token.get(1..).filter(|_| token.starts_with(['f', 'F'])) {
                if let Ok(number @ 13..=24) = number.parse::<u16>() {
                    mask |= 1 << (number - 13);
                }
            }
        }
    }
    mask
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    Ready,
    Held,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyboardBlock {
    AsyncKey(i32),
    BoundFunctionKeys(u16),
    ObservedFunctionKeys(u16),
    SnapshotExpired,
    ObserverStopped,
    ObservationChanged { pressed: u16, released: u16 },
    FunctionKeysChanged { pressed: u16, released: u16 },
}

pub(crate) fn sampled_hold(ordinary: Option<i32>, bound_high: u16) -> Option<KeyboardBlock> {
    ordinary
        .map(KeyboardBlock::AsyncKey)
        .or((bound_high != 0).then_some(KeyboardBlock::BoundFunctionKeys(bound_high)))
}

/// Ordinary VKs that can still change a paste chord or belong to a real
/// keyboard. Reserved, unnamed, IME-synthetic and mouse codes stay out so a
/// stuck `VK_NONAME` cannot report `keys_held`. F13–F24 are handled separately.
pub(crate) fn is_watched_ordinary_vk(vk: u16) -> bool {
    matches!(
        vk,
        0x08 | 0x09 | 0x0C | 0x0D // Backspace, Tab, Clear, Enter
            | 0x10 | 0x11 | 0x12 // Shift, Ctrl, Alt
            | 0x13 | 0x14 // Pause, CapsLock
            | 0x15 | 0x19 | 0x1C | 0x1D // physical JP/KR IME keys
            | 0x1B | 0x20 // Esc, Space
            | 0x21..=0x28 // navigation
            | 0x2C | 0x2D | 0x2E // PrintScreen, Insert, Delete
            | 0x30..=0x39 // 0-9
            | 0x41..=0x5A // A-Z
            | 0x5B | 0x5C | 0x5D // Win, Apps
            | 0x60..=0x6F // numpad
            | 0x70..=0x7B // F1-F12
            | 0x90 | 0x91 // NumLock, ScrollLock
            | 0xA0..=0xA5 // left/right modifiers
            | 0xA6..=0xB7 // browser, media, launch
            | 0xBA..=0xC0 // OEM punctuation
            | 0xDB..=0xDF
            | 0xE2
    )
}

impl fmt::Display for KeyboardBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::AsyncKey(key) => {
                write!(f, "reason=async_key_down key=")?;
                match key {
                    0x08 => f.write_str("Backspace")?,
                    0x09 => f.write_str("Tab")?,
                    0x0d => f.write_str("Enter")?,
                    0x10 => f.write_str("Shift")?,
                    0x11 => f.write_str("Ctrl")?,
                    0x12 => f.write_str("Alt")?,
                    0x1b => f.write_str("Esc")?,
                    0x20 => f.write_str("Space")?,
                    0x21 => f.write_str("PageUp")?,
                    0x22 => f.write_str("PageDown")?,
                    0x23 => f.write_str("End")?,
                    0x24 => f.write_str("Home")?,
                    0x25 => f.write_str("LeftArrow")?,
                    0x26 => f.write_str("UpArrow")?,
                    0x27 => f.write_str("RightArrow")?,
                    0x28 => f.write_str("DownArrow")?,
                    0x2d => f.write_str("Insert")?,
                    0x2e => f.write_str("Delete")?,
                    0x30..=0x39 | 0x41..=0x5a => write!(f, "{}", char::from(key as u8))?,
                    0x5b => f.write_str("LeftWin")?,
                    0x5c => f.write_str("RightWin")?,
                    0x60..=0x69 => write!(f, "Numpad{}", key - 0x60)?,
                    0x70..=0x87 => write!(f, "F{}", key - 0x70 + 1)?,
                    0xa0 => f.write_str("LeftShift")?,
                    0xa1 => f.write_str("RightShift")?,
                    0xa2 => f.write_str("LeftCtrl")?,
                    0xa3 => f.write_str("RightCtrl")?,
                    0xa4 => f.write_str("LeftAlt")?,
                    0xa5 => f.write_str("RightAlt")?,
                    _ => f.write_str("Other")?,
                }
                write!(f, " vk=0x{key:02X}")
            }
            Self::BoundFunctionKeys(mask) => {
                write!(
                    f,
                    "reason=bound_function_key_down keys={}",
                    FunctionKeys(mask)
                )
            }
            Self::ObservedFunctionKeys(mask) => {
                write!(
                    f,
                    "reason=raw_function_key_down keys={}",
                    FunctionKeys(mask)
                )
            }
            Self::SnapshotExpired => f.write_str("reason=snapshot_expired"),
            Self::ObserverStopped => f.write_str("reason=observer_stopped"),
            Self::ObservationChanged { pressed, released } => write!(
                f,
                "reason=keyboard_observation_changed pressed={} released={}",
                FunctionKeys(pressed),
                FunctionKeys(released)
            ),
            Self::FunctionKeysChanged { pressed, released } => write!(
                f,
                "reason=function_key_state_changed pressed={} released={}",
                FunctionKeys(pressed),
                FunctionKeys(released)
            ),
        }
    }
}

struct FunctionKeys(u16);

impl fmt::Display for FunctionKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0 == 0 {
            return f.write_str("none");
        }
        for (index, offset) in (0..12)
            .filter(|offset| self.0 & (1 << offset) != 0)
            .enumerate()
        {
            if index != 0 {
                f.write_str(",")?;
            }
            write!(f, "F{}", 13 + offset)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PrepareError {
    Held(KeyboardBlock),
    Unavailable,
}

impl PrepareError {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Held(_) => "keys_held",
            Self::Unavailable => "keyboard_unavailable",
        }
    }
}

pub(crate) struct State {
    devices: Vec<(usize, u16)>,
    available: bool,
}

impl State {
    pub(crate) fn new() -> Self {
        Self {
            devices: Vec::new(),
            available: true,
        }
    }
    pub(crate) fn fail(&mut self) {
        self.available = false;
    }
    pub(crate) fn remove_device(&mut self, device: usize) {
        self.devices.retain(|(id, _)| *id != device);
    }
    pub(crate) fn observed_function_keys(&self) -> u16 {
        self.devices.iter().fold(0, |mask, (_, held)| mask | held)
    }
    /// Keep only observed extended-key holds, tracked per device.
    pub(crate) fn raw(&mut self, device: usize, high_key: Option<u8>, down: bool) {
        let Some(key @ 0..=11) = high_key else { return };
        if device == 0 {
            self.fail();
            return;
        }
        let bit = 1 << key;
        if down {
            if let Some((_, held)) = self.devices.iter_mut().find(|(id, _)| *id == device) {
                *held |= bit; // Repeated make events are idempotent.
            } else if self.devices.len() >= MAX_DEVICES || self.devices.try_reserve(1).is_err() {
                self.fail();
            } else {
                self.devices.push((device, bit));
            }
        } else {
            if let Some((_, held)) = self.devices.iter_mut().find(|(id, _)| *id == device) {
                *held &= !bit;
            }
            self.devices.retain(|(_, held)| *held != 0);
        }
    }
    /// Called only after an explicit raw/device message drain barrier.
    pub(crate) fn query(&self, ordinary: bool, high: u16, bound: u16) -> Decision {
        if !self.available {
            Decision::Unknown
        } else if ordinary || !self.devices.is_empty() || high & bound != 0 {
            Decision::Held
        } else {
            // An unbound F13–F24 async bit alone does not modify the paste chord.
            Decision::Ready
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first_watched_down(pressed: &[u16]) -> Option<i32> {
        pressed
            .iter()
            .copied()
            .find(|&vk| is_watched_ordinary_vk(vk))
            .map(i32::from)
    }

    fn blocks_paste(pressed: &[u16], high: u16, bound: u16) -> bool {
        let ordinary = first_watched_down(pressed);
        sampled_hold(ordinary, high & bound).is_some()
            || State::new().query(ordinary.is_some(), high, bound) == Decision::Held
    }

    #[test]
    fn reserved_unnamed_and_ime_synthetic_keys_are_not_watched() {
        let ignored = (0x00..=0x07)
            .chain(0x0E..=0x0F)
            .chain(0x3A..=0x40)
            .chain(0x88..=0x8F)
            .chain(0x92..=0x9F)
            .chain(0xB8..=0xB9)
            .chain(0xC1..=0xDA)
            .chain(0xE0..=0xE1)
            .chain(0xE3..=0xE4)
            .chain(std::iter::once(0xE5))
            .chain(0xE6..=0xE7)
            .chain(std::iter::once(0xE8))
            .chain(0xE9..=0xF5)
            .chain(0xF6..=0xFF);
        for vk in ignored {
            assert!(
                !is_watched_ordinary_vk(vk),
                "reserved or synthetic vk=0x{vk:02X} must stay off the ordinary whitelist"
            );
        }
    }

    #[test]
    fn noname_and_other_reserved_holds_do_not_report_keys_held() {
        for pressed in [
            &[0xFC][..],
            &[0xE5][..],
            &[0xE7][..],
            &[0xE8][..],
            &[0xFF][..],
            &[0x01, 0x02, 0xFC][..],
            &[0x0E, 0x3A, 0x88, 0x92, 0xB8, 0xC1, 0xE0, 0xF6, 0xFE][..],
        ] {
            assert_eq!(first_watched_down(pressed), None);
            assert!(!blocks_paste(pressed, 0, 0));
        }
        assert_eq!(sampled_hold(first_watched_down(&[0xFC]), 0), None);
        assert_eq!(
            State::new().query(first_watched_down(&[0xFC]).is_some(), 0, 0),
            Decision::Ready
        );
    }

    #[test]
    fn modifiers_still_block_paste() {
        for vk in [
            0x10, 0x11, 0x12, 0x5B, 0x5C, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5,
        ] {
            assert!(is_watched_ordinary_vk(vk), "modifier vk=0x{vk:02X}");
            assert_eq!(first_watched_down(&[vk]), Some(i32::from(vk)));
            assert!(blocks_paste(&[vk], 0, 0));
            assert_eq!(
                sampled_hold(Some(i32::from(vk)), 0),
                Some(KeyboardBlock::AsyncKey(i32::from(vk)))
            );
            assert_eq!(
                PrepareError::Held(KeyboardBlock::AsyncKey(i32::from(vk))).code(),
                "keys_held"
            );
        }
    }

    #[test]
    fn physical_typing_navigation_and_oem_keys_still_block_paste() {
        let watched = [
            0x08, 0x09, 0x0D, 0x1B, 0x20, 0x21, 0x28, 0x2D, 0x2E, 0x30, 0x39, 0x41, 0x5A, 0x60,
            0x6F, 0x70, 0x7B, 0xBA, 0xC0, 0xDB, 0xDF, 0xE2,
        ];
        for vk in watched {
            assert!(is_watched_ordinary_vk(vk), "physical vk=0x{vk:02X}");
            assert!(
                blocks_paste(&[vk], 0, 0),
                "physical vk=0x{vk:02X} must wait"
            );
        }
        for vk in 0x21..=0x28 {
            assert!(is_watched_ordinary_vk(vk));
        }
        for vk in 0xBA..=0xC0 {
            assert!(is_watched_ordinary_vk(vk));
        }
        for vk in 0xDB..=0xDF {
            assert!(is_watched_ordinary_vk(vk));
        }
    }

    #[test]
    fn bindable_lock_and_printscreen_keys_still_block_when_held() {
        for vk in [0x14, 0x2C, 0x90, 0x91] {
            assert!(is_watched_ordinary_vk(vk), "bindable vk=0x{vk:02X}");
            assert!(blocks_paste(&[vk], 0, 0));
        }
    }

    #[test]
    fn unbound_f13_to_f24_are_not_ordinary_keys_and_do_not_block() {
        for vk in FIRST_HIGH..=LAST_HIGH {
            assert!(
                !is_watched_ordinary_vk(vk),
                "F{} stays off ordinary scan",
                vk - 0x70 + 1
            );
            assert_eq!(first_watched_down(&[vk]), None);
        }
        let state = State::new();
        for key in 0..12 {
            assert_eq!(state.query(false, 1 << key, 0), Decision::Ready);
            assert_eq!(sampled_hold(None, 0), None);
        }
        assert!(!blocks_paste(&[], 1 << 9, 0));
    }

    #[test]
    fn bound_f13_to_f24_still_block_even_though_ordinary_scan_skips_them() {
        for (offset, vk) in (FIRST_HIGH..=LAST_HIGH).enumerate() {
            let bit = 1 << offset;
            assert!(!is_watched_ordinary_vk(vk));
            assert_eq!(
                sampled_hold(None, bit),
                Some(KeyboardBlock::BoundFunctionKeys(bit))
            );
            assert_eq!(State::new().query(false, bit, bit), Decision::Held);
            assert!(blocks_paste(&[], bit, bit));
            assert_eq!(
                PrepareError::Held(KeyboardBlock::BoundFunctionKeys(bit)).code(),
                "keys_held"
            );
        }
        assert_eq!(
            configured_mask(["alt_left+F22", "ctrl+f13", "F24"]),
            (1 << 9) | 1 | (1 << 11)
        );
    }
}
