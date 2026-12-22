//! Cliente del protocolo "G-MScreen" que habla el Viark SAT 4K.
//!
//! Petición:  `Start` + longitud con 7 cifras + `End` + JSON compacto.
//! Respuesta: `GCDH` + longitud + tipo + estado (u32 little endian) + cuerpo zlib.
//! Las respuestas no llevan identificador: se emparejan solo por tipo.

use crate::registro::anota;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const PUERTO: u16 = 20000;
pub const PUERTO_AVISOS: u16 = 25860;
pub const LARGO_FICHA: usize = 108;
const MAGIA: &[u8] = b"39WwijOog54a";
const CLAVE: u8 = 0x5b;
const ESPERA: Duration = Duration::from_secs(12);
const MAX_CUERPO: usize = 32 << 20;

pub mod peticion {
    pub const LISTA_CANALES: u32 = 0;
    pub const CANAL_ACTUAL: u32 = 3;
    pub const ESTADO: u32 = 14;
    pub const INFO: u32 = 15;
    pub const SATELITES: u32 = 22;
    pub const TRANSPONDEDORES: u32 = 24;
    pub const LATIDO: u32 = 26;
    pub const ENTRAR: u32 = 998;
    pub const SINTONIZAR: u32 = 1000;
    pub const URL_VIDEO: u32 = 1009;
    pub const PARAR_VIDEO: u32 = 1012;
    pub const TECLA: u32 = 1040;
    pub const ENCENDER: u32 = 1041;
}

/// El receptor avisa con esto cuando cambia el canal de la tele.
pub const AVISO_CANAL: u32 = 2001;
/// Y con esto cuando cambia la lista de canales.
pub const AVISO_LISTA: u32 = 2002;

#[derive(Debug, Clone)]
pub enum Fallo {
    Conexion(String),
    Rechazo(u32, u32),
    Datos(String),
}

impl std::fmt::Display for Fallo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fallo::Conexion(t) => write!(f, "sin conexión con el Viark ({t})"),
            Fallo::Rechazo(_, 16) => write!(f, "el Viark está grabando ese canal"),
            Fallo::Rechazo(_, 17) => write!(f, "el Viark tiene un menú abierto en la tele; ciérralo"),
            Fallo::Rechazo(_, 9) => write!(f, "el canal está bloqueado con contraseña en el Viark"),
            Fallo::Rechazo(p, e) => write!(f, "el Viark rechazó la petición {p} (estado {e})"),
            Fallo::Datos(t) => write!(f, "respuesta no reconocida del Viark ({t})"),
        }
    }
}
impl std::error::Error for Fallo {}
impl From<io::Error> for Fallo {
    fn from(e: io::Error) -> Self {
        Fallo::Conexion(e.to_string())
    }
}
pub type Res<T> = Result<T, Fallo>;

/// Identidad del receptor: llega tanto en el aviso UDP como al entrar.
#[derive(Debug, Clone, PartialEq)]
pub struct Ficha {
    pub serie: String,
    pub modelo: String,
    pub plataforma: u8,
    pub version: u16,
    pub lleno: bool,
    pub json: bool,
}

/// El bloque viaja del revés y con XOR; la operación es su propia inversa.
pub fn ofusca(b: &[u8]) -> Vec<u8> {
    b.iter().rev().map(|x| x ^ CLAVE).collect()
}

pub fn lee_ficha(bloque: &[u8]) -> Option<Ficha> {
    if bloque.len() != LARGO_FICHA {
        return None;
    }
    let p = ofusca(bloque);
    if &p[..12] != MAGIA {
        return None;
    }
    let n24 = |i: usize| (p[i] as u32) << 16 | (p[i + 1] as u32) << 8 | p[i + 2] as u32;
    let nombre = p[20..52].split(|b| *b == 0).next().unwrap_or(&[]);
    Some(Ficha {
        serie: format!("{:06}{:06}", n24(12), n24(15)),
        modelo: String::from_utf8_lossy(nombre).trim().to_string(),
        plataforma: p[72],
        version: u16::from_be_bytes([p[73], p[74]]),
        lleno: p[84] & 1 != 0,
        json: p[84] & 0x40 != 0,
    })
}

/// Construye una ficha (lo usan el simulador y las pruebas).
pub fn crea_ficha(serie: (u32, u32), modelo: &str) -> Vec<u8> {
    let mut p = vec![0u8; LARGO_FICHA];
    p[..12].copy_from_slice(MAGIA);
    p[12..15].copy_from_slice(&serie.0.to_be_bytes()[1..]);
    p[15..18].copy_from_slice(&serie.1.to_be_bytes()[1..]);
    p[20..20 + modelo.len()].copy_from_slice(modelo.as_bytes());
    p[72] = 140;
    p[73..75].copy_from_slice(&132u16.to_be_bytes());
    p[84] = 0x40 | 0x04 | 0x08;
    ofusca(&p)
}

