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
