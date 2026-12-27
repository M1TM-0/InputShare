//! Conversão entre códigos `evdev` do Linux e usos HID.
//!
//! A tabela é a inversa de `hid_keyboard[]` e do trecho *Consumer* de
//! `drivers/hid/hid-input.c`. Como o Android usa esse mesmo driver para
//! interpretar teclados, a ida e a volta produzem exatamente a mesma tecla.

use crate::config::KeyboardLayout;

/// Destino de um código `evdev` dentro dos relatórios HID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Usage {
    /// Página 0x07 (Keyboard/Keypad).
    Key(u8),
    /// Modificador: bit do primeiro byte do relatório de teclado.
    Modifier(u8),
    /// Página 0x0C (Consumer).
    Consumer(u16),
    /// Botão do mouse: bit do primeiro byte do relatório de mouse.
    Button(u8),
}

pub const KEY_RO: u16 = 89;
pub const KEY_KPCOMMA: u16 = 121;
pub const BTN_LEFT: u16 = 0x110;
pub const BTN_TASK: u16 = 0x117;

/// (código evdev, uso HID da página 0x07).
#[rustfmt::skip]
pub const KEYBOARD: &[(u16, u8)] = &[
    // Letras
    (30, 0x04), (48, 0x05), (46, 0x06), (32, 0x07), (18, 0x08), (33, 0x09), (34, 0x0a),
    (35, 0x0b), (23, 0x0c), (36, 0x0d), (37, 0x0e), (38, 0x0f), (50, 0x10), (49, 0x11),
    (24, 0x12), (25, 0x13), (16, 0x14), (19, 0x15), (31, 0x16), (20, 0x17), (22, 0x18),
    (47, 0x19), (17, 0x1a), (45, 0x1b), (21, 0x1c), (44, 0x1d),
    // Números
    (2, 0x1e), (3, 0x1f), (4, 0x20), (5, 0x21), (6, 0x22), (7, 0x23), (8, 0x24), (9, 0x25),
    (10, 0x26), (11, 0x27),
    // Enter, Esc, Backspace, Tab, espaço e pontuação
    (28, 0x28), (1, 0x29), (14, 0x2a), (15, 0x2b), (57, 0x2c), (12, 0x2d), (13, 0x2e),
    (26, 0x2f), (27, 0x30), (43, 0x31), (39, 0x33), (40, 0x34), (41, 0x35), (51, 0x36),
    (52, 0x37), (53, 0x38), (58, 0x39),
    // F1-F12
    (59, 0x3a), (60, 0x3b), (61, 0x3c), (62, 0x3d), (63, 0x3e), (64, 0x3f), (65, 0x40),
    (66, 0x41), (67, 0x42), (68, 0x43), (87, 0x44), (88, 0x45),
    // PrintScreen, ScrollLock, Pause e navegação
    (99, 0x46), (70, 0x47), (119, 0x48), (110, 0x49), (102, 0x4a), (104, 0x4b), (111, 0x4c),
    (107, 0x4d), (109, 0x4e), (106, 0x4f), (105, 0x50), (108, 0x51), (103, 0x52),
    // Teclado numérico
    (69, 0x53), (98, 0x54), (55, 0x55), (74, 0x56), (78, 0x57), (96, 0x58), (79, 0x59),
    (80, 0x5a), (81, 0x5b), (75, 0x5c), (76, 0x5d), (77, 0x5e), (71, 0x5f), (72, 0x60),
    (73, 0x61), (82, 0x62), (83, 0x63),
    // 102ª tecla (ABNT2: "\\ |"), Menu, Power, KP=
    (86, 0x64), (127, 0x65), (116, 0x66), (117, 0x67),
    // F13-F24
    (183, 0x68), (184, 0x69), (185, 0x6a), (186, 0x6b), (187, 0x6c), (188, 0x6d), (189, 0x6e),
    (190, 0x6f), (191, 0x70), (192, 0x71), (193, 0x72), (194, 0x73),
    // Edição (Open, Help, Props, Front, Stop, Again, Undo, Cut, Copy, Paste, Find)
    (134, 0x74), (138, 0x75), (130, 0x76), (132, 0x77), (128, 0x78), (129, 0x79), (131, 0x7a),
    (137, 0x7b), (133, 0x7c), (135, 0x7d), (136, 0x7e),
    // ABNT2: "." do teclado numérico (KPCOMMA) e "/ ?" (RO)
    (KEY_KPCOMMA, 0x85), (KEY_RO, 0x87),
    // Teclas japonesas e coreanas
    (93, 0x88), (124, 0x89), (92, 0x8a), (94, 0x8b), (95, 0x8c), (122, 0x90), (123, 0x91),
    (90, 0x92), (91, 0x93), (85, 0x94),
    // Parênteses do teclado numérico
    (179, 0xb6), (180, 0xb7),
];

/// (código evdev, bit do byte de modificadores).
#[rustfmt::skip]
pub const MODIFIERS: &[(u16, u8)] = &[
    (29, 0), (42, 1), (56, 2), (125, 3), // Ctrl, Shift, Alt e Super esquerdos
    (97, 4), (54, 5), (100, 6), (126, 7), // e direitos (AltGr = Alt direito)
];

