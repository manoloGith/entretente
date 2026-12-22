//! Viark de mentira para desarrollar sin el aparato.
//!
//!     cargo run -p viark-nucleo --example simulador
//!
//! Necesita `ffmpeg` en el PATH y permiso para abrir el puerto 554.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use viark_nucleo::eit::{crea_seccion, empaqueta};
use viark_nucleo::epg::Programa;
use viark_nucleo::protocolo::{crea_ficha, PUERTO, PUERTO_AVISOS};

const NOMBRES: &[&str] = &[
    "Canal Norte HD", "Telesol", "Cine Azul HD", "Noticias 24", "Deporte Uno HD", "Planeta", "Clásica TV", "Infantil",
    "Cocina HD", "Viajes", "Historia HD", "Regional Sur", "Música Viva", "Documenta", "Comedia HD", "Teatro",
];
const TITULOS: &[(&str, u8, i64)] = &[
    ("Informativo", 2, 30), ("El tiempo", 2, 10), ("La casa del faro", 1, 110), ("Fútbol: resumen de la jornada", 4, 50),
    ("Rutas de montaña", 9, 55), ("Cocina de mercado", 10, 40), ("Concierto de invierno", 6, 90), ("Debate en directo", 8, 75),
    ("Dibujos animados", 5, 25), ("Magacín de tarde", 3, 120),
];
static ENCENDIDO: AtomicBool = AtomicBool::new(true);
static ACTUAL: AtomicUsize = AtomicUsize::new(0);

fn id(i: usize) -> String {
    format!("{:04}{:05}{:05}", 1 + i % 2, 10 + i % 4, 30000 + i)
}

fn canal(i: usize) -> Value {
    let base = NOMBRES[i % NOMBRES.len()];
    let radio = i % 9 == 8;
    let nombre = if i >= NOMBRES.len() { format!("{base} {}", i / NOMBRES.len() + 1) } else { base.into() };
    json!({"ServiceID": id(i), "ServiceName": if radio { format!("Radio {base}").replace(" HD", "") } else { nombre }, "ServiceIndex": i,
        "Radio": radio as u8, "HD": base.ends_with("HD") as u8, "Scramble": (i % 7 == 5) as u8, "Lock": 0,
        "VideoPID": 256, "AudioArray": [{"PID": 257}], "TTXPID": 8191, "PMTPID": 4096, "ModulationSystem": 1,
        "ModulationType": 1, "RollOff": 35, "PilotTones": 1, "Playing": (i == ACTUAL.load(Ordering::Relaxed)) as u8})
}

fn programacion(i: usize) -> Vec<Programa> {
    let mut t = viark_nucleo::ahora() / 86400 * 86400 - 3 * 3600;
    (0..60)
        .map(|k| {
            let (titulo, genero, min) = TITULOS[(k * 7 + i * 3) % TITULOS.len()];
            let p = Programa { inicio: t, fin: t + min * 60, titulo: titulo.into(), genero,
                resumen: format!("Emisión de prueba número {} generada por el simulador.", k + 1) };
            t = p.fin;
            p
        })
        .collect()
}

