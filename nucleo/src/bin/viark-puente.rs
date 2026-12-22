//! Puente sin ventana, para un equipo que esté siempre encendido en casa
//! (un PC, una Raspberry Pi, un NAS). Encuentra el Viark él solo.
//!
//!     viark-puente [IP del Viark]

use std::net::{IpAddr, SocketAddr, TcpStream};
use std::time::Duration;
use viark_nucleo::protocolo::PUERTO;
use viark_nucleo::puente::{mis_direcciones, Destino, Hola, Servidor};
use viark_nucleo::{buscar, registro::anota};

fn main() {
    let fija: Option<IpAddr> = std::env::args().nth(1).and_then(|a| a.parse().ok());
    let destino: Destino = Default::default();
    let _s = Servidor::arranca(destino.clone()).unwrap_or_else(|e| {
        eprintln!("No se puede abrir el puente (¿ya hay otro en marcha?): {e}");
        std::process::exit(1);
    });
    match mis_direcciones().first() {
        Some(d) => anota(format!("dirección para la app fuera de casa: {d}")),
        None => anota("este equipo no tiene Tailscale activo; de momento solo sirve dentro de casa"),
    }
    loop {
        let actual = destino.lock().unwrap().as_ref().map(|d| d.0);
        let vive = actual.is_some_and(|ip| {
            TcpStream::connect_timeout(&SocketAddr::new(ip, PUERTO), Duration::from_secs(3)).is_ok()
        });
        if !vive {
            let h = match fija {
                Some(ip) => vec![buscar::Hallado { ip, ficha: None }],
                None => buscar::busca(Duration::from_secs(10), |h| h.ficha.is_some()),
            };
            if let Some(h) = h.into_iter().next() {
                anota(format!("Viark en {}", h.ip));
                let q = h.ficha.map(|f| Hola { serie: f.serie, modelo: f.modelo, ..Default::default() }).unwrap_or_default();
                *destino.lock().unwrap() = Some((h.ip, q));
            }
        }
        std::thread::sleep(Duration::from_secs(if vive { 60 } else { 10 }));
    }
}
