//! Descritor de relatórios e estados serializáveis de teclado, mídia e mouse.

/// Identificadores usados no descritor e no *Report Reference* (0x2908).
pub const ID_KEYBOARD: u8 = 1;
pub const ID_MOUSE: u8 = 2;
pub const ID_CONSUMER: u8 = 3;

/// Teclas comuns simultâneas no relatório, além dos 8 modificadores.
pub const KEY_SLOTS: usize = 12;

pub const KEYBOARD_LEN: usize = 1 + KEY_SLOTS;
pub const MOUSE_LEN: usize = 7;
pub const CONSUMER_LEN: usize = 4;

/// Dispositivo composto: teclado, mouse e teclas de mídia.
///
/// Todos os relatórios cabem em uma notificação com o MTU mínimo do BLE (20 bytes).
#[rustfmt::skip]
pub const REPORT_MAP: &[u8] = &[
    // --- Teclado -----------------------------------------------------------
    0x05, 0x01,             // Usage Page (Generic Desktop)
    0x09, 0x06,             // Usage (Keyboard)
    0xa1, 0x01,             // Collection (Application)
    0x85, ID_KEYBOARD,      //   Report ID
    0x05, 0x07,             //   Usage Page (Keyboard)
    0x19, 0xe0, 0x29, 0xe7, //   Usage Min/Max (modificadores)
    0x15, 0x00, 0x25, 0x01, //   Logical 0..1
    0x75, 0x01, 0x95, 0x08, //   8 campos de 1 bit
    0x81, 0x02,             //   Input (Data, Variable, Absolute)
    0x19, 0x00, 0x29, 0xdd, //   Usage Min/Max
    0x15, 0x00,             //   Logical Min 0
    0x26, 0xdd, 0x00,       //   Logical Max 0xDD
    0x75, 0x08,             //   8 bits
    0x95, KEY_SLOTS as u8,  //   por tecla simultânea
    0x81, 0x00,             //   Input (Data, Array)
    0x05, 0x08,             //   Usage Page (LEDs)
    0x19, 0x01, 0x29, 0x05, //   Num, Caps, Scroll, Compose, Kana
    0x15, 0x00, 0x25, 0x01,
    0x75, 0x01, 0x95, 0x05,
    0x91, 0x02,             //   Output (Data, Variable, Absolute)
    0x75, 0x03, 0x95, 0x01,
    0x91, 0x01,             //   Output (Constant)
    0xc0,
    // --- Mouse -------------------------------------------------------------
    0x05, 0x01,             // Usage Page (Generic Desktop)
    0x09, 0x02,             // Usage (Mouse)
    0xa1, 0x01,             // Collection (Application)
    0x85, ID_MOUSE,         //   Report ID
    0x09, 0x01,             //   Usage (Pointer)
    0xa1, 0x00,             //   Collection (Physical)
    0x05, 0x09,             //     Usage Page (Button)
    0x19, 0x01, 0x29, 0x08, //     8 botões
    0x15, 0x00, 0x25, 0x01,
    0x75, 0x01, 0x95, 0x08,
    0x81, 0x02,             //     Input (Data, Variable, Absolute)
    0x05, 0x01,             //     Usage Page (Generic Desktop)
    0x09, 0x30, 0x09, 0x31, //     X, Y
    0x16, 0x01, 0x80,       //     Logical Min -32767
    0x26, 0xff, 0x7f,       //     Logical Max 32767
    0x75, 0x10, 0x95, 0x02, //     2 campos de 16 bits
    0x81, 0x06,             //     Input (Data, Variable, Relative)
    0x09, 0x38,             //     Usage (Wheel)
    0x15, 0x81, 0x25, 0x7f, //     -127..127
    0x75, 0x08, 0x95, 0x01,
    0x81, 0x06,
    0x05, 0x0c,             //     Usage Page (Consumer)
    0x0a, 0x38, 0x02,       //     Usage (AC Pan): rolagem horizontal
    0x81, 0x06,
    0xc0,
    0xc0,
    // --- Teclas de mídia ---------------------------------------------------
    0x05, 0x0c,             // Usage Page (Consumer)
    0x09, 0x01,             // Usage (Consumer Control)
    0xa1, 0x01,             // Collection (Application)
    0x85, ID_CONSUMER,      //   Report ID
    0x19, 0x00,             //   Usage Min 0
    0x2a, 0xff, 0x03,       //   Usage Max 0x3FF
    0x15, 0x00,
    0x26, 0xff, 0x03,       //   Logical Max 0x3FF
    0x75, 0x10, 0x95, 0x02, //   2 campos de 16 bits
    0x81, 0x00,             //   Input (Data, Array)
    0xc0,
];