fn main() {
    let total: usize = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(120);
    // Con «callado» no se anuncia, como si se estuviera en otra red.
    let callado = std::env::args().any(|a| a == "callado");
    std::thread::spawn(move || {
        if callado {
            return;
        }
        let s = UdpSocket::bind("0.0.0.0:0").unwrap();
        s.set_broadcast(true).unwrap();
        loop {
            for d in ["255.255.255.255", "127.0.0.1"] {
                s.send_to(&crea_ficha((90110, 362354), "VIARK SAT 4K"), (d, PUERTO_AVISOS)).ok();
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
    std::thread::spawn(|| {
        for c in TcpListener::bind("0.0.0.0:554").expect("puerto 554").incoming().flatten() {
            std::thread::spawn(move || println!("RTSP fin: {:?}", rtsp(c)));
        }
    });
    if std::env::args().any(|a| a == "reposo") {
        ENCENDIDO.store(false, Ordering::Relaxed);
    }
    println!("simulador listo con {total} canales");
    for c in TcpListener::bind(("0.0.0.0", PUERTO)).unwrap().incoming().flatten() {
        std::thread::spawn(move || println!("control fin: {:?}", control(c, total)));
    }
}

fn responde(s: &mut TcpStream, tipo: u32, estado: u32, v: Option<Value>) -> std::io::Result<()> {
    let mut z = vec![];
    if let Some(v) = v {
        let mut e = flate2::write::ZlibEncoder::new(vec![], Default::default());
        e.write_all(v.to_string().as_bytes())?;
        z = e.finish()?;
    }
    let mut m = b"GCDH".to_vec();
    for n in [z.len() as u32, tipo, estado] {
        m.extend(n.to_le_bytes());
    }
    m.extend(z);
    s.write_all(&m)
}

fn control(mut s: TcpStream, total: usize) -> std::io::Result<()> {
    loop {
        let mut c = [0u8; 15];
        s.read_exact(&mut c)?;
        assert_eq!((&c[..5], &c[12..]), (&b"Start"[..], &b"End"[..]));
        let mut b = vec![0; std::str::from_utf8(&c[5..12]).unwrap().parse().unwrap()];
        s.read_exact(&mut b)?;
        if b.starts_with(b"<?xml") {
            assert!(String::from_utf8_lossy(&b).contains("<uuid>"));
            s.write_all(&crea_ficha((90110, 362354), "VIARK SAT 4K"))?;
            continue;
        }
        assert!(!b.contains(&b' '), "el receptor real rechaza JSON con espacios");
        let v: Value = serde_json::from_slice(&b)?;
        let n = |c: &str| v[c].as_str().unwrap().parse::<usize>().unwrap();
        let r = n("request") as u32;
        match r {
            0 => responde(&mut s, r, 0, Some((n("FromIndex")..=n("ToIndex")).map(canal).collect()))?,
            3 => responde(&mut s, r, 0, Some(json!([{"Data": id(ACTUAL.load(Ordering::Relaxed))}])))?,
            14 => responde(&mut s, r, 1, None)?,
            15 => responde(&mut s, r, 0, Some(json!([{"ProductName": "VIARK SAT 4K", "SoftwareVersion": "1.32", "ChannelNum": total.to_string(), "PowerMode": ENCENDIDO.load(Ordering::Relaxed) as u8}])))?,
            22 => responde(&mut s, r, 0, Some(json!([{"SatIndex": 1, "SatName": "Astra 19.2E"}, {"SatIndex": 2, "SatName": "Hispasat 30W"}])))?,
            24 => responde(&mut s, r, 0, Some((0..4).map(|k| json!({"TPIndex": 10 + k, "SatIndex": 1 + k % 2, "Freq": 10700 + k * 40, "POL": k % 2, "SR": 22000, "FEC": "56"})).collect()))?,
            1000 => {
                let p = v["array"][0]["ProgramId"].as_str().unwrap();
                ACTUAL.store((0..total).find(|i| id(*i) == p).unwrap_or(0), Ordering::Relaxed);
                responde(&mut s, r, 0, None)?;
                responde(&mut s, 2001, 0, None)?;
            }
            1041 => {
                println!("orden de encender o apagar");
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_secs(3));
                    ENCENDIDO.fetch_xor(true, Ordering::Relaxed);
                });
                responde(&mut s, r, 0, None)?;
            }
            1040 => {
                println!("tecla {}", v["array"][0]["KeyValue"]);
                responde(&mut s, r, 0, None)?
            }
            _ => responde(&mut s, r, 0, None)?,
        }
    }
}

fn rtsp(s: TcpStream) -> std::io::Result<()> {
    let ip = s.peer_addr()?.ip();
    let mut w = s.try_clone()?;
    let mut l = BufReader::new(s).lines();
    let para = Arc::new(AtomicBool::new(false));
    let (mut prog, mut puerto) = (0usize, 0u16);
    let mut salida = None;
    let mut con_guia = false;
    let r = (|| loop {
        let mut cab = vec![];
        loop {
            match l.next() {
                None => return Ok(()),
                Some(x) => match x? {
                    x if x.is_empty() => break,
                    x => cab.push(x),
                },
            }
        }
        println!("{}", cab[0]);
        let campo = |c: &str| cab.iter().find_map(|l| l.strip_prefix(c)).unwrap_or("").to_string();
        // Como el receptor real: con un solo sintonizador, lo que va en otra
        // frecuencia se rechaza (vertical) o se acepta sin mandar nada (horizontal).
        let play = cab[0].starts_with("PLAY");
        let otra = prog % 4 != ACTUAL.load(Ordering::Relaxed) % 4;
        // El canal 5, además, no admite el PID 18.
        let caprichoso = play && ((prog == 4 && con_guia) || (otra && prog % 2 == 1));
        if caprichoso {
            write!(w, "RTSP/1.0 907 Ali Rtsp reqeuset Server response\r\nCSeq: {}\r\n\r\n", campo("CSeq:").trim())?;
            continue;
        }
        let mut extra = String::new();
        if cab[0].starts_with("SETUP") {
            let num = |t: &str, k: &str| t.split(k).nth(1).and_then(|p| p.split(|c: char| !c.is_ascii_digit()).next()).and_then(|p| p.parse().ok());
            con_guia = cab[0].contains(",18 ");
            prog = num(&cab[0], "prognumber=").unwrap_or(30000usize) - 30000;
            puerto = num(&campo("Transport:"), "client_port=").unwrap_or(0usize) as u16;
            let u = UdpSocket::bind("0.0.0.0:5004").or_else(|_| UdpSocket::bind("0.0.0.0:0"))?;
            let sp = u.local_addr()?.port();
            salida = Some(u);
            extra = format!("Session: 12345678;timeout=30\r\ncom.ses.streamID: 1\r\nTransport: RTP/AVP;unicast;client_port={puerto}-{};server_port={sp}-{}\r\n", puerto + 1, sp + 1);
        } else if play && !otra {
            let p = para.clone();
            let u = salida.take().unwrap();
            std::thread::spawn(move || emite(u, (ip, puerto).into(), prog, p));
        }
        if !ENCENDIDO.load(Ordering::Relaxed) {
            write!(w, "RTSP/1.0 503 Service Unavailable\r\nCSeq: {}\r\n\r\n", campo("CSeq:").trim())?;
            continue;
        }
        write!(w, "RTSP/1.0 200 OK\r\nCSeq: {}\r\n{extra}\r\n", campo("CSeq:").trim())?;
        if cab[0].starts_with("TEARDOWN") {
            return Ok(());
        }
    })();
    para.store(true, Ordering::Relaxed);
    r
}

fn emite(u: UdpSocket, mut a_donde: SocketAddr, i: usize, para: Arc<AtomicBool>) {
    // Si hay NAT por medio (un emulador), vale la dirección del primer paquete.
    u.set_read_timeout(Some(Duration::from_millis(300))).ok();
    if let Ok((_, de)) = u.recv_from(&mut [0; 64]) {
        a_donde = de;
    }
    let audio = format!("sine=frequency={}:sample_rate=48000", 300 + i * 40 % 500);
    let tam = if i % 3 == 1 { "720x576" } else { "1280x720" };
    let video = format!("testsrc2=size={tam}:rate=25");
    let mut a: Vec<&str> = vec!["-loglevel", "error", "-re"];
    if i % 9 != 8 {
        a.extend(["-f", "lavfi", "-i", &video]);
    }
    a.extend(["-f", "lavfi", "-i", &audio]);
    a.extend(match i % 3 {
        // SD entrelazada como la de satélite, HD en H.264 y HEVC.
        1 => ["-c:v", "mpeg2video", "-flags", "+ildct+ilme", "-top", "1", "-aspect", "16:9", "-c:a", "mp2"].to_vec(),
        2 => ["-c:v", "libx265", "-x265-params", "log-level=none", "-preset", "ultrafast", "-c:a", "ac3"].to_vec(),
        _ => ["-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-c:a", "aac"].to_vec(),
    });
    let (tsid, sid) = ((100 + i % 4) as u16, (30000 + i) as u16);
    let (t, s) = (tsid.to_string(), sid.to_string());
    a.extend(["-g", "25", "-b:v", "3M", "-f", "mpegts", "-mpegts_transport_stream_id", &t, "-mpegts_service_id", &s, "pipe:1"]);
    let mut f = Command::new("ffmpeg").args(a).stdout(Stdio::piped()).stdin(Stdio::null()).spawn().unwrap();
    let mut o = f.stdout.take().unwrap();
    let (mut sec, mut cc, mut b) = (0u16, 0u8, [0u8; 1316]);
    let mut guia: Option<Instant> = None;
    let mut manda = |d: &[u8]| {
        for t in d.chunks(1316) {
            let mut p = vec![0x80, 33];
            p.extend(sec.to_be_bytes());
            p.extend([0; 8]);
            p.extend(t);
            sec = sec.wrapping_add(1);
            u.send_to(&p, a_donde).ok();
        }
    };
    while !para.load(Ordering::Relaxed) && o.read_exact(&mut b).is_ok() {
        manda(&b);
        if guia.is_none_or(|g| g.elapsed() > Duration::from_secs(3)) {
            guia = Some(Instant::now());
            // Guía de todos los canales del mismo transpondedor.
            for k in (i % 4..120).step_by(4) {
                for (n, ps) in programacion(k).chunks(4).enumerate() {
                    manda(&empaqueta(18, &crea_seccion(0x50, tsid, (30000 + k) as u16, n as u8, ps), &mut cc));
                }
            }
        }
    }
    f.kill().ok();
    f.wait().ok();
}
