//! Encuentra el Viark en la red local sin preguntar nada.
//!
//! El receptor emite su ficha por UDP 25860. Muchos móviles y cortafuegos
//! descartan ese aviso, así que a la vez se prueba el puerto de control en los
//! equipos de la propia subred.

use crate::protocolo::{lee_ficha, Ficha, LARGO_FICHA, PUERTO, PUERTO_AVISOS};
use crate::registro::anota;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct Hallado {
    pub ip: IpAddr,
    /// Falta cuando solo se ha visto el puerto abierto.
    pub ficha: Option<Ficha>,
}

/// Direcciones IPv4 privadas de este equipo.
pub fn redes_propias() -> Vec<Ipv4Addr> {
    let mut v: Vec<Ipv4Addr> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| match i.ip() {
            IpAddr::V4(a) if a.is_private() => Some(a),
            _ => None,
        })
        .collect();
    if v.is_empty() {
        // No se envía nada: solo sirve para saber por qué interfaz saldría.
        if let Ok(s) = UdpSocket::bind("0.0.0.0:0") {
            if s.connect("192.168.1.1:9").is_ok() {
                if let Ok(SocketAddr::V4(a)) = s.local_addr() {
                    if a.ip().is_private() {
                        v.push(*a.ip());
                    }
                }
            }
        }
    }
    v
}

/// Busca durante `plazo` como mucho y devuelve lo encontrado.
///
/// Para antes si aparece un receptor que cumpla `vale`.
pub fn busca(plazo: Duration, vale: impl Fn(&Hallado) -> bool) -> Vec<Hallado> {
    let fin = Instant::now() + plazo;
    let hallados: Arc<Mutex<HashMap<IpAddr, Hallado>>> = Default::default();
    let basta = Arc::new(AtomicBool::new(false));
    let mut hilos = vec![];

    match UdpSocket::bind(("0.0.0.0", PUERTO_AVISOS)) {
        Ok(s) => {
            s.set_read_timeout(Some(Duration::from_millis(250))).ok();
            let (h, b) = (hallados.clone(), basta.clone());
            hilos.push(std::thread::spawn(move || {
                let mut buf = [0u8; 512];
                while !b.load(Ordering::Relaxed) && Instant::now() < fin {
                    let Ok((n, de)) = s.recv_from(&mut buf) else { continue };
                    if n != LARGO_FICHA {
                        continue;
                    }
                    if let Some(f) = lee_ficha(&buf[..n]) {
                        let x = Hallado { ip: de.ip(), ficha: Some(f) };
                        h.lock().unwrap().insert(de.ip(), x);
                    }
                }
            }));
        }
        Err(e) => anota(format!("no se pueden escuchar los avisos: {e}")),
    }

    let propias = redes_propias();
    let mut dirs: Vec<Ipv4Addr> = vec![];
    for p in &propias {
        let [a, b, c, _] = p.octets();
        dirs.extend((1..255).map(|d| Ipv4Addr::new(a, b, c, d)).filter(|d| d != p));
    }
    dirs.sort();
    dirs.dedup();
    let dirs = Arc::new(dirs);
    let sig = Arc::new(AtomicUsize::new(0));
    for _ in 0..48.min(dirs.len()) {
        let (d, i, h, b) = (dirs.clone(), sig.clone(), hallados.clone(), basta.clone());
        hilos.push(std::thread::spawn(move || {
            while !b.load(Ordering::Relaxed) && Instant::now() < fin {
                let Some(ip) = d.get(i.fetch_add(1, Ordering::Relaxed)) else { return };
                let dir = SocketAddr::from((*ip, PUERTO));
                if TcpStream::connect_timeout(&dir, Duration::from_millis(500)).is_ok() {
                    let ip = IpAddr::V4(*ip);
                    h.lock().unwrap().entry(ip).or_insert(Hallado { ip, ficha: None });
                }
            }
        }));
    }

    while Instant::now() < fin {
        std::thread::sleep(Duration::from_millis(80));
        if hallados.lock().unwrap().values().any(&vale) {
            break;
        }
        let repasado = sig.load(Ordering::Relaxed) >= dirs.len() + 48.min(dirs.len());
        if repasado && !hallados.lock().unwrap().is_empty() {
            break;
        }
    }
    basta.store(true, Ordering::Relaxed);
    for h in hilos {
        h.join().ok();
    }
    let mut v: Vec<_> = hallados.lock().unwrap().values().cloned().collect();
    // Primero los que se han identificado.
    v.sort_by_key(|h| (h.ficha.is_none(), h.ip));
    anota(format!("búsqueda en {propias:?}: {:?}", v.iter().map(|h| h.ip).collect::<Vec<_>>()));
    v
}

/// Ordenadores de la red local que hacen de puente (ver [`crate::puente`]).
pub fn busca_puentes() -> Vec<crate::puente::Hola> {
    let mut dirs: Vec<Ipv4Addr> = vec![Ipv4Addr::LOCALHOST];
    for p in redes_propias() {
        let [a, b, c, _] = p.octets();
        dirs.extend((1..255).map(|d| Ipv4Addr::new(a, b, c, d)));
    }
    let sig = AtomicUsize::new(0);
    let v = Mutex::new(vec![]);
    std::thread::scope(|s| {
        for _ in 0..32 {
            s.spawn(|| {
                while let Some(ip) = dirs.get(sig.fetch_add(1, Ordering::Relaxed)) {
                    let dir = SocketAddr::from((*ip, crate::puente::PUERTO));
                    if TcpStream::connect_timeout(&dir, Duration::from_millis(500)).is_ok() {
                        if let Ok(h) = crate::puente::saluda(dir) {
                            v.lock().unwrap().push(h);
                        }
                    }
                }
            });
        }
    });
    v.into_inner().unwrap()
}