pub fn enmarca(cuerpo: &[u8]) -> Vec<u8> {
    let mut v = format!("Start{:07}End", cuerpo.len()).into_bytes();
    v.extend_from_slice(cuerpo);
    v
}

/// Los números llegan unas veces como número y otras como texto.
pub fn numero(v: &Value, campo: &str) -> Option<i64> {
    match v.get(campo)? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse().ok(),
        Value::Bool(b) => Some(*b as i64),
        _ => None,
    }
}

pub fn texto(v: &Value, campo: &str) -> Option<String> {
    match v.get(campo)? {
        Value::String(s) => Some(s.trim_matches(|c: char| c.is_control() || c == ' ').to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn descodifica(crudo: &[u8]) -> Res<Value> {
    let mut cuerpo = Vec::new();
    flate2::read::ZlibDecoder::new(crudo)
        .take(MAX_CUERPO as u64)
        .read_to_end(&mut cuerpo)
        .map_err(|e| Fallo::Datos(e.to_string()))?;
    // El firmware cuela bytes de control sin escapar dentro de los nombres.
    for b in cuerpo.iter_mut() {
        if *b < 0x20 {
            *b = b' ';
        }
    }
    let t = String::from_utf8_lossy(&cuerpo);
    serde_json::from_str(t.trim()).map_err(|e| {
        anota(format!("JSON no válido: {e}: {}", t.chars().take(200).collect::<String>()));
        Fallo::Datos(e.to_string())
    })
}

type Esperas = Arc<Mutex<Option<HashMap<u32, SyncSender<Res<Value>>>>>>;

/// Una conexión de control. Al soltarla se cierra.
pub struct Cliente {
    enchufe: Mutex<TcpStream>,
    esperas: Esperas,
    /// Una petición a la vez: dos del mismo tipo serían indistinguibles.
    turno: Mutex<()>,
    pub ficha: Ficha,
    pub ip: IpAddr,
}

impl Cliente {
    pub fn conecta(
        dir: SocketAddr,
        nombre: &str,
        uuid: &str,
        avisos: impl Fn(u32) + Send + 'static,
    ) -> Res<Arc<Self>> {
        let s = TcpStream::connect_timeout(&dir, Duration::from_secs(3))?;
        Self::entra(s, dir.ip(), nombre, uuid, avisos)
    }

    /// Entra por una conexión ya abierta, sea directa o a través del puente.
    pub fn entra(
        mut s: TcpStream,
        ip: IpAddr,
        nombre: &str,
        uuid: &str,
        avisos: impl Fn(u32) + Send + 'static,
    ) -> Res<Arc<Self>> {
        s.set_nodelay(true).ok();
        s.set_read_timeout(Some(Duration::from_secs(6)))?;
        s.set_write_timeout(Some(Duration::from_secs(6)))?;
        let limpio: String = nombre.chars().filter(|c| c.is_alphanumeric() || " -_".contains(*c)).collect();
        let entrada = format!(
            "<?xml version='1.0' encoding='UTF-8' standalone='yes' ?><Command request=\"{}\"><data>{limpio}</data><uuid>{uuid}</uuid></Command>",
            peticion::ENTRAR
        );
        s.write_all(&enmarca(entrada.as_bytes()))?;
        let mut bloque = [0u8; LARGO_FICHA];
        s.read_exact(&mut bloque)?;
        let ficha = lee_ficha(&bloque).ok_or_else(|| Fallo::Datos("no es un receptor compatible".into()))?;
        if ficha.lleno {
            return Err(Fallo::Conexion("ya hay demasiadas apps conectadas; cierra G-MScreen u otra".into()));
        }
        if !ficha.json {
            return Err(Fallo::Datos("este firmware usa XML, que la app no admite".into()));
        }
        s.set_read_timeout(None)?;
        let esperas: Esperas = Arc::new(Mutex::new(Some(HashMap::new())));
        let lector = s.try_clone()?;
        let cliente = Arc::new(Cliente {
            enchufe: Mutex::new(s),
            esperas: esperas.clone(),
            turno: Mutex::new(()),
            ficha,
            ip,
        });
        std::thread::spawn(move || {
            let mut lector = lector;
            let motivo = bucle_lectura(&mut lector, &esperas, &avisos);
            anota(format!("conexión de control cerrada: {motivo}"));
            lector.shutdown(Shutdown::Both).ok();
            // Con None, las peticiones futuras fallan en el acto.
            if let Some(m) = esperas.lock().unwrap().take() {
                for (_, tx) in m {
                    tx.try_send(Err(Fallo::Conexion(motivo.clone()))).ok();
                }
            }
        });
        let debil = Arc::downgrade(&cliente);
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(10));
            let Some(c) = debil.upgrade() else { return };
            if !c.viva() || c.envia(peticion::LATIDO, json!({})).is_err() {
                return;
            }
        });
        Ok(cliente)
    }

    pub fn viva(&self) -> bool {
        self.esperas.lock().unwrap().is_some()
    }

    /// Envía sin esperar respuesta.
    pub fn envia(&self, tipo: u32, mut campos: Value) -> Res<()> {
        campos["request"] = Value::String(tipo.to_string());
        let cuerpo = serde_json::to_vec(&campos).map_err(|e| Fallo::Datos(e.to_string()))?;
        let mut s = self.enchufe.lock().unwrap();
        if let Err(e) = s.write_all(&enmarca(&cuerpo)) {
            s.shutdown(Shutdown::Both).ok();
            return Err(e.into());
        }
        Ok(())
    }

    pub fn pide(&self, tipo: u32, campos: Value) -> Res<Value> {
        let _turno = self.turno.lock().unwrap();
        let (tx, rx) = sync_channel(1);
        match self.esperas.lock().unwrap().as_mut() {
            Some(m) => m.insert(tipo, tx),
            None => return Err(Fallo::Conexion("conexión cerrada".into())),
        };
        let r = self
            .envia(tipo, campos)
            .and_then(|_| rx.recv_timeout(ESPERA).unwrap_or(Err(Fallo::Rechazo(tipo, 5))));
        if let Some(m) = self.esperas.lock().unwrap().as_mut() {
            m.remove(&tipo);
        }
        r
    }

    /// Datos generales; el firmware 1.32 los junta en la 14 y otros usan la 15.
    pub fn estado(&self) -> Res<Value> {
        for p in [peticion::ESTADO, peticion::INFO] {
            match self.pide(p, json!({})) {
                Ok(v) => {
                    let v = primero(v);
                    if numero(&v, "ChannelNum").is_some() {
                        return Ok(v);
                    }
                }
                Err(e @ Fallo::Conexion(_)) => return Err(e),
                Err(_) => {}
            }
        }
        Err(Fallo::Datos("no dice cuántos canales tiene".into()))
    }

    /// Lista completa, en páginas de 100 (el máximo que admite el receptor).
    pub fn canales(&self, mut progreso: impl FnMut(usize, usize)) -> Res<Vec<Value>> {
        let total = numero(&self.estado()?, "ChannelNum").unwrap_or(0).clamp(0, 30000) as usize;
        let mut todos = Vec::with_capacity(total);
        let mut i = 0;
        while i < total {
            let hasta = (i + 99).min(total - 1);
            let pag = self.pide(
                peticion::LISTA_CANALES,
                json!({"FromIndex": i.to_string(), "ToIndex": hasta.to_string()}),
            )?;
            match pag {
                Value::Array(a) if !a.is_empty() => todos.extend(a),
                _ => break,
            }
            i = hasta + 1;
            progreso(todos.len(), total);
        }
        Ok(todos)
    }

    pub fn lista(&self, tipo: u32) -> Res<Vec<Value>> {
        match self.pide(tipo, json!({}))? {
            Value::Array(a) => Ok(a),
            _ => Ok(vec![]),
        }
    }

    pub fn canal_actual(&self) -> Res<Option<String>> {
        Ok(texto(&primero(self.pide(peticion::CANAL_ACTUAL, json!({}))?), "Data").filter(|s| !s.is_empty()))
    }

    /// Cambia el canal que se ve en la tele conectada al Viark.
    pub fn sintoniza(&self, id: &str, radio: bool) -> Res<()> {
        self.pide(peticion::SINTONIZAR, canal_json(id, radio)).map(|_| ())
    }

    pub fn tecla(&self, codigo: u8) -> Res<()> {
        self.envia(peticion::TECLA, json!({"array": [{"KeyValue": codigo.to_string()}]}))
    }

    /// None si este firmware no lo dice.
    pub fn encendido(&self) -> Option<bool> {
        numero(&self.estado().ok()?, "PowerMode").map(|m| m == 1)
    }

    /// Saca al receptor del reposo y espera a que esté listo.
    ///
    /// La orden conmuta, así que solo se manda si consta que está en reposo.
    pub fn despierta(&self) -> Res<()> {
        if self.encendido() != Some(false) {
            return Ok(());
        }
        anota("el Viark está en reposo: se enciende");
        self.enciende_apaga()?;
        for _ in 0..25 {
            std::thread::sleep(Duration::from_millis(800));
            if !self.viva() {
                return Err(Fallo::Conexion("se ha desconectado al encenderse".into()));
            }
            if self.encendido() == Some(true) {
                // El sintonizador tarda un poco más que el menú.
                std::thread::sleep(Duration::from_millis(1500));
                return Ok(());
            }
        }
        Err(Fallo::Datos("no se ha encendido".into()))
    }

    pub fn enciende_apaga(&self) -> Res<()> {
        self.envia(peticion::ENCENDER, json!({}))
    }

    /// Pide permiso para ver un canal por la red. Algunos firmwares devuelven la URL.
    pub fn prepara_video(&self, id: &str, radio: bool) -> Res<Option<String>> {
        let v = self.pide(peticion::URL_VIDEO, canal_json(id, radio))?;
        anota(format!("respuesta 1009: {v}"));
        Ok(busca_url(&v))
    }

    pub fn para_video(&self) {
        self.envia(peticion::PARAR_VIDEO, json!({})).ok();
    }

    pub fn cierra(&self) {
        self.enchufe.lock().unwrap().shutdown(Shutdown::Both).ok();
    }
}