/// Teclas pressionadas do ponto de vista do tablet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyboardState {
    modifiers: u8,
    /// Usos pressionados em ordem de chegada; os primeiros `KEY_SLOTS` vão no
    /// relatório e os demais entram assim que houver espaço.
    held: [u8; 32],
    len: usize,
}

impl KeyboardState {
    /// Atualiza um modificador; devolve se o estado mudou.
    pub fn set_modifier(&mut self, bit: u8, pressed: bool) -> bool {
        let before = self.modifiers;
        if pressed {
            self.modifiers |= 1 << bit;
        } else {
            self.modifiers &= !(1 << bit);
        }
        self.modifiers != before
    }

    /// Atualiza uma tecla comum; devolve se o estado mudou.
    pub fn set_key(&mut self, usage: u8, pressed: bool) -> bool {
        let position = self.held[..self.len].iter().position(|&u| u == usage);
        match (position, pressed) {
            (None, true) if self.len < self.held.len() => {
                self.held[self.len] = usage;
                self.len += 1;
                true
            }
            (Some(at), false) => {
                self.held.copy_within(at + 1..self.len, at);
                self.len -= 1;
                self.held[self.len] = 0;
                true
            }
            _ => false,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.modifiers == 0 && self.len == 0
    }

    pub fn encode(&self) -> [u8; KEYBOARD_LEN] {
        let mut out = [0; KEYBOARD_LEN];
        out[0] = self.modifiers;
        let n = self.len.min(KEY_SLOTS);
        out[1..=n].copy_from_slice(&self.held[..n]);
        out
    }
}

/// Teclas de mídia pressionadas (até duas simultâneas).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConsumerState {
    slots: [u16; 2],
}

impl ConsumerState {
    pub fn set(&mut self, usage: u16, pressed: bool) -> bool {
        let position = self.slots.iter().position(|&u| u == usage);
        match (position, pressed) {
            (None, true) => match self.slots.iter_mut().find(|u| **u == 0) {
                Some(slot) => {
                    *slot = usage;
                    true
                }
                None => false,
            },
            (Some(at), false) => {
                self.slots[at] = 0;
                true
            }
            _ => false,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.slots == [0; 2]
    }

    pub fn encode(&self) -> [u8; CONSUMER_LEN] {
        let (a, b) = (self.slots[0].to_le_bytes(), self.slots[1].to_le_bytes());
        [a[0], a[1], b[0], b[1]]
    }
}

/// Relatório de mouse ainda não serializado. Os deslocamentos são `i32` para que
/// movimentos agrupados nunca transbordem; [`MouseReport::take_chunk`] os divide.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MouseReport {
    pub buttons: u8,
    pub dx: i32,
    pub dy: i32,
    pub wheel: i32,
    pub pan: i32,
}

impl MouseReport {
    pub fn has_motion(&self) -> bool {
        self.dx != 0 || self.dy != 0 || self.wheel != 0 || self.pan != 0
    }

