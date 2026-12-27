//! Consultas ao Hyprland pelo socket de controle (o mesmo usado pelo `hyprctl`).

use std::{
    env,
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    time::{Duration, Instant},
};

use serde::Deserialize;

use crate::edge::{Monitor, PointerSource};

const TIMEOUT: Duration = Duration::from_millis(50);
const MONITORS_TTL: Duration = Duration::from_secs(2);

#[derive(Debug, Default)]
pub struct Hyprland {
    monitors: Vec<Monitor>,
    fetched: Option<Instant>,
}

#[derive(Deserialize)]
struct RawMonitor {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    scale: f64,
    transform: u8,
    #[serde(default)]
    disabled: bool,
    #[serde(default, rename = "mirrorOf")]
    mirror_of: String,
}

#[derive(Deserialize)]
struct Cursor {
    x: f64,
    y: f64,
}

fn socket_path() -> Option<PathBuf> {
    let base = PathBuf::from(env::var_os("XDG_RUNTIME_DIR")?).join("hypr");
    if let Some(signature) = env::var_os("HYPRLAND_INSTANCE_SIGNATURE") {
        let path = base.join(signature).join(".socket.sock");
        if path.exists() {
            return Some(path);
        }
    }
    // A sessão pode ter reiniciado depois do serviço: usa a instância mais recente.
    std::fs::read_dir(base)
        .ok()?
        .flatten()
        .map(|entry| entry.path().join(".socket.sock"))
        .filter(|path| path.exists())
        .max_by_key(|path| path.metadata().and_then(|m| m.modified()).ok())
}

fn request(command: &str) -> Option<Vec<u8>> {
    let mut stream = UnixStream::connect(socket_path()?).ok()?;
    stream.set_read_timeout(Some(TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(TIMEOUT)).ok()?;
    stream.write_all(command.as_bytes()).ok()?;
    let mut reply = Vec::with_capacity(4096);
    stream.read_to_end(&mut reply).ok()?;
    Some(reply)
}

fn parse_monitors(json: &[u8]) -> Option<Vec<Monitor>> {
    let raw: Vec<RawMonitor> = serde_json::from_slice(json).ok()?;
    Some(
        raw.into_iter()
            .filter(|m| !m.disabled && m.scale > 0.0)
            .filter(|m| m.mirror_of.is_empty() || m.mirror_of == "none")
            .map(|m| {
                // Rotações de 90° e 270° trocam largura e altura.
                let (w, h) =
                    if m.transform % 2 == 1 { (m.height, m.width) } else { (m.width, m.height) };
                Monitor { x: m.x, y: m.y, width: w / m.scale, height: h / m.scale }
            })
            .collect(),
    )
}

/// Versão do compositor, para diagnóstico.
pub fn version() -> Option<String> {
    #[derive(Deserialize)]
    struct Version {
        #[serde(default)]
        version: String,
        #[serde(default)]
        tag: String,
    }
    let v: Version = serde_json::from_slice(&request("j/version")?).ok()?;
    Some(if v.version.is_empty() { v.tag } else { v.version })
}

impl PointerSource for Hyprland {
    fn cursor(&mut self) -> Option<(f64, f64)> {
        let cursor: Cursor = serde_json::from_slice(&request("j/cursorpos")?).ok()?;
        Some((cursor.x, cursor.y))
    }

    fn monitors(&mut self) -> &[Monitor] {
        if self.fetched.is_none_or(|t| t.elapsed() > MONITORS_TTL) {
            if let Some(monitors) = request("j/monitors").as_deref().and_then(parse_monitors) {
                self.monitors = monitors;
            }
            self.fetched = Some(Instant::now());
        }
        &self.monitors
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logical_geometry_considers_scale_and_rotation() {
        let json = br#"[
            {"x":0,"y":0,"width":1920,"height":1080,"scale":1.2,"transform":0,"disabled":false,"mirrorOf":"none","name":"eDP-1"},
            {"x":1600,"y":0,"width":2560,"height":1440,"scale":1.0,"transform":1,"mirrorOf":"none"},
            {"x":0,"y":0,"width":1920,"height":1080,"scale":1.0,"transform":0,"mirrorOf":"eDP-1"},
            {"x":0,"y":0,"width":0,"height":0,"scale":1.0,"transform":0,"disabled":true}
        ]"#;
        let monitors = parse_monitors(json).unwrap();
        assert_eq!(
            monitors,
            [
                Monitor { x: 0.0, y: 0.0, width: 1600.0, height: 900.0 },
                Monitor { x: 1600.0, y: 0.0, width: 1440.0, height: 2560.0 },
            ]
        );
        assert!(parse_monitors(b"unknown request").is_none());
    }
}