/// (código evdev, uso da página Consumer).
#[rustfmt::skip]
pub const CONSUMER: &[(u16, u16)] = &[
    (113, 0x0e2), (114, 0x0ea), (115, 0x0e9), // mudo, volume- e volume+
    (163, 0x0b5), (164, 0x0cd), (165, 0x0b6), (166, 0x0b7), // próxima, play/pause, anterior, parar
    (200, 0x0b0), (207, 0x0b0), (201, 0x0b1), (167, 0x0b2), (208, 0x0b3), (168, 0x0b4),
    (161, 0x0b8),
    (225, 0x06f), (224, 0x070), // brilho
    (171, 0x183), (155, 0x18a), (140, 0x192), (150, 0x196), (152, 0x19e),
    (217, 0x221), (172, 0x223), (158, 0x224), (159, 0x225), (173, 0x227), (156, 0x22a),
    (204, 0x2a2), // visão geral de aplicativos
];

const TABLE_LEN: usize = 256;

/// Tabela direta (acesso O(1)) montada em tempo de compilação.
static TABLE: [Option<Usage>; TABLE_LEN] = build_table();

const fn build_table() -> [Option<Usage>; TABLE_LEN] {
    let mut table = [None; TABLE_LEN];
    let mut i = 0;
    while i < KEYBOARD.len() {
        table[KEYBOARD[i].0 as usize] = Some(Usage::Key(KEYBOARD[i].1));
        i += 1;
    }
    i = 0;
    while i < MODIFIERS.len() {
        table[MODIFIERS[i].0 as usize] = Some(Usage::Modifier(MODIFIERS[i].1));
        i += 1;
    }
    i = 0;
    while i < CONSUMER.len() {
        table[CONSUMER[i].0 as usize] = Some(Usage::Consumer(CONSUMER[i].1));
        i += 1;
    }
    table
}

/// Converte um código `evdev` em uso HID; `None` se o Android não tem equivalente.
pub fn lookup(code: u16, layout: KeyboardLayout) -> Option<Usage> {
    if (BTN_LEFT..=BTN_TASK).contains(&code) {
        return Some(Usage::Button((code - BTN_LEFT) as u8));
    }
    if layout == KeyboardLayout::Us {
        // Um layout US no tablet não tem caracteres para as duas teclas exclusivas
        // do ABNT2; elas passam a ocupar as posições físicas equivalentes.
        match code {
            KEY_RO => return Some(Usage::Key(0x38)),
            KEY_KPCOMMA => return Some(Usage::Key(0x63)),
            _ => {}
        }
    }
    TABLE.get(code as usize).copied().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tabela `hid_keyboard[256]` extraída de drivers/hid/hid-input.c (GPL-2.0-or-later).
    fn kernel_table() -> Vec<Option<u16>> {
        include_str!("../../tests/fixtures/hid_keyboard.txt")
            .split_whitespace()
            .map(|v| v.parse().ok())
            .collect()
    }

    #[test]
    fn keyboard_map_is_the_inverse_of_the_kernel_table() {
        let kernel = kernel_table();
        assert_eq!(kernel.len(), 256);
        for &(code, usage) in KEYBOARD {
            assert_eq!(kernel[usage as usize], Some(code), "uso {usage:#x}");
        }
        for &(code, bit) in MODIFIERS {
            assert_eq!(kernel[0xe0 + bit as usize], Some(code));
        }
    }

    #[test]
    fn every_ordinary_kernel_usage_is_covered() {
        // Todo uso até 0x94 que o kernel entende precisa ter uma tecla de origem.
        for (usage, code) in kernel_table().iter().enumerate().take(0x95).skip(4) {
            let Some(code) = code else { continue };
            assert!(
                lookup(*code, KeyboardLayout::Abnt2).is_some(),
                "uso {usage:#x} (evdev {code}) sem mapeamento"
            );
        }
    }

    #[test]
    fn no_code_is_mapped_twice() {
        let mut codes: Vec<u16> = KEYBOARD.iter().map(|e| e.0).collect();
        codes.extend(MODIFIERS.iter().map(|e| e.0));
        codes.extend(CONSUMER.iter().map(|e| e.0));
        let total = codes.len();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), total);
    }

    #[test]
    fn abnt2_and_us_differ_only_in_the_exclusive_keys() {
        assert_eq!(lookup(KEY_RO, KeyboardLayout::Abnt2), Some(Usage::Key(0x87)));
        assert_eq!(lookup(KEY_KPCOMMA, KeyboardLayout::Abnt2), Some(Usage::Key(0x85)));
        assert_eq!(lookup(KEY_RO, KeyboardLayout::Us), Some(Usage::Key(0x38)));
        assert_eq!(lookup(KEY_KPCOMMA, KeyboardLayout::Us), Some(Usage::Key(0x63)));
        // "Ç" no ABNT2 é a mesma tecla física que ";" no US.
        for code in 0..=255 {
            if code != KEY_RO && code != KEY_KPCOMMA {
                assert_eq!(lookup(code, KeyboardLayout::Abnt2), lookup(code, KeyboardLayout::Us));
            }
        }
    }

    #[test]
    fn mouse_buttons_and_unknown_codes() {
        assert_eq!(lookup(0x110, KeyboardLayout::Us), Some(Usage::Button(0)));
        assert_eq!(lookup(0x112, KeyboardLayout::Us), Some(Usage::Button(2)));
        assert_eq!(lookup(0x117, KeyboardLayout::Us), Some(Usage::Button(7)));
        assert_eq!(lookup(0x118, KeyboardLayout::Us), None);
        assert_eq!(lookup(0, KeyboardLayout::Us), None);
        assert_eq!(lookup(u16::MAX, KeyboardLayout::Us), None);
    }
}
