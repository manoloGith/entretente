//! Canales tal como los usa la aplicación.

use crate::protocolo::{numero, texto};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Canal {
    /// `ServiceID`: 4 cifras de satélite, 5 de transpondedor y 5 de programa.
    pub id: String,
    pub numero: u32,
    pub nombre: String,
    pub radio: bool,
    pub hd: bool,
    pub codificado: bool,
    pub bloqueado: bool,
    #[serde(default)]
    pub pid_video: u16,
    #[serde(default)]
    pub pids_audio: Vec<u16>,
    #[serde(default)]
    pub pid_ttx: u16,
    /// 0 si no lleva subtítulos.
    #[serde(default)]
    pub pid_sub: u16,
    #[serde(default)]
    pub pid_pmt: u16,
    #[serde(default)]
    pub s2: bool,
    #[serde(default)]
    pub psk8: bool,
    #[serde(default)]
    pub rolloff: u16,
    #[serde(default)]
    pub pilotos: bool,
}

impl Canal {
    pub fn de_json(v: &Value) -> Option<Canal> {
        let id = texto(v, "ServiceID").filter(|s| !s.is_empty())?;
        let pid = |c: &str| numero(v, c).filter(|p| (0..8192).contains(p)).unwrap_or(8191) as u16;
        let audios = v
            .get("AudioArray")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| numero(x, "PID"))
                    .filter(|p| (1..8191).contains(p))
                    .map(|p| p as u16)
                    .collect()
            })
            .unwrap_or_default();
        let si = |c: &str| numero(v, c).unwrap_or(0) != 0;
        Some(Canal {
            numero: numero(v, "ServiceIndex").unwrap_or(0).max(0) as u32 + 1,
            nombre: texto(v, "ServiceName").filter(|n| !n.is_empty()).unwrap_or_else(|| "Sin nombre".into()),
            radio: si("Radio"),
            hd: si("HD"),
            codificado: si("Scramble"),
            bloqueado: si("Lock") || si("Locked"),
            pid_video: pid("VideoPID"),
            pids_audio: audios,
            pid_ttx: pid("TTXPID"),
            pid_sub: v
                .get("SubtArray")
                .and_then(|a| a.get(0))
                .and_then(|x| numero(x, "PID"))
                .filter(|p| (1..8191).contains(p))
                .unwrap_or(0) as u16,
            pid_pmt: pid("PMTPID"),
            // Si el firmware no lo dice, lo que pone la app oficial.
            s2: numero(v, "ModulationSystem") != Some(0),
            psk8: numero(v, "ModulationType") != Some(0),
            // Unos firmwares dan el valor y otros su posición en la norma DVB-S2.
            rolloff: match numero(v, "RollOff") {
                Some(1 | 25) => 25,
                Some(2 | 20) => 20,
                _ => 35,
            },
            pilotos: numero(v, "PilotTones") != Some(0),
            id,
        })
    }

    /// ¿Van los dos canales en la misma frecuencia?
    pub fn junto_a(&self, otro: &Canal) -> bool {
        (self.satelite(), self.transpondedor()) == (otro.satelite(), otro.transpondedor())
    }

    fn trozo(&self, a: usize, b: usize) -> Option<u32> {
        (self.id.len() == 14).then(|| self.id.get(a..b)?.parse().ok()).flatten()
    }
    pub fn satelite(&self) -> u32 {
        self.trozo(0, 4).unwrap_or(0)
    }
    pub fn transpondedor(&self) -> u32 {
        self.trozo(4, 9).unwrap_or(0)
    }
    /// `service_id` DVB: la clave con la que la guía nombra al canal.
    pub fn programa(&self) -> u16 {
        self.trozo(9, 14).unwrap_or(0) as u16
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Transpondedor {
    pub indice: u32,
    pub sat: u32,
    pub frecuencia: u32,
    pub vertical: bool,
    pub sr: u32,
    pub fec: String,
}

impl Transpondedor {
    pub fn de_json(v: &Value) -> Option<Self> {
        Some(Self {
            indice: numero(v, "TPIndex")? as u32,
            sat: numero(v, "SatIndex")? as u32,
            frecuencia: numero(v, "Freq")? as u32,
            vertical: numero(v, "POL").unwrap_or(0) != 0,
            sr: numero(v, "SR")? as u32,
            fec: texto(v, "FEC").unwrap_or_default(),
        })
    }
}

pub fn satelites(v: &[Value]) -> HashMap<u32, String> {
    v.iter()
        .filter_map(|s| Some((numero(s, "SatIndex")? as u32, texto(s, "SatName")?)))
        .collect()
}

/// Maneras de pedir un canal, de la más completa a la más conservadora.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Forma {
    /// Como la app oficial, más el PID 18, por donde llega la guía.
    ConGuia,
    /// Exactamente como la app oficial.
    Oficial,
    /// Igual, pero con los datos de modulación habituales.
    Generica,
}

