//! Preferencias y cachés en disco.

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub enum Orden {
    Numero,
    Nombre,
    Manual,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Ajustes {
    /// Solo si el usuario la escribe a mano.
    pub ip_fija: String,
    /// Último receptor usado: se prueba primero y se reconoce por la serie.
    pub ultima_ip: String,
    pub serie: String,
    pub xmltv: String,
    /// En el orden que haya puesto el usuario.
    pub favoritos: Vec<String>,
    /// Orden propio de la lista general, por identificador.
    pub manual: Vec<String>,
    pub orden_lista: Orden,
    pub orden_favoritos: Orden,
    /// Dirección Tailscale del ordenador de casa que hace de puente.
    pub puente: String,
    /// Este ordenador es el puente.
    pub compartir: bool,
    pub solo_abiertos: bool,
    /// Permite cambiar el canal de la tele si el Viark no lo envía de otro modo.
    pub cambia_tele: bool,
    pub hardware: bool,
    pub ultimo_canal: String,
    pub volumen: f32,
    pub uuid: String,
}

impl Default for Ajustes {
    fn default() -> Self {
        Self {
            ip_fija: String::new(),
            ultima_ip: String::new(),
            serie: String::new(),
            xmltv: String::new(),
            favoritos: vec![],
            manual: vec![],
            orden_lista: Orden::Numero,
            orden_favoritos: Orden::Manual,
            puente: String::new(),
            compartir: false,
            solo_abiertos: false,
            cambia_tele: true,
            hardware: true,
            ultimo_canal: String::new(),
            volumen: 1.0,
            uuid: String::new(),
        }
    }
}

/// Identificador estable de esta instalación; el Viark lo exige al entrar.
pub fn uuid_nuevo() -> String {
    use std::hash::{BuildHasher, Hasher};
    let n = || std::collections::hash_map::RandomState::new().build_hasher().finish();
    let (a, b) = (n(), n());
    format!("{:08x}-{:04x}-4{:03x}-a{:03x}-{:012x}", a >> 32, a >> 16 & 0xffff, a & 0xfff, b >> 52, b & 0xffff_ffff_ffff)
}

pub fn lee<T: DeserializeOwned>(dir: &Path, nombre: &str) -> Option<T> {
    serde_json::from_slice(&std::fs::read(dir.join(nombre)).ok()?).ok()
}

pub fn guarda(dir: &Path, nombre: &str, v: &impl Serialize) {
    // Se escribe aparte y se renombra, para no dejar archivos a medias.
    let tmp = dir.join(format!("{nombre}.tmp"));
    if let Ok(b) = serde_json::to_vec(v) {
        if std::fs::write(&tmp, b).is_ok() {
            std::fs::rename(tmp, dir.join(nombre)).ok();
        }
    }
}

pub fn carpeta() -> PathBuf {
    if let Some(d) = std::env::var_os("VIARK_DATOS") {
        return d.into();
    }
    let v = |n: &str| std::env::var_os(n).map(PathBuf::from);
    let base = if cfg!(windows) { v("APPDATA") } else { v("XDG_CONFIG_HOME").or_else(|| v("HOME").map(|h| h.join(".config"))) };
    base.unwrap_or_else(|| ".".into()).join("ViarkTV")
}
