//! Traduções da janela.
//!
//! O texto em português é a própria chave. Para outro idioma, basta um arquivo
//! `<idioma>.toml` com pares `"texto original" = "tradução"`.

use std::{collections::HashMap, path::PathBuf, sync::OnceLock};

static CATALOG: OnceLock<HashMap<String, String>> = OnceLock::new();

fn language() -> String {
    let variable = |name| std::env::var(name).ok().filter(|v| !v.is_empty());
    variable("LC_ALL")
        .or_else(|| variable("LC_MESSAGES"))
        .or_else(|| variable("LANG"))
        .unwrap_or_default()
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect()
}

fn load() -> HashMap<String, String> {
    let language = language();
    if language.is_empty() || language == "pt" {
        return HashMap::new();
    }
    let home = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share"));
    home.into_iter()
        .chain([PathBuf::from("/usr/local/share"), PathBuf::from("/usr/share")])
        .map(|base| base.join(format!("input-share/i18n/{language}.toml")))
        .find_map(|path| toml::from_str(&std::fs::read_to_string(path).ok()?).ok())
        .unwrap_or_default()
}

pub fn tr(text: &'static str) -> &'static str {
    CATALOG.get_or_init(load).get(text).map_or(text, String::as_str)
}