/// Dirección SAT>IP con los parámetros propios del servidor de estos receptores.
pub fn url_satip(ip: &str, c: &Canal, t: &Transpondedor, f: Forma) -> String {
    let lista = |v: &[u16]| v.iter().map(u16::to_string).collect::<Vec<_>>().join(",");
    let audios = if c.pids_audio.is_empty() { vec![8191] } else { c.pids_audio.clone() };
    let mut pids = vec![c.pid_video];
    pids.extend(&audios);
    pids.extend([c.pid_ttx, c.pid_sub, 0, c.pid_pmt]);
    if f == Forma::ConGuia {
        pids.push(18);
    }
    let mut vistos = std::collections::HashSet::new();
    pids.retain(|p| vistos.insert(*p));
    let g = f == Forma::Generica;
    format!(
        "rtsp://{ip}:554/?alisatid={}&freq={}&pol={}&msys={}&mtype={}&ro={:.2}&plts={}&sr={}&fec={}&camode={}&vpid={}&apid={}&ttxpid={}&subtpid={}&pmt={}&prognumber={}&pids={}",
        t.sat,
        t.frecuencia,
        if t.vertical { "v" } else { "h" },
        if c.s2 || g { "dvbs2" } else { "dvbs" },
        if c.psk8 || g { "8psk" } else { "qpsk" },
        if g { 35 } else { c.rolloff } as f32 / 100.0,
        if c.pilotos || g { "on" } else { "off" },
        t.sr,
        t.fec,
        // La app oficial repite aquí la marca que trae el propio canal.
        c.codificado as u8,
        c.pid_video,
        lista(&audios),
        c.pid_ttx,
        c.pid_sub,
        c.pid_pmt,
        c.programa(),
        lista(&pids),
    )
}

/// Cuenta paquetes de los PID de audio/vídeo del canal y cuántos llevan
/// scrambling_control válido (10 o 11). No usa PSI, EPG ni otros PID.
pub fn cuenta_cifrados(ts: &[u8], pids_av: &[u16]) -> (u32, u32) {
    if pids_av.is_empty() {
        return (0, 0);
    }
    ts.chunks_exact(188).filter(|p| p[0] == 0x47 && p[1] & 0x80 == 0)
        .fold((0, 0), |(n, c), p| {
            let pid = (u16::from(p[1] & 0x1f) << 8) | u16::from(p[2]);
            let control = (p[3] >> 4) & 0x03;
            // Solo cuentan paquetes con payload; 00 es inválido y 10 es adaptación.
            if !pids_av.contains(&pid) || (control != 1 && control != 3) {
                return (n, c);
            }
            let scrambling = p[3] >> 6;
            (n + 1, c + if scrambling == 2 || scrambling == 3 { 1 } else { 0 })
        })
}

#[cfg(test)]
mod pruebas {
    use super::*;
    use serde_json::json;

    #[test]
    fn cifrado_solo_cuenta_pid_av_y_bits_validos() {
        let mut ts = Vec::new();
        let mut paquete = |pid: u16, scrambling: u8, control: u8| {
            let mut p = vec![0xff; 188];
            p[0] = 0x47;
            p[1] = ((pid >> 8) as u8) & 0x1f;
            p[2] = pid as u8;
            p[3] = (scrambling << 6) | (control << 4);
            ts.extend_from_slice(&p);
        };
        paquete(256, 0, 1); // vídeo libre
        paquete(256, 2, 1); // vídeo cifrado
        paquete(257, 3, 3); // audio cifrado
        paquete(258, 3, 1); // otro servicio: ignorado
        paquete(256, 1, 1); // valor reservado: no es cifrado
        paquete(256, 3, 2); // solo adaptación: sin payload
        paquete(256, 2, 0); // cabecera inválida
        assert_eq!(cuenta_cifrados(&ts, &[256, 257]), (4, 2));
    }

