//! Camada HID: mapeamento de teclas e serialização dos relatórios.
//!
//! O computador envia *códigos físicos* (USB HID Usage Tables). Quem traduz
//! esses códigos em caracteres é o Android, segundo o layout escolhido nas
//! configurações do tablet. Nada aqui lida com Unicode.

pub mod keymap;
pub mod report;
