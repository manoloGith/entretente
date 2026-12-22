//! Puente para ver el Viark desde fuera de casa a través de Tailscale.
//!
//! El receptor no puede tener Tailscale y manda el vídeo por UDP, que se pierde
//! al cambiar de red. Un ordenador de casa hace de intermediario y lo lleva todo
//! por TCP. Cada conexión empieza con una línea:
//!
//! * `VIARKTV1 HOLA`: contesta en JSON quién es y sus direcciones Tailscale.
//! * `VIARKTV1 CONTROL`: a partir de ahí es el puerto 20000 del receptor.
//! * `VIARKTV1 VIDEO <url>`: contesta `OK`, `NADA` o `ERROR texto` y sigue con TS.
//!
//! Solo admite conexiones de la red local o de Tailscale, y solo llega al Viark.

use crate::registro::anota;
use crate::satip;
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const PUERTO: u16 = 25861;
const SALUDO: &str = "VIARKTV1";
const MAX_CONEXIONES: usize = 24;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Hola {
    pub serie: String,
    pub modelo: String,
    pub tailscale: Vec<String>,
}

/// El receptor al que se reenvía; lo rellena quien esté conectado a él.
pub type Destino = Arc<Mutex<Option<(IpAddr, Hola)>>>;

fn es_v4_tailscale(a: Ipv4Addr) -> bool {
    let [x, y, ..] = a.octets();
    x == 100 && (64..128).contains(&y)
}

pub fn es_tailscale(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(a) => es_v4_tailscale(a),
        IpAddr::V6(a) => a.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

fn admitida(ip: IpAddr) -> bool {
    es_tailscale(ip)
        || match ip.to_canonical() {
            IpAddr::V4(a) => a.is_private() || a.is_loopback(),
            IpAddr::V6(a) => a.is_loopback(),
        }
}

/// Direcciones de este equipo dentro de Tailscale.
pub fn mis_direcciones() -> Vec<String> {
    let v = if_addrs::get_if_addrs().unwrap_or_default();
    v.iter().map(|i| i.ip()).filter(|i| i.is_ipv4() && es_tailscale(*i)).map(|i| i.to_string()).collect()
}

/// Acepta "100.1.2.3", "mi-pc" o "mi-pc:25861".
pub fn resuelve(t: &str) -> Option<SocketAddr> {
    let t = t.trim();
    if t.is_empty() {
        return None;
    }
    if let Ok(ip) = t.parse::<IpAddr>() {
        return Some(SocketAddr::new(ip, PUERTO));
    }
    let v: Vec<_> = if t.contains(':') { t.to_socket_addrs() } else { (t, PUERTO).to_socket_addrs() }.ok()?.collect();
    v.iter().find(|a| a.is_ipv4()).or(v.first()).copied()
}

// ---------- Lado del ordenador de casa ----------

pub struct Servidor {
    para: Arc<AtomicBool>,
}

impl Servidor {
    pub fn arranca(destino: Destino) -> io::Result<Self> {
        Self::arranca_en(destino, (Ipv4Addr::UNSPECIFIED, PUERTO).into()).map(|s| s.0)
    }

    pub fn arranca_en(destino: Destino, dir: SocketAddr) -> io::Result<(Self, SocketAddr)> {
        let l = TcpListener::bind(dir)?;
        let dir = l.local_addr()?;
        l.set_nonblocking(true)?;
        let para = Arc::new(AtomicBool::new(false));
        let p = para.clone();
        let abiertas = Arc::new(AtomicUsize::new(0));
        std::thread::spawn(move || {
            while !p.load(Relaxed) {
                let Ok((s, de)) = l.accept() else {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                };
                if !admitida(de.ip()) || abiertas.load(Relaxed) >= MAX_CONEXIONES {
                    anota(format!("puente: rechazada la conexión de {}", de.ip()));
                    continue;
                }
                let (d, p, a) = (destino.clone(), p.clone(), abiertas.clone());
                a.fetch_add(1, Relaxed);
                std::thread::spawn(move || {
                    if let Err(e) = atiende(s, &d, &p) {
                        anota(format!("puente: {}: {e}", de.ip()));
                    }
                    a.fetch_sub(1, Relaxed);
                });
            }
        });
        Ok((Self { para }, dir))
    }
}

impl Drop for Servidor {
    fn drop(&mut self) {
        self.para.store(true, Relaxed);
    }
}

fn atiende(mut s: TcpStream, destino: &Destino, apaga: &Arc<AtomicBool>) -> io::Result<()> {
    s.set_nonblocking(false)?;
    s.set_nodelay(true).ok();
    s.set_read_timeout(Some(Duration::from_secs(8)))?;
    s.set_write_timeout(Some(Duration::from_secs(10)))?;
    // Byte a byte: lo que venga detrás de la línea ya es para el receptor.
    let mut linea = vec![];
    let mut b = [0u8];
    loop {
        // Quien solo prueba si el puerto está abierto se va sin decir nada.
        if s.read(&mut b)? == 0 {
            return Ok(());
        }
        if b[0] == b'\n' {
            break;
        }
        linea.push(b[0]);
        if linea.len() > 2048 {
            return Err(io::Error::other("saludo demasiado largo"));
        }
    }
    let linea = String::from_utf8_lossy(&linea).trim().to_string();
    let Some(orden) = linea.strip_prefix(SALUDO).map(str::trim) else {
        return Err(io::Error::other("saludo desconocido"));
    };
    let d = destino.lock().unwrap().clone();
    if orden == "HOLA" {
        let mut h = d.map(|d| d.1).unwrap_or_default();
        h.tailscale = mis_direcciones();
        return writeln!(s, "{}", serde_json::to_string(&h)?);
    }
    let Some((viark, _)) = d else {
        return writeln!(s, "ERROR el ordenador de casa no encuentra el Viark");
    };
    if orden == "CONTROL" {
        let r = TcpStream::connect_timeout(&(viark, crate::protocolo::PUERTO).into(), Duration::from_secs(4))?;
        r.set_nodelay(true).ok();
        writeln!(s, "OK")?;
        s.set_read_timeout(None)?;
        let (mut s2, mut r2) = (s.try_clone()?, r.try_clone()?);
        let (s3, r3, a) = (s.try_clone()?, r.try_clone()?, apaga.clone());
        let fin = Arc::new(AtomicBool::new(false));
        let f = fin.clone();
        // Corta las dos mitades al apagar el puente.
        std::thread::spawn(move || {
            while !f.load(Relaxed) && !a.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(300));
            }
            s3.shutdown(Shutdown::Both).ok();
            r3.shutdown(Shutdown::Both).ok();
        });
        let f = fin.clone();
        std::thread::spawn(move || {
            io::copy(&mut r2, &mut s2).ok();
            f.store(true, Relaxed);
        });
        let (mut a, mut b) = (s, r);
        io::copy(&mut a, &mut b).ok();
        fin.store(true, Relaxed);
        return Ok(());
    }
    if let Some(url) = orden.strip_prefix("VIDEO ") {
        // El destino lo pone el puente: no sirve para llegar a otros equipos.
        let cola = url.strip_prefix("rtsp://").and_then(|u| u.split_once('/')).map(|x| x.1).unwrap_or("");
        if !cola.starts_with('?') || cola.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return writeln!(s, "ERROR petición de vídeo no válida");
        }
        return video(s, &format!("rtsp://{viark}:554/{cola}"), apaga);
    }
    Err(io::Error::other("orden desconocida"))
}