    /// Serializa o máximo que cabe em um relatório e mantém o excedente em `self`.
    pub fn take_chunk(&mut self) -> [u8; MOUSE_LEN] {
        let take = |value: &mut i32, limit: i32| {
            let part = (*value).clamp(-limit, limit);
            *value -= part;
            part
        };
        let dx = (take(&mut self.dx, 32767) as i16).to_le_bytes();
        let dy = (take(&mut self.dy, 32767) as i16).to_le_bytes();
        let wheel = take(&mut self.wheel, 127) as i8 as u8;
        let pan = take(&mut self.pan, 127) as i8 as u8;
        [self.buttons, dx[0], dx[1], dy[0], dy[1], wheel, pan]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Interpreta o descritor e soma os bits de cada relatório de entrada.
    fn input_bits(id: u8) -> usize {
        let (mut size, mut count, mut current, mut bits, mut i) = (0, 0, 0, 0, 0);
        while i < REPORT_MAP.len() {
            let prefix = REPORT_MAP[i];
            let len = [0, 1, 2, 4][(prefix & 3) as usize];
            let value = REPORT_MAP[i + 1..i + 1 + len]
                .iter()
                .rev()
                .fold(0usize, |acc, &b| (acc << 8) | b as usize);
            match prefix & 0xfc {
                0x74 => size = value,
                0x94 => count = value,
                0x84 => current = value as u8,
                0x80 if current == id => bits += size * count,
                _ => {}
            }
            i += 1 + len;
        }
        assert_eq!(i, REPORT_MAP.len(), "descritor truncado");
        bits
    }

    #[test]
    fn descriptor_matches_serialized_sizes() {
        assert_eq!(input_bits(ID_KEYBOARD), KEYBOARD_LEN * 8);
        assert_eq!(input_bits(ID_MOUSE), MOUSE_LEN * 8);
        assert_eq!(input_bits(ID_CONSUMER), CONSUMER_LEN * 8);
        for len in [KEYBOARD_LEN, MOUSE_LEN, CONSUMER_LEN] {
            assert!(len <= 20, "precisa caber no MTU mínimo do BLE");
        }
    }

    #[test]
    fn descriptor_collections_are_balanced() {
        let (mut depth, mut i) = (0i32, 0);
        while i < REPORT_MAP.len() {
            match REPORT_MAP[i] & 0xfc {
                0xa0 => depth += 1,
                0xc0 => depth -= 1,
                _ => {}
            }
            i += 1 + [0, 1, 2, 4][(REPORT_MAP[i] & 3) as usize];
        }
        assert_eq!(depth, 0);
    }

    #[test]
    fn modifiers_and_combination() {
        let mut kb = KeyboardState::default();
        assert!(kb.set_modifier(0, true)); // Ctrl
        assert!(kb.set_modifier(1, true)); // Shift
        assert!(!kb.set_modifier(1, true)); // repetição não gera relatório
        assert!(kb.set_key(0x04, true)); // A
        let report = kb.encode();
        assert_eq!(report[..3], [0b11, 0x04, 0]);
        assert!(kb.set_key(0x04, false));
        assert!(kb.set_modifier(0, false));
        assert!(kb.set_modifier(1, false));
        assert!(kb.is_empty());
        assert_eq!(kb.encode(), [0; KEYBOARD_LEN]);
    }

    #[test]
    fn keys_beyond_the_report_enter_when_a_slot_frees() {
        let mut kb = KeyboardState::default();
        for usage in 0x04..0x04 + KEY_SLOTS as u8 + 1 {
            assert!(kb.set_key(usage, true));
        }
        let last = 0x04 + KEY_SLOTS as u8;
        assert!(!kb.encode()[1..].contains(&last));
        kb.set_key(0x04, false);
        assert!(kb.encode()[1..].contains(&last));
        assert!(!kb.encode()[1..].contains(&0x04));
    }

    #[test]
    fn release_of_unknown_key_changes_nothing() {
        let mut kb = KeyboardState::default();
        assert!(!kb.set_key(0x05, false));
        assert!(!ConsumerState::default().set(0xe9, false));
    }

    #[test]
    fn consumer_encodes_little_endian() {
        let mut c = ConsumerState::default();
        assert!(c.set(0x223, true));
        assert!(c.set(0xe9, true));
        assert!(!c.set(0xea, true)); // sem terceiro espaço
        assert_eq!(c.encode(), [0x23, 0x02, 0xe9, 0x00]);
        assert!(c.set(0x223, false));
        assert_eq!(c.encode(), [0, 0, 0xe9, 0]);
        assert!(!c.is_empty());
    }

    #[test]
    fn mouse_overflow_is_preserved_across_reports() {
        let mut m = MouseReport { buttons: 1, dx: 70_000, dy: -40_000, wheel: 300, pan: -128 };
        let (mut dx, mut dy, mut wheel, mut pan, mut reports) = (0, 0, 0, 0, 0);
        while m.has_motion() {
            let r = m.take_chunk();
            assert_eq!(r[0], 1);
            dx += i16::from_le_bytes([r[1], r[2]]) as i32;
            dy += i16::from_le_bytes([r[3], r[4]]) as i32;
            wheel += r[5] as i8 as i32;
            pan += r[6] as i8 as i32;
            reports += 1;
        }
        assert_eq!((dx, dy, wheel, pan), (70_000, -40_000, 300, -128));
        assert_eq!(reports, 3);
    }
}
