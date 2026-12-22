//! Almacén de la programación, venga de la señal o de un archivo XMLTV.

use crate::canales::Canal;
use crate::eit::Tanda;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Programa {
    pub inicio: i64,
    pub fin: i64,
    pub titulo: String,
    #[serde(default)]
    pub resumen: String,
    /// Primer medio byte del género DVB: 1 cine, 2 noticias, 4 deporte…
    #[serde(default)]
    pub genero: u8,
}

type Parrilla = BTreeMap<i64, Programa>;

#[derive(Default, Serialize, Deserialize)]
pub struct Guia {
    /// Clave "satélite/tsid/sid".
    senal: HashMap<String, Parrilla>,
    xmltv: HashMap<String, Parrilla>,
    /// Qué `tsid` emite cada transpondedor; se aprende al recibirlo.
    tsids: HashMap<String, u16>,
}

fn clave(sat: u32, tsid: u16, sid: u16) -> String {
    format!("{sat}/{tsid}/{sid}")
}
fn clave_tp(c: &Canal) -> String {
    format!("{}/{}", c.satelite(), c.transpondedor())
}

/// "La 1 HD" y "LA1" deben coincidir al cruzar con XMLTV.
pub fn normaliza(n: &str) -> String {
    let n: String = n.nfd().filter(|c| c.is_alphanumeric() || c.is_whitespace()).collect::<String>().to_lowercase();
    let v: Vec<&str> = n.split_whitespace().filter(|p| !matches!(*p, "hd" | "fhd" | "uhd" | "sd" | "4k")).collect();
    v.concat()
}

impl Guia {
    pub fn aprende_tp(&mut self, c: &Canal, tsid: u16) {
        self.tsids.insert(clave_tp(c), tsid);
    }

    pub fn mete(&mut self, sat: u32, t: Tanda) {
        let p = self.senal.entry(clave(sat, t.tsid, t.sid)).or_default();
        for x in t.programas {
            // La tabla resumida no debe borrar un texto más completo.
            match p.get(&x.inicio) {
                Some(v) if v.titulo == x.titulo && v.resumen.len() > x.resumen.len() => {}
                _ => {
                    p.insert(x.inicio, x);
                }
            }
        }
    }

    pub fn pon_xmltv(&mut self, datos: HashMap<String, Vec<Programa>>) {
        self.xmltv = datos
            .into_iter()
            .map(|(k, v)| (k, v.into_iter().map(|p| (p.inicio, p)).collect()))
            .collect();
    }

    /// Programas del canal que tocan el intervalo, sin solapes y en orden.
    pub fn programas(&self, c: &Canal, desde: i64, hasta: i64) -> Vec<Programa> {
        let senal = self.tsids.get(&clave_tp(c)).and_then(|t| self.senal.get(&clave(c.satelite(), *t, c.programa())));
        let mut v = corta(senal, desde, hasta);
        let x = corta(self.xmltv.get(&normaliza(&c.nombre)), desde, hasta);
        // La señal manda; XMLTV completa lo que venga después.
        let tope = v.last().map(|p: &Programa| p.fin).unwrap_or(i64::MIN);
        v.extend(x.into_iter().filter(|p| p.inicio >= tope));
        v
    }

    /// Lo que se emite ahora y lo siguiente.
    pub fn ahora(&self, c: &Canal, t: i64) -> (Option<Programa>, Option<Programa>) {
        let v = self.programas(c, t, t + 6 * 3600);
        let a = v.iter().find(|p| p.inicio <= t && p.fin > t).cloned();
        let s = v.into_iter().find(|p| p.inicio > t);
        (a, s)
    }

    pub fn limpia(&mut self, t: i64) {
        for g in [&mut self.senal, &mut self.xmltv] {
            g.retain(|_, p| {
                p.retain(|_, x| x.fin > t - 6 * 3600);
                !p.is_empty()
            });
        }
    }

    pub fn total(&self) -> usize {
        self.senal.values().chain(self.xmltv.values()).map(|p| p.len()).sum()
    }
}

fn corta(p: Option<&Parrilla>, desde: i64, hasta: i64) -> Vec<Programa> {
    let Some(p) = p else { return vec![] };
    // Se mira un poco antes por si algo ya había empezado.
    let mut v: Vec<Programa> = p.range(desde - 86400..hasta).map(|(_, x)| x.clone()).collect();
    for i in 1..v.len() {
        let s = v[i].inicio;
        v[i - 1].fin = v[i - 1].fin.min(s);
    }
    v.retain(|x| x.fin > desde && x.fin > x.inicio);
    v
}

#[cfg(test)]
mod pruebas {
    use super::*;
    fn p(i: i64, f: i64, t: &str) -> Programa {
        Programa { inicio: i, fin: f, titulo: t.into(), ..Default::default() }
    }

    #[test]
    fn mezcla_fuentes() {
        let c = Canal { id: "00010013430850".into(), nombre: "La 1 HD".into(), ..Default::default() };
        let mut g = Guia::default();
        g.mete(1, Tanda { tsid: 7, sid: 30850, programas: vec![p(100, 220, "A"), p(200, 300, "B")] });
        assert!(g.programas(&c, 0, 1000).is_empty(), "aún no se sabe el tsid");
        g.aprende_tp(&c, 7);
        g.pon_xmltv([(normaliza("LA1"), vec![p(150, 250, "x"), p(300, 400, "C")])].into());
        let v = g.programas(&c, 0, 1000);
        assert_eq!(v.iter().map(|x| (x.titulo.as_str(), x.fin)).collect::<Vec<_>>(), [("A", 200), ("B", 300), ("C", 400)]);
        let (a, s) = g.ahora(&c, 210);
        assert_eq!((a.unwrap().titulo, s.unwrap().titulo), ("B".into(), "C".into()));
        g.limpia(300 + 6 * 3600);
        assert_eq!(g.total(), 1);
    }
}