impl Drop for Cliente {
    fn drop(&mut self) {
        self.cierra();
    }
}

fn canal_json(id: &str, radio: bool) -> Value {
    json!({"array": [{"TvState": if radio { "1" } else { "0" }, "ProgramId": id}]})
}

fn primero(v: Value) -> Value {
    match v {
        Value::Array(mut a) if !a.is_empty() => a.swap_remove(0),
        o => o,
    }
}

fn busca_url(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if s.starts_with("rtsp://") => Some(s.clone()),
        Value::Array(a) => a.iter().find_map(busca_url),
        Value::Object(o) => o.values().find_map(busca_url),
        _ => None,
    }
}

fn bucle_lectura(s: &mut TcpStream, esperas: &Esperas, avisos: &impl Fn(u32)) -> String {
    loop {
        let mut c = [0u8; 16];
        if let Err(e) = s.read_exact(&mut c) {
            return e.to_string();
        }
        if &c[..4] != b"GCDH" {
            return "cabecera desconocida".into();
        }
        let u = |i: usize| u32::from_le_bytes(c[i..i + 4].try_into().unwrap());
        let (largo, tipo, estado) = (u(4) as usize, u(8), u(12));
        if largo > MAX_CUERPO {
            return format!("respuesta de {largo} bytes");
        }
        let mut crudo = vec![0; largo];
        if let Err(e) = s.read_exact(&mut crudo) {
            return e.to_string();
        }
        if (2000..3000).contains(&tipo) {
            avisos(tipo);
            continue;
        }
        let tx = esperas.lock().unwrap().as_mut().and_then(|m| m.remove(&tipo));
        if let Some(tx) = tx {
            let r = match (estado, largo) {
                (0, 0) => Ok(Value::Null),
                (0, _) => descodifica(&crudo),
                (e, _) => Err(Fallo::Rechazo(tipo, e)),
            };
            tx.try_send(r).ok();
        }
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn ficha_ida_y_vuelta() {
        let b = crea_ficha((90110, 362354), "VIARK SAT 4K");
        // Así empieza el bloque real capturado por otros: dos veces 0x5b.
        assert_eq!(&b[..2], b"[[");
        let f = lee_ficha(&b).unwrap();
        assert_eq!((f.serie.as_str(), f.modelo.as_str(), f.plataforma), ("090110362354", "VIARK SAT 4K", 140));
        assert!(f.json && !f.lleno);
        assert!(lee_ficha(&[0; 108]).is_none());
    }

    #[test]
    fn marco() {
        assert_eq!(enmarca(b"{}"), b"Start0000002End{}");
    }

    #[test]
    fn json_con_bytes_de_control() {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), Default::default());
        z.write_all(b"[{\"ServiceName\":\"\x05La 1\",\"Radio\":\"0\",\"HD\":1}]").unwrap();
        let v = primero(descodifica(&z.finish().unwrap()).unwrap());
        assert_eq!(texto(&v, "ServiceName").unwrap(), "La 1");
        assert_eq!((numero(&v, "Radio"), numero(&v, "HD")), (Some(0), Some(1)));
    }
}