fn video(mut s: TcpStream, url: &str, apaga: &Arc<AtomicBool>) -> io::Result<()> {
    let para = Arc::new(AtomicBool::new(false));
    // El otro extremo no manda nada: si la lectura acaba, se ha ido.
    let (mut l, p) = (s.try_clone()?, para.clone());
    l.set_read_timeout(None)?;
    std::thread::spawn(move || {
        let mut b = [0u8; 64];
        while matches!(l.read(&mut b), Ok(n) if n > 0) {}
        p.store(true, Relaxed);
    });
    // La red de fuera puede atascarse; la recepción del Viark no debe esperar.
    let (tx, rx) = sync_channel::<Vec<u8>>(4000);
    let (mut w, p) = (s.try_clone()?, para.clone());
    let escritor = std::thread::spawn(move || -> bool {
        let mut alguno = false;
        let mut junto = Vec::with_capacity(1 << 16);
        while let Ok(t) = rx.recv() {
            junto.clear();
            if !alguno {
                junto.extend(b"OK\n");
                alguno = true;
            }
            junto.extend(t);
            while junto.len() < 48 << 10 {
                let Ok(t) = rx.try_recv() else { break };
                junto.extend(t);
            }
            if w.write_all(&junto).is_err() {
                p.store(true, Relaxed);
                break;
            }
        }
        alguno
    });
    let r = satip::recibe(url, &para, |ts| {
        tx.try_send(ts.to_vec()).ok();
        if apaga.load(Relaxed) {
            para.store(true, Relaxed);
        }
    });
    drop(tx);
    let empezado = escritor.join().unwrap_or(true);
    if !empezado {
        match r {
            Err(e) if satip::es_rechazo(&e) => writeln!(s, "RECHAZO {e}").ok(),
            Err(e) => writeln!(s, "ERROR {e}").ok(),
            Ok(_) => writeln!(s, "NADA").ok(),
        };
    }
    s.shutdown(Shutdown::Both).ok();
    Ok(())
}

// ---------- Lado de la app que está fuera ----------

