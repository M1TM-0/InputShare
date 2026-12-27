//! InputShare: compartilha o teclado e o mouse do Linux com um tablet Android,
//! apresentando o computador como um dispositivo Bluetooth HID (HOGP).

pub mod bluetooth;
pub mod capture;
pub mod config;
pub mod daemon;
pub mod desktop;
pub mod edge;
pub mod hid;
pub mod history;
pub mod hotkey;
pub mod hyprland;
pub mod ipc;
pub mod metrics;
pub mod outbox;
pub mod router;
pub mod sys;
