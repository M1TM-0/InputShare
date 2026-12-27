//! Touchpad capturado: o libinput interpreta gestos sobre um descritor exclusivo.
//!
//! Reimplementar toque, rolagem com dois dedos e rejeição de palma daria um
//! resultado pior que o do próprio compositor, que usa a mesma biblioteca.

use std::{
    fs::OpenOptions,
    io,
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::fs::OpenOptionsExt,
    },
    path::Path,
    time::Instant,
};

use input::{
    Event, Libinput, LibinputInterface,
    event::{
        PointerEvent,
        pointer::{Axis, ButtonState, PointerScrollEvent},
    },
};

use crate::{
    config::Input,
    router::{Engine, Signal},
};

struct Exclusive;

impl LibinputInterface for Exclusive {
    fn open_restricted(&mut self, path: &Path, flags: i32) -> Result<OwnedFd, i32> {
        let errno = |e: io::Error| e.raw_os_error().unwrap_or(libc::EIO);
        let fd: OwnedFd = OpenOptions::new()
            .read(true)
            .write(flags & libc::O_ACCMODE != libc::O_RDONLY)
            .custom_flags(flags)
            .open(path)
            .map_err(errno)?
            .into();
        // A captura termina quando o libinput fechar o descritor.
        crate::sys::grab_input(&fd).map_err(errno)?;
        Ok(fd)
    }

    fn close_restricted(&mut self, fd: OwnedFd) {
        drop(fd);
    }
}

pub struct Touchpad {
    context: Libinput,
}

impl Touchpad {
    /// Abre e captura o touchpad. A captura termina quando o valor é descartado.
    pub fn grab(path: &Path, config: &Input) -> io::Result<Self> {
        let mut context = Libinput::new_from_path(Exclusive);
        let mut device = path
            .to_str()
            .and_then(|p| context.path_add_device(p))
            .ok_or_else(|| io::Error::other("o libinput recusou o touchpad"))?;
        // Opções não suportadas pelo hardware são apenas ignoradas.
        let _ = device.config_tap_set_enabled(config.touchpad_tap);
        let _ = device.config_scroll_set_natural_scroll_enabled(config.touchpad_natural_scroll);
        Ok(Self { context })
    }

    /// Repassa os eventos pendentes ao roteador, parando no primeiro sinal.
    pub fn dispatch(&mut self, engine: &mut Engine, now: Instant) -> io::Result<Option<Signal>> {
        self.context.dispatch()?;
        for event in &mut self.context {
            let Event::Pointer(event) = event else { continue };
            let signal = match event {
                PointerEvent::Motion(m) => engine.touchpad_motion(m.dx(), m.dy(), now),
                PointerEvent::Button(b) => {
                    let pressed = b.button_state() == ButtonState::Pressed;
                    engine.key(b.button() as u16, pressed, now)
                }
                PointerEvent::ScrollFinger(s) => {
                    let value = |axis| if s.has_axis(axis) { s.scroll_value(axis) } else { 0.0 };
                    engine.touchpad_scroll(value(Axis::Horizontal), value(Axis::Vertical), now)
                }
                _ => None,
            };
            if signal.is_some() {
                return Ok(signal);
            }
        }
        Ok(None)
    }
}

impl AsFd for Touchpad {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.context.as_fd()
    }
}
