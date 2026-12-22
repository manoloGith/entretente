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
            pid_pmt: pid("PMTPID"),
            s2: si("ModulationSystem"),
            psk8: si("ModulationType"),
            rolloff: numero(v, "RollOff").unwrap_or(35).clamp(0, 100) as u16,
            pilotos: si("PilotTones"),
            id,
        })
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

/// Dirección SAT>IP con los parámetros propios del servidor de estos receptores.
///
/// `con_guia` añade el PID 18, por donde llega la programación.
pub fn url_satip(ip: &str, c: &Canal, t: &Transpondedor, con_guia: bool) -> String {
    let audio = c.pids_audio.first().copied().unwrap_or(8191);
    let mut pids = vec![0, c.pid_video];
    if c.pids_audio.is_empty() {
        pids.push(8191);
    }
    pids.extend(&c.pids_audio);
    pids.extend([c.pid_ttx, c.pid_pmt]);
    if con_guia {
        pids.push(18);
    }
    let mut vistos = std::collections::HashSet::new();
    pids.retain(|p| (*p != 8191 || !con_guia) && vistos.insert(*p));
    let pids = pids.iter().map(u16::to_string).collect::<Vec<_>>().join(",");
    format!(
        "rtsp://{ip}:554/?alisatid={}&freq={}&pol={}&msys={}&mtype={}&ro={:.2}&plts={}&sr={}&fec={}&camode=0&vpid={}&apid={audio}&ttxpid={}&subtpid=0&pmt={}&prognumber={}&pids={pids}",
        t.sat,
        t.frecuencia,
        if t.vertical { "v" } else { "h" },
        if c.s2 { "dvbs2" } else { "dvbs" },
        if c.psk8 { "8psk" } else { "qpsk" },
        c.rolloff as f32 / 100.0,
        if c.pilotos { "on" } else { "off" },
        t.sr,
        t.fec,
        c.pid_video,
        c.pid_ttx,
        c.pid_pmt,
        c.programa(),
    )
}

#[cfg(test)]
mod pruebas {
    use super::*;
    use serde_json::json;

    #[test]
    fn canal_y_url() {
        let c = Canal::de_json(&json!({"ServiceID":"00010013430850","ServiceName":"La 1 HD","ServiceIndex":0,"Radio":0,
            "HD":1,"Scramble":0,"VideoPID":"160","AudioArray":[{"PID":80},{"PID":"82"}],"TTXPID":8191,"PMTPID":110,
            "ModulationSystem":1,"ModulationType":1,"RollOff":35,"PilotTones":1}))
        .unwrap();
        assert_eq!((c.satelite(), c.transpondedor(), c.programa(), c.numero), (1, 134, 30850, 1));
        let t = Transpondedor::de_json(&json!({"TPIndex":134,"SatIndex":"1","Freq":11222,"POL":1,"SR":29700,"FEC":"23"})).unwrap();
        let u = url_satip("192.168.1.9", &c, &t, true);
        assert!(u.contains("alisatid=1&freq=11222&pol=v&msys=dvbs2&mtype=8psk&ro=0.35&plts=on&sr=29700&fec=23"), "{u}");
        assert!(u.ends_with("prognumber=30850&pids=0,160,80,82,110,18"), "{u}");
        assert!(url_satip("x", &c, &t, false).ends_with("pids=0,160,80,82,8191,110"));
    }
}
