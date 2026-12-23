//! Recepción de vídeo: RTSP para pedirlo y RTP sobre UDP para recibirlo.

use crate::registro::anota;
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn mal(t: impl Into<String>) -> io::Error {
    io::Error::other(t.into())
}

/// El receptor entendió la petición pero no la acepta: vale la pena pedirlo de otra forma.
pub fn rechazo(t: String) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, t)
}
pub fn es_rechazo(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::PermissionDenied
}

struct Rtsp {
    s: TcpStream,
    resto: Vec<u8>,
    cseq: u32,
    sesion: Option<String>,
}

impl Rtsp {
    fn pide(&mut self, metodo: &str, url: &str, extra: &str) -> io::Result<HashMap<String, String>> {
        self.cseq += 1;
        let sesion = self.sesion.as_ref().map(|s| format!("Session: {s}\r\n")).unwrap_or_default();
        let p = format!("{metodo} {url} RTSP/1.0\r\nCSeq: {}\r\nUser-Agent: ViarkTV\r\n{sesion}{extra}\r\n", self.cseq);
        self.s.write_all(p.as_bytes())?;
        loop {
            while !self.resto.windows(4).any(|w| w == b"\r\n\r\n") {
                self.lee_mas()?;
            }
            let fin = self.resto.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
            let cab = String::from_utf8_lossy(&self.resto[..fin]).into_owned();
            self.resto.drain(..fin + 4);
            let mut lineas = cab.split("\r\n");
            let estado = lineas.next().unwrap_or("").trim().to_string();
            let campos: HashMap<String, String> = lineas
                .filter_map(|l| l.split_once(':'))
                .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
                .collect();
            let largo: usize = campos.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
            if largo > 65536 {
                return Err(mal("respuesta RTSP demasiado grande"));
            }
            while self.resto.len() < largo {
                self.lee_mas()?;
            }
            self.resto.drain(..largo);
            if campos.get("cseq").and_then(|c| c.parse::<u32>().ok()).is_some_and(|c| c != self.cseq) {
                continue; // contestación tardía a una petición anterior
            }
            if estado.split(' ').nth(1) != Some("200") {
                let t = format!("el Viark contestó «{estado}» a {metodo}");
                anota(t.clone());
                return Err(rechazo(t));
            }
            return Ok(campos);
        }
    }

    fn lee_mas(&mut self) -> io::Result<()> {
        let mut b = [0u8; 4096];
        let n = self.s.read(&mut b)?;
        if n == 0 {
            return Err(mal("el Viark cerró la conexión de vídeo"));
        }
        self.resto.extend_from_slice(&b[..n]);
        if self.resto.len() > 1 << 17 {
            return Err(mal("respuesta RTSP demasiado grande"));
        }
        Ok(())
    }
}

/// RTP exige un puerto par y el siguiente libre para RTCP.
fn pareja_udp() -> io::Result<(UdpSocket, UdpSocket, u16)> {
    for _ in 0..60 {
        let a = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        let p = a.local_addr()?.port();
        if p % 2 == 0 {
            if let Ok(b) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, p + 1)) {
                return Ok((a, b, p));
            }
        }
    }
    Err(mal("no hay puertos UDP libres"))
}

/// Quita la cabecera RTP y devuelve los paquetes TS.
pub fn carga_rtp(p: &[u8]) -> Option<&[u8]> {
    if p.len() < 12 || p[0] >> 6 != 2 {
        return None;
    }
    let mut ini = 12 + (p[0] & 15) as usize * 4;
    if p[0] & 0x10 != 0 {
        let l = u16::from_be_bytes([*p.get(ini + 2)?, *p.get(ini + 3)?]) as usize;
        ini += 4 + l * 4;
    }
    let mut fin = p.len();
    if p[0] & 0x20 != 0 {
        fin = fin.checked_sub(p[fin - 1] as usize)?;
    }
    let c = p.get(ini..fin)?;
    (c.len() >= 188 && c[0] == 0x47).then_some(&c[..c.len() / 188 * 188])
}

fn escucha(s: &UdpSocket, ip: IpAddr, fin: &AtomicBool, perdidos: &AtomicU64, tx: SyncSender<Vec<u8>>) {
    let mut buf = vec![0u8; 65536];
    let mut espera: Option<u16> = None;
    while !fin.load(Ordering::Relaxed) {
        match s.recv_from(&mut buf) {
            Ok((n, de)) if de.ip() == ip => {
                let Some(ts) = carga_rtp(&buf[..n]) else { continue };
                let sec = u16::from_be_bytes([buf[2], buf[3]]);
                let salto = espera.map(|e| sec.wrapping_sub(e)).unwrap_or(0);
                if salto < 1000 {
                    perdidos.fetch_add(salto as u64, Ordering::Relaxed);
                }
                espera = Some(sec.wrapping_add(1));
                tx.try_send(ts.to_vec()).ok();
            }
            Ok(_) => {}
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::ConnectionReset) => {}
            Err(_) => return,
        }
    }
}

