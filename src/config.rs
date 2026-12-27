//! Configuração persistente em `~/.config/input-share/config.toml`.

use std::{
    fs, io,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::hotkey::Chord;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("não foi possível acessar {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("configuração inválida: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("não foi possível gerar a configuração: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[error("valor inválido em {key}: {reason}")]
    Invalid { key: &'static str, reason: String },
    #[error("chave de configuração inexistente: {0}")]
    UnknownKey(String),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub bluetooth: Bluetooth,
    pub input: Input,
    pub hotkeys: Hotkeys,
    pub edge: Edge,
    pub app: App,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Bluetooth {
    /// Adaptador (`hci0`); vazio usa o primeiro compatível.
    pub adapter: String,
    /// Anuncia-se aos tablets autorizados sempre que estiver desconectado.
    pub auto_reconnect: bool,
    /// Sem resposta do tablet por este tempo, o controle volta ao computador.
    pub link_timeout_ms: u32,
    /// Intervalo mínimo entre relatórios só de movimento.
    pub report_interval_ms: u32,
    /// Únicos dispositivos que podem receber eventos.
    pub authorized: Vec<AuthorizedDevice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorizedDevice {
    pub address: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KeyboardLayout {
    #[default]
    Abnt2,
    Us,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Input {
    pub layout: KeyboardLayout,
    /// Identificadores dos periféricos que permanecem sempre no computador.
    pub excluded: Vec<String>,
    pub mouse_sensitivity: f64,
    pub touchpad_sensitivity: f64,
    /// 0 desativa; valores maiores amplificam movimentos rápidos.
    pub mouse_acceleration: f64,
    pub invert_scroll: bool,
    pub touchpad_natural_scroll: bool,
    pub touchpad_tap: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Hotkeys {
    pub toggle: Chord,
    pub emergency: Chord,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Left,
    #[default]
    Right,
    Top,
    Bottom,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Edge {
    pub enabled: bool,
    /// Onde o tablet está em relação ao computador.
    pub side: Side,
    /// Trecho ativo da borda, em porcentagem (de cima para baixo ou da esquerda para a direita).
    pub region_start: u8,
    pub region_end: u8,
    /// Tempo empurrando a borda antes de alternar.
    pub dwell_ms: u32,
    /// Deslocamento do mouse contra a borda exigido para alternar.
    pub push: u32,
    /// Retorno estimado pela borda oposta (experimental; ver docs/LIMITACOES.md).
    pub auto_return: bool,
    /// Deslocamento que certamente atravessa a tela do tablet.
    pub return_distance: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MinimizeAction {
    /// Fecha a janela; o serviço continua na bandeja.
    #[default]
    Tray,
    /// Minimiza a janela pelo compositor.
    Minimize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct App {
    pub notifications: bool,
    pub tray: bool,
    /// Mantém o compartilhamento ao fechar a janela.
    pub keep_running: bool,
    pub minimize_action: MinimizeAction,
}

impl Default for Bluetooth {
    fn default() -> Self {
        Self {
            adapter: String::new(),
            auto_reconnect: true,
            link_timeout_ms: 3000,
            report_interval_ms: 4,
            authorized: Vec::new(),
        }
    }
}

impl Default for Input {
    fn default() -> Self {
        Self {
            layout: KeyboardLayout::Abnt2,
            excluded: Vec::new(),
            mouse_sensitivity: 1.0,
            touchpad_sensitivity: 1.0,
            mouse_acceleration: 0.0,
            invert_scroll: false,
            touchpad_natural_scroll: false,
            touchpad_tap: true,
        }
    }
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            toggle: "ctrl+alt+space".parse().expect("atalho padrão válido"),
            emergency: "ctrl+alt+backspace".parse().expect("atalho padrão válido"),
        }
    }
}

impl Default for Edge {
    fn default() -> Self {
        Self {
            enabled: false,
            side: Side::Right,
            region_start: 0,
            region_end: 100,
            dwell_ms: 150,
            push: 60,
            auto_return: false,
            return_distance: 2500,
        }
    }
}

impl Default for App {
    fn default() -> Self {
        Self {
            notifications: true,
            tray: true,
            keep_running: true,
            minimize_action: MinimizeAction::Tray,
        }
    }
}

impl Config {
    pub fn default_path() -> PathBuf {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("input-share/config.toml")
    }

    /// Lê e valida; um arquivo ausente equivale à configuração padrão.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => return Err(ConfigError::Io { path: path.to_owned(), source }),
        };
        let config: Self = toml::from_str(&text)?;
        config.validate()?;
        Ok(config)
    }

    /// Grava de forma atômica: ou o arquivo antigo, ou o novo, nunca um pela metade.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        self.validate()?;
        let text = toml::to_string_pretty(self)?;
        let io_error = |source| ConfigError::Io { path: path.to_owned(), source };
        let dir = path.parent().unwrap_or(Path::new("."));
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(io_error)?;
        let temporary = path.with_extension(format!("toml.{}", std::process::id()));
        let result = (|| {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&temporary)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            fs::rename(&temporary, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        result.map_err(io_error)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        fn range<T: PartialOrd + std::fmt::Display>(
            key: &'static str,
            value: T,
            min: T,
            max: T,
        ) -> Result<(), ConfigError> {
            // Escrito assim para que NaN também seja recusado.
            if value >= min && value <= max {
                return Ok(());
            }
            let reason = format!("{value} está fora do intervalo {min} a {max}");
            Err(ConfigError::Invalid { key, reason })
        }
        range("bluetooth.link_timeout_ms", self.bluetooth.link_timeout_ms, 1000, 30_000)?;
        range("bluetooth.report_interval_ms", self.bluetooth.report_interval_ms, 1, 50)?;
        range("input.mouse_sensitivity", self.input.mouse_sensitivity, 0.05, 10.0)?;
        range("input.touchpad_sensitivity", self.input.touchpad_sensitivity, 0.05, 10.0)?;
        range("input.mouse_acceleration", self.input.mouse_acceleration, 0.0, 5.0)?;
        range("edge.region_end", self.edge.region_end, 1, 100)?;
        range("edge.region_start", self.edge.region_start, 0, self.edge.region_end - 1)?;
        range("edge.dwell_ms", self.edge.dwell_ms, 0, 5000)?;
        range("edge.push", self.edge.push, 0, 5000)?;
        range("edge.return_distance", self.edge.return_distance, 200, 50_000)?;
        if self.hotkeys.toggle == self.hotkeys.emergency {
            return Err(ConfigError::Invalid {
                key: "hotkeys.emergency",
                reason: "precisa ser diferente do atalho de alternância".into(),
            });
        }
        for device in &self.bluetooth.authorized {
            if !is_address(&device.address) {
                return Err(ConfigError::Invalid {
                    key: "bluetooth.authorized",
                    reason: format!("endereço Bluetooth inválido: {}", device.address),
                });
            }
        }
        Ok(())
    }

    pub fn is_authorized(&self, address: &str) -> bool {
        self.bluetooth.authorized.iter().any(|d| d.address.eq_ignore_ascii_case(address))
    }

    /// Altera uma chave no formato `secao.chave`, com validação completa.
    pub fn with_value(&self, key: &str, value: &str) -> Result<Self, ConfigError> {
        let unknown = || ConfigError::UnknownKey(key.to_owned());
        let mut table = toml::Table::try_from(self)?;
        let (section, name) = key.split_once('.').ok_or_else(unknown)?;
        let slot = table
            .get_mut(section)
            .and_then(|s| s.as_table_mut())
            .and_then(|s| s.get_mut(name))
            .ok_or_else(unknown)?;
        *slot = match slot {
            toml::Value::String(_) => toml::Value::String(value.to_owned()),
            toml::Value::Float(_) => match value.trim().parse::<f64>() {
                Ok(number) => toml::Value::Float(number),
                Err(_) => {
                    return Err(ConfigError::Invalid {
                        key: "valor",
                        reason: format!("“{value}” não é um número"),
                    });
                }
            },
            _ => {
                let parsed: toml::Table = toml::from_str(&format!("v = {value}"))?;
                parsed["v"].clone()
            }
        };
        let config: Self = table.try_into()?;
        config.validate()?;
        Ok(config)
    }
}

pub fn is_address(text: &str) -> bool {
    text.len() == 17
        && text.split(':').count() == 6
        && text.split(':').all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn round_trip_with_private_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/config.toml");
        let mut config = Config::default();
        config.edge.side = Side::Left;
        config.input.mouse_sensitivity = 1.5;
        config.hotkeys.toggle = "super+f9".parse().unwrap();
        config.bluetooth.authorized.push(AuthorizedDevice {
            address: "AA:BB:CC:DD:EE:FF".into(),
            name: "Tablet \"da sala\"".into(),
        });
        config.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), config);
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1, "sobrou temporário");
    }

    #[test]
    fn missing_file_is_default_and_partial_file_is_completed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(Config::load(&path).unwrap(), Config::default());
        fs::write(&path, "[edge]\nenabled = true\n").unwrap();
        let config = Config::load(&path).unwrap();
        assert!(config.edge.enabled);
        assert_eq!(config.input, Input::default());
    }

    #[test]
    fn corrupt_or_invalid_files_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for bad in [
            "isto não é toml [",
            "[edge]\nregion_start = 90\nregion_end = 10\n",
            "[input]\nmouse_sensitivity = nan\n",
            "[hotkeys]\ntoggle = \"a\"\n",
            "[inexistente]\nx = 1\n",
        ] {
            fs::write(&path, bad).unwrap();
            assert!(Config::load(&path).is_err(), "aceitou: {bad}");
        }
    }

    #[test]
    fn invalid_config_never_replaces_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        Config::default().save(&path).unwrap();
        let mut broken = Config::default();
        broken.hotkeys.emergency = broken.hotkeys.toggle;
        assert!(broken.save(&path).is_err());
        assert_eq!(Config::load(&path).unwrap(), Config::default());
    }

    #[test]
    fn set_by_key() {
        let config = Config::default();
        assert!(config.with_value("edge.enabled", "true").unwrap().edge.enabled);
        assert_eq!(config.with_value("edge.side", "left").unwrap().edge.side, Side::Left);
        assert_eq!(
            config.with_value("input.mouse_sensitivity", "2").unwrap().input.mouse_sensitivity,
            2.0
        );
        assert_eq!(
            config.with_value("hotkeys.toggle", "super+f8").unwrap().hotkeys.toggle.to_string(),
            "super+f8"
        );
        assert!(config.with_value("edge.side", "diagonal").is_err());
        assert!(config.with_value("edge.push", "-1").is_err());
        assert!(matches!(config.with_value("edge.nada", "1"), Err(ConfigError::UnknownKey(_))));
    }

    #[test]
    fn address_validation() {
        assert!(is_address("AA:BB:CC:dd:ee:0f"));
        assert!(!is_address("AA:BB:CC:DD:EE"));
        assert!(!is_address("AA:BB:CC:DD:EE:GG"));
        assert!(!is_address("../../../etc/passwd"));
    }
}