    #[test]
    fn cifrado_ignora_paquetes_corruptos_y_pid_vacios() {
        let mut p = vec![0xff; 188];
        p[0] = 0x47;
        p[1] = 0x01;
        p[2] = 0x00; // PID 256
        p[3] = 0x90; // payload + scrambling 10
        let mut ts = p.clone();
        p[0] = 0x46;
        ts.extend_from_slice(&p);
        p[0] = 0x47;
        p[1] |= 0x80; // transport_error_indicator
        ts.extend_from_slice(&p);
        assert_eq!(cuenta_cifrados(&ts, &[256]), (1, 1));
        assert_eq!(cuenta_cifrados(&ts, &[]), (0, 0));
    }

    #[test]
    fn canal_y_url() {
        let c = Canal::de_json(&json!({"ServiceID":"00010013430850","ServiceName":"La 1 HD","ServiceIndex":0,"Radio":0,
            "HD":1,"Scramble":0,"VideoPID":"160","AudioArray":[{"PID":80},{"PID":"82"}],"TTXPID":8191,"PMTPID":110,
            "ModulationSystem":1,"ModulationType":1,"RollOff":35,"PilotTones":1}))
        .unwrap();
        assert_eq!((c.satelite(), c.transpondedor(), c.programa(), c.numero), (1, 134, 30850, 1));
        let t = Transpondedor::de_json(&json!({"TPIndex":134,"SatIndex":"1","Freq":11222,"POL":1,"SR":29700,"FEC":"23"})).unwrap();
        let u = url_satip("192.168.1.9", &c, &t, Forma::ConGuia);
        assert!(u.contains("alisatid=1&freq=11222&pol=v&msys=dvbs2&mtype=8psk&ro=0.35&plts=on&sr=29700&fec=23&camode=0"), "{u}");
        assert!(u.ends_with("apid=80,82&ttxpid=8191&subtpid=0&pmt=110&prognumber=30850&pids=160,80,82,8191,0,110,18"), "{u}");
        assert!(url_satip("x", &c, &t, Forma::Oficial).ends_with("pids=160,80,82,8191,0,110"));
        // Registro real de un Viark SAT 4K.
        let la1 = Canal::de_json(&json!({"AudioArray":[{"PID":128},{"PID":129}],"EPG":0,"FavBit":1,"HD":0,"IsTuner2":0,"Lock":0,
            "ModulationSystem":1,"ModulationType":1,"PMTPID":1037,"PilotTones":1,"Playing":0,"Radio":0,"RollOff":35,"Scramble":1,
            "ServiceID":"00000001730402","ServiceIndex":0,"ServiceName":"LA 1","SubtArray":[{"PID":88}],"TTXPID":59,"VideoPID":172}))
        .unwrap();
        assert_eq!((la1.satelite(), la1.transpondedor(), la1.programa()), (0, 17, 30402));
        assert!(url_satip("x", &la1, &t, Forma::Oficial).ends_with("subtpid=88&pmt=1037&prognumber=30402&pids=172,128,129,59,88,0,1037"));
        // Canal DVB-S y otro sin datos de modulación.
        let c = |v| Canal::de_json(&v).unwrap();
        let s = c(json!({"ServiceID":"00010013430850","ModulationSystem":0,"ModulationType":0,"PilotTones":0,"RollOff":0}));
        assert!(url_satip("x", &s, &t, Forma::Oficial).contains("msys=dvbs&mtype=qpsk&ro=0.35&plts=off"));
        assert!(url_satip("x", &s, &t, Forma::Generica).contains("msys=dvbs2&mtype=8psk&ro=0.35&plts=on"));
        assert!(url_satip("x", &c(json!({"ServiceID":"1"})), &t, Forma::Oficial).contains("msys=dvbs2&mtype=8psk&ro=0.35&plts=on"));
    }
}