/// Recibe el canal y entrega trozos de TS hasta que `para` se active.
///
/// Devuelve Ok(false) si el Viark aceptó la petición pero no mandó nada.
pub fn recibe(url: &str, para: &Arc<AtomicBool>, mut entrega: impl FnMut(&[u8])) -> io::Result<bool> {
    let destino = url
        .strip_prefix("rtsp://")
        .and_then(|r| r.split(['/', '?']).next())
        .ok_or_else(|| mal("dirección de vídeo no válida"))?;
    let (host, puerto) = destino.split_once(':').unwrap_or((destino, "554"));
    let ip: IpAddr = host.parse().map_err(|_| mal("dirección de vídeo no válida"))?;
    let puerto: u16 = puerto.parse().map_err(|_| mal("dirección de vídeo no válida"))?;
    let s = TcpStream::connect_timeout(&SocketAddr::new(ip, puerto), Duration::from_secs(4))?;
    s.set_read_timeout(Some(Duration::from_secs(6)))?;
    s.set_write_timeout(Some(Duration::from_secs(4)))?;
    s.set_nodelay(true).ok();
    let (rtp, rtcp, local) = pareja_udp()?;
    rtp.set_read_timeout(Some(Duration::from_millis(200)))?;
    socket2::SockRef::from(&rtp).set_recv_buffer_size(4 << 20).ok();
    let mut r = Rtsp { s, resto: vec![], cseq: 0, sesion: None };

    anota(format!("RTSP SETUP {url}"));
    let c = r.pide("SETUP", url, &format!("Transport: RTP/AVP/UDP;unicast;client_port={local}-{}\r\n", local + 1))?;
    anota(format!("RTSP SETUP 200 OK: {c:?}"));
    let sesion = c.get("session").cloned().ok_or_else(|| mal("el Viark no abrió sesión de vídeo"))?;
    let plazo = sesion
        .split("timeout=")
        .nth(1)
        .and_then(|t| t.trim().parse::<u64>().ok())
        .unwrap_or(30)
        .clamp(6, 60);
    r.sesion = sesion.split(';').next().map(|s| s.trim().to_string());
    let control = match c.get("com.ses.streamid") {
        Some(id) => format!("rtsp://{ip}:{puerto}/stream={id}"),
        None => url.to_string(),
    };
    // Engancharse a la frecuencia puede llevarle varios segundos.
    r.s.set_read_timeout(Some(Duration::from_secs(12)))?;
    anota(format!("RTSP PLAY {control}"));
    if let Err(e) = r.pide("PLAY", &control, "") {
        // Sin despedirse, la sesión fallida seguiría ocupando el sintonizador.
        r.s.set_read_timeout(Some(Duration::from_millis(1200))).ok();
        r.pide("TEARDOWN", &control, "").ok();
        return Err(e);
    } else {
        anota("RTSP PLAY: 200 OK");
    }
    // Un paquete de salida abre el paso en cortafuegos como el de Windows.
    let servidor: Option<u16> = c
        .get("transport")
        .and_then(|t| t.split("server_port=").nth(1))
        .and_then(|t| t.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|t| t.parse().ok());
    if let Some(p) = servidor {
        rtp.send_to(&[0x80, 0, 0, 0], (ip, p)).ok();
        rtcp.send_to(&[0x80, 201, 0, 1, 0, 0, 0, 0], (ip, p.saturating_add(1))).ok();
    }

    r.s.set_read_timeout(Some(Duration::from_secs(6)))?;
    // La recepción va en su propio hilo: si quien consume se entretiene, no se
    // pierden paquetes, que en pantalla se verían como bloques.
    let fin = AtomicBool::new(false);
    let perdidos = AtomicU64::new(0);
    let resultado = std::thread::scope(|sc| {
        let (tx, rx) = sync_channel::<Vec<u8>>(8000);
        let (fin, perdidos, rtp) = (&fin, &perdidos, &rtp);
        sc.spawn(move || escucha(rtp, ip, fin, perdidos, tx));
        let mut ultimo = Instant::now();
        let mut latido = Instant::now();
        let mut alguno = false;
        let resultado = loop {
            if para.load(Ordering::Relaxed) {
                break Ok(alguno);
            }
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(ts) => {
                    alguno = true;
                    ultimo = Instant::now();
                    entrega(&ts);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break Err(mal("fallo al recibir de la red")),
            }
            if ultimo.elapsed() > Duration::from_secs(if alguno { 8 } else { 6 }) {
                break if alguno { Err(mal("se ha cortado la señal")) } else { Ok(false) };
            }
            if latido.elapsed() > Duration::from_secs(plazo / 2) {
                latido = Instant::now();
                // Sin esto el receptor corta a los 40 segundos.
                match r.pide("OPTIONS", "*", "") {
                    Err(e) if !es_rechazo(&e) => break Err(e),
                    _ => {}
                }
            }
        };
        fin.store(true, Ordering::Relaxed);
        resultado
    });
    let n = perdidos.load(Ordering::Relaxed);
    if n > 0 {
        anota(format!("paquetes de vídeo perdidos en la red: {n}"));
    }
    r.s.set_read_timeout(Some(Duration::from_millis(1200))).ok();
    r.pide("TEARDOWN", &control, "").ok();
    resultado
}

#[cfg(test)]
mod pruebas {
    use super::*;
    #[test]
    fn rtp() {
        let mut p = vec![0x80, 33, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0];
        p.extend([0x47; 376]);
        assert_eq!(carga_rtp(&p).unwrap().len(), 376);
        p[0] = 0xb0; // extensión y relleno
        p.splice(12..12, [0, 0, 0, 1, 9, 9, 9, 9]);
        p.extend([0, 0, 3]);
        assert_eq!(carga_rtp(&p).unwrap().len(), 376);
        assert!(carga_rtp(&p[..15]).is_none());
        assert!(carga_rtp(b"hola").is_none());
    }
}
