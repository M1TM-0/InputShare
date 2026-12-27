//! Descoberta e classificação dos periféricos em `/dev/input`.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use evdev::{AbsoluteAxisCode, BusType, Device, KeyCode, PropType, RelativeAxisCode};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Keyboard,
    /// Teclas de mídia expostas como um nó separado do mesmo teclado.
    Media,
    Mouse,
    Touchpad,
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Kind::Keyboard => "teclado",
            Kind::Media => "teclas multimídia",
            Kind::Mouse => "mouse",
            Kind::Touchpad => "touchpad",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// Identificador estável entre reconexões: barramento, fabricante, produto e nome.
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub kind: Kind,
    pub bus: String,
    pub vendor: u16,
    pub product: u16,
    /// Participa do compartilhamento.
    pub selected: bool,
    /// Capturado neste momento (controla o tablet).
    pub grabbed: bool,
    /// Último problema ao usar o dispositivo.
    pub error: Option<String>,
}

fn bus_name(bus: BusType) -> &'static str {
    match bus {
        BusType::BUS_USB => "usb",
        BusType::BUS_BLUETOOTH => "bluetooth",
        BusType::BUS_I8042 => "interno",
        BusType::BUS_I2C => "i2c",
        BusType::BUS_VIRTUAL => "virtual",
        _ => "outro",
    }
}

/// Dispositivos criados por programas via uinput. Capturá-los poderia realimentar
/// eventos. Periféricos Bluetooth LE também são "virtuais", mas ficam sob
/// `misc/uhid`, e continuam válidos.
pub fn is_virtual(path: &Path) -> bool {
    let Some(node) = path.file_name() else { return true };
    fs::canonicalize(Path::new("/sys/class/input").join(node))
        .map(|real| real.starts_with("/sys/devices/virtual/input"))
        .unwrap_or(true)
}

/// Classifica pelas capacidades; `None` para o que não interessa (botão de
/// energia, tampa, saídas de áudio etc.), que nunca é aberto para leitura.
fn classify(device: &Device) -> Option<Kind> {
    let has = |key: KeyCode| device.supported_keys().is_some_and(|k| k.contains(key));
    let absolute = |a| device.supported_absolute_axes().is_some_and(|x| x.contains(a));
    let relative = |r| device.supported_relative_axes().is_some_and(|x| x.contains(r));

    if has(KeyCode::BTN_TOOL_FINGER)
        && absolute(AbsoluteAxisCode::ABS_X)
        && !device.properties().contains(PropType::DIRECT)
    {
        return Some(Kind::Touchpad);
    }
    if has(KeyCode::KEY_A) && has(KeyCode::KEY_Z) && has(KeyCode::KEY_ENTER)
        || has(KeyCode::KEY_KP1) && has(KeyCode::KEY_KPENTER)
    {
        return Some(Kind::Keyboard);
    }
    if has(KeyCode::BTN_LEFT)
        && relative(RelativeAxisCode::REL_X)
        && relative(RelativeAxisCode::REL_Y)
    {
        return Some(Kind::Mouse);
    }
    let external =
        matches!(device.input_id().bus_type(), BusType::BUS_USB | BusType::BUS_BLUETOOTH);
    (external && has(KeyCode::KEY_VOLUMEUP) && has(KeyCode::KEY_PLAYPAUSE)).then_some(Kind::Media)
}

/// Examina um nó. `Ok(None)` quando não é um teclado, mouse ou touchpad.
pub fn probe(path: &Path, allow_virtual: bool) -> io::Result<Option<DeviceInfo>> {
    if !allow_virtual && is_virtual(path) {
        return Ok(None);
    }
    let device = Device::open(path)?;
    let Some(kind) = classify(&device) else { return Ok(None) };
    let id = device.input_id();
    let name = device.name().unwrap_or("sem nome").trim().to_owned();
    Ok(Some(DeviceInfo {
        id: format!("{:04x}:{:04x}:{:04x}:{name}", id.bus_type().0, id.vendor(), id.product()),
        name,
        path: path.to_owned(),
        kind,
        bus: bus_name(id.bus_type()).to_owned(),
        vendor: id.vendor(),
        product: id.product(),
        selected: true,
        grabbed: false,
        error: None,
    }))
}

/// Nós `eventN` existentes, em ordem numérica.
pub fn event_nodes(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut nodes: Vec<(u32, PathBuf)> = fs::read_dir(dir)?
        .flatten()
        .filter_map(|e| {
            let number = e.file_name().to_str()?.strip_prefix("event")?.parse().ok()?;
            Some((number, e.path()))
        })
        .collect();
    nodes.sort();
    Ok(nodes.into_iter().map(|(_, path)| path).collect())
}

/// Resultado de uma varredura completa, para CLI e diagnóstico.
#[derive(Debug, Default)]
pub struct Scan {
    pub devices: Vec<DeviceInfo>,
    /// Nós que o usuário não tem permissão para abrir.
    pub denied: Vec<PathBuf>,
}

pub fn scan() -> Scan {
    let mut result = Scan::default();
    for path in event_nodes(Path::new("/dev/input")).unwrap_or_default() {
        match probe(&path, false) {
            Ok(Some(info)) => result.devices.push(info),
            Ok(None) => {}
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => result.denied.push(path),
            Err(_) => {}
        }
    }
    result
}

/// Regras udev que liberam somente estes dispositivos, e só para quem está na
/// sessão gráfica ativa (`uaccess`), em vez de para um grupo inteiro.
pub fn udev_rules<'a>(devices: impl IntoIterator<Item = &'a DeviceInfo>) -> String {
    let mut rules: Vec<String> = devices
        .into_iter()
        .map(|d| {
            // O nome entra como padrão glob do udev: aspas não podem existir e os
            // caracteres especiais viram "qualquer caractere".
            let name: String = d
                .name
                .chars()
                .map(|c| if "\"\\*?[]|".contains(c) || c.is_control() { '?' } else { c })
                .collect();
            format!(
                "SUBSYSTEM==\"input\", KERNEL==\"event*\", ATTRS{{id/vendor}}==\"{:04x}\", \
                 ATTRS{{id/product}}==\"{:04x}\", ATTRS{{name}}==\"{name}\", TAG+=\"uaccess\"\n",
                d.vendor, d.product
            )
        })
        .collect();
    rules.sort();
    rules.dedup();
    format!(
        "# Gerado por `input-share udev-rules`. Instale em /etc/udev/rules.d/70-input-share.rules\n{}",
        rules.concat()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str) -> DeviceInfo {
        DeviceInfo {
            id: String::new(),
            name: name.into(),
            path: "/dev/input/event0".into(),
            kind: Kind::Mouse,
            bus: "usb".into(),
            vendor: 0x145f,
            product: 0x276,
            selected: true,
            grabbed: false,
            error: None,
        }
    }

    #[test]
    fn udev_rules_are_specific_and_cannot_be_injected() {
        let rules = udev_rules(&[info("Mouse"), info("Mouse"), info("x\", MODE=\"0666\n")]);
        let lines: Vec<_> = rules.lines().skip(1).collect();
        assert_eq!(lines.len(), 2);
        for line in lines {
            assert!(line.contains("ATTRS{id/vendor}==\"145f\""));
            assert!(line.contains("ATTRS{id/product}==\"0276\""));
            assert!(line.ends_with("TAG+=\"uaccess\""));
            assert!(!line.contains("MODE=\""), "{line}");
        }
    }
}
