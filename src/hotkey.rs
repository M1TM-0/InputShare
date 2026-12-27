//! Atalhos globais: leitura, escrita e reconhecimento.

use std::{fmt, str::FromStr};

use evdev::KeyCode;
use serde::{Deserialize, Serialize};

const CTRL: u8 = 1;
const ALT: u8 = 2;
const SHIFT: u8 = 4;
const SUPER: u8 = 8;

const MODIFIER_NAMES: [(&str, u8); 4] =
    [("ctrl", CTRL), ("alt", ALT), ("shift", SHIFT), ("super", SUPER)];

/// Grupo de modificador de um código evdev (esquerda e direita são equivalentes).
fn modifier_of(code: u16) -> Option<u8> {
    Some(match code {
        29 | 97 => CTRL,
        56 | 100 => ALT,
        42 | 54 => SHIFT,
        125 | 126 => SUPER,
        _ => return None,
    })
}

/// Combinação como `ctrl+alt+space`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Chord {
    modifiers: u8,
    key: u16,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ChordError {
    #[error("tecla desconhecida no atalho: “{0}”")]
    UnknownKey(String),
    #[error("o atalho precisa terminar com uma tecla que não seja modificador")]
    MissingKey,
    #[error("“{0}” sozinha atrapalharia a digitação; combine com Ctrl, Alt ou Super")]
    NeedsModifier(String),
}

impl Chord {
    /// A partir de códigos evdev capturados (usado pela interface gráfica).
    pub fn from_codes(modifier_codes: &[u16], key: u16) -> Result<Self, ChordError> {
        let modifiers = modifier_codes.iter().filter_map(|&c| modifier_of(c)).fold(0, |a, b| a | b);
        Self { modifiers, key }.validated()
    }

    fn validated(self) -> Result<Self, ChordError> {
        if modifier_of(self.key).is_some() || self.key == 0 {
            return Err(ChordError::MissingKey);
        }
        // Teclas que não digitam nada podem ser usadas sozinhas:
        // F1-F12, ScrollLock, Pause e F13-F24.
        let standalone = matches!(self.key, 59..=68 | 87 | 88 | 70 | 119 | 183..=194);
        if self.modifiers & (CTRL | ALT | SUPER) == 0 && !standalone {
            return Err(ChordError::NeedsModifier(key_name(self.key)));
        }
        Ok(self)
    }

    pub fn key(&self) -> u16 {
        self.key
    }

    /// `true` quando `code` completa a combinação com as teclas já pressionadas.
    pub fn matches(&self, code: u16, held: &KeySet) -> bool {
        code == self.key && held.modifiers() == self.modifiers
    }
}

fn key_name(code: u16) -> String {
    let name = format!("{:?}", KeyCode::new(code));
    name.strip_prefix("KEY_").unwrap_or(&name).to_ascii_lowercase()
}

impl FromStr for Chord {
    type Err = ChordError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut modifiers = 0;
        let mut key = 0;
        for part in text.split('+').map(|p| p.trim().to_ascii_lowercase()) {
            if let Some((_, bit)) = MODIFIER_NAMES.iter().find(|(name, _)| *name == part) {
                modifiers |= bit;
                continue;
            }
            if key != 0 {
                return Err(ChordError::UnknownKey(text.to_owned()));
            }
            key = KeyCode::from_str(&format!("KEY_{}", part.to_ascii_uppercase()))
                .map_err(|_| ChordError::UnknownKey(part))?
                .code();
        }
        Self { modifiers, key }.validated()
    }
}

impl TryFrom<String> for Chord {
    type Error = ChordError;
    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<Chord> for String {
    fn from(chord: Chord) -> Self {
        chord.to_string()
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (name, bit) in MODIFIER_NAMES {
            if self.modifiers & bit != 0 {
                write!(f, "{name}+")?;
            }
        }
        f.write_str(&key_name(self.key))
    }
}

/// Conjunto de códigos pressionados, sem alocação.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeySet {
    bits: [u64; 12],
}

impl KeySet {
    pub fn set(&mut self, code: u16, pressed: bool) {
        let (word, bit) = (code as usize / 64, code % 64);
        if let Some(w) = self.bits.get_mut(word) {
            if pressed {
                *w |= 1 << bit;
            } else {
                *w &= !(1 << bit);
            }
        }
    }

    pub fn contains(&self, code: u16) -> bool {
        self.bits.get(code as usize / 64).is_some_and(|w| w & (1 << (code % 64)) != 0)
    }

    pub fn is_empty(&self) -> bool {
        self.bits.iter().all(|&w| w == 0)
    }

    pub fn iter(&self) -> impl Iterator<Item = u16> + '_ {
        (0..self.bits.len() as u16 * 64).filter(|&c| self.contains(c))
    }

    fn modifiers(&self) -> u8 {
        [29, 97, 56, 100, 42, 54, 125, 126]
            .into_iter()
            .filter(|&c| self.contains(c))
            .filter_map(modifier_of)
            .fold(0, |a, b| a | b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_formats() {
        for text in ["ctrl+alt+space", "super+f9", "pause", "ctrl+alt+shift+backspace"] {
            assert_eq!(text.parse::<Chord>().unwrap().to_string(), text);
        }
        assert_eq!(" Alt + CTRL + Space ".parse::<Chord>().unwrap().to_string(), "ctrl+alt+space");
    }

    #[test]
    fn rejects_dangerous_or_invalid_chords() {
        assert!(matches!("a".parse::<Chord>(), Err(ChordError::NeedsModifier(_))));
        assert!(matches!("shift+a".parse::<Chord>(), Err(ChordError::NeedsModifier(_))));
        assert_eq!("ctrl+alt".parse::<Chord>(), Err(ChordError::MissingKey));
        assert!(matches!("ctrl+banana".parse::<Chord>(), Err(ChordError::UnknownKey(_))));
        assert!(matches!("ctrl+a+b".parse::<Chord>(), Err(ChordError::UnknownKey(_))));
        assert!("".parse::<Chord>().is_err());
    }

    #[test]
    fn matches_exact_modifiers_on_either_side() {
        let chord: Chord = "ctrl+alt+space".parse().unwrap();
        let mut held = KeySet::default();
        held.set(97, true); // Ctrl direito
        assert!(!chord.matches(57, &held));
        held.set(56, true); // Alt esquerdo
        assert!(chord.matches(57, &held));
        assert!(!chord.matches(28, &held));
        held.set(42, true); // Shift a mais: não é o mesmo atalho
        assert!(!chord.matches(57, &held));
    }

    #[test]
    fn key_set_ignores_out_of_range_codes() {
        let mut set = KeySet::default();
        set.set(u16::MAX, true);
        assert!(set.is_empty());
        set.set(0x110, true);
        assert_eq!(set.iter().collect::<Vec<_>>(), [0x110]);
    }
}