fn llama(dir: SocketAddr, orden: &str, espera: Duration) -> io::Result<TcpStream> {
    let mut s = TcpStream::connect_timeout(&dir, Duration::from_secs(5))?;
    s.set_nodelay(true).ok();
    s.set_read_timeout(Some(espera))?;
    s.set_write_timeout(Some(Duration::from_secs(6)))?;
    s.write_all(format!("{SALUDO} {orden}\n").as_bytes())?;
    Ok(s)
}

/// Lee la contestación sin tragarse los datos que vienen detrás.
fn contesta(s: &mut TcpStream) -> io::Result<String> {
    let mut v = vec![];
    let mut b = [0u8];
    while v.len() < 4096 {
        s.read_exact(&mut b)?;
        if b[0] == b'\n' {
            break;
        }
        v.push(b[0]);
    }
    Ok(String::from_utf8_lossy(&v).into_owned())
}

pub fn saluda(dir: SocketAddr) -> io::Result<Hola> {
    let s = llama(dir, "HOLA", Duration::from_secs(4))?;
    let mut l = String::new();
    BufReader::new(s.take(4096)).read_line(&mut l)?;
    Ok(serde_json::from_str(&l)?)
}

/// Abre un canal de control que habla directamente con el Viark.
pub fn control(dir: SocketAddr) -> io::Result<TcpStream> {
    let mut s = llama(dir, "CONTROL", Duration::from_secs(8))?;
    match contesta(&mut s)?.as_str() {
        "OK" => Ok(s),
        t => Err(io::Error::other(t.trim_start_matches("ERROR ").to_string())),
    }
}

/// Igual que [`satip::recibe`], pero a través del puente.
pub fn recibe(dir: SocketAddr, url: &str, para: &Arc<AtomicBool>, mut entrega: impl FnMut(&[u8])) -> io::Result<bool> {
    let mut s = llama(dir, &format!("VIDEO {url}"), Duration::from_secs(20))?;
    let corte = s.try_clone()?;
    let (p, fin) = (para.clone(), Arc::new(AtomicBool::new(false)));
    let f = fin.clone();
    let vigia = std::thread::spawn(move || {
        while !p.load(Relaxed) && !f.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
        }
        corte.shutdown(Shutdown::Both).ok();
    });
    let r = (|| {
        match contesta(&mut s)?.as_str() {
            "OK" => {}
            "NADA" => return Ok(false),
            t if t.starts_with("RECHAZO ") => return Err(satip::rechazo(t[8..].to_string())),
            t => return Err(io::Error::other(t.trim_start_matches("ERROR ").to_string())),
        }
        s.set_read_timeout(Some(Duration::from_secs(10)))?;
        let mut b = vec![0u8; 188 * 7 * 32];
        let mut hay = 0;
        loop {
            let n = s.read(&mut b[hay..])?;
            if n == 0 {
                return Err(io::Error::other("se ha cortado la conexión con casa"));
            }
            hay += n;
            // El TCP parte por donde quiere: se entregan paquetes TS enteros.
            let ent = hay / 188 * 188;
            if ent > 0 {
                entrega(&b[..ent]);
                b.copy_within(ent..hay, 0);
                hay -= ent;
            }
        }
    })();
    fin.store(true, Relaxed);
    vigia.join().ok();
    if para.load(Relaxed) { Ok(true) } else { r }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn quien_entra() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        for s in ["192.168.1.5", "100.101.2.3", "127.0.0.1", "fd7a:115c:a1e0::1", "::ffff:10.0.0.1"] {
            assert!(admitida(ip(s)), "{s}");
        }
        for s in ["8.8.8.8", "100.128.0.1", "2001:db8::1"] {
            assert!(!admitida(ip(s)), "{s}");
        }
        assert_eq!(resuelve("100.64.0.9").unwrap().to_string(), "100.64.0.9:25861");
        assert_eq!(resuelve("127.0.0.1:99").unwrap().port(), 99);
    }

    #[test]
    fn saludo_y_peticiones_malas() {
        let d: Destino = Default::default();
        let (_s, dir) = Servidor::arranca_en(d.clone(), "127.0.0.1:0".parse().unwrap()).unwrap();
        assert_eq!(saluda(dir).unwrap().serie, "");
        assert!(control(dir).unwrap_err().to_string().contains("no encuentra el Viark"));
        *d.lock().unwrap() = Some((ipv4(), Hola { serie: "42".into(), ..Default::default() }));
        assert_eq!(saluda(dir).unwrap().serie, "42");
        let e = recibe(dir, "rtsp://10.0.0.1/otra/cosa", &Default::default(), |_| {}).unwrap_err();
        assert!(e.to_string().contains("no válida"));
    }
    fn ipv4() -> IpAddr {
        Ipv4Addr::LOCALHOST.into()
    }
}
