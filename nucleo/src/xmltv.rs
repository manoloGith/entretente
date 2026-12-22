//! Guía de internet en formato XMLTV (opcional, comprimida o no).

use crate::epg::{normaliza, Programa};
use quick_xml::events::Event;
use quick_xml::Reader;
use std::collections::HashMap;
use std::io::{BufReader, Read};
use std::time::Duration;

pub type Datos = HashMap<String, Vec<Programa>>;

pub fn descarga(url: &str) -> Result<Datos, String> {
    let ag: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(120))).build().into();
    let mut r = ag.get(url).call().map_err(|e| e.to_string())?;
    let mut v = vec![];
    r.body_mut().as_reader().take(200 << 20).read_to_end(&mut v).map_err(|e| e.to_string())?;
    if v.starts_with(&[0x1f, 0x8b]) {
        lee(flate2::read::MultiGzDecoder::new(&v[..]).take(1 << 30))
    } else {
        lee(&v[..])
    }
}

/// "20261222180000 +0100" a segundos UTC.
fn fecha(s: &str) -> Option<i64> {
    let s = s.trim();
    let cifras = s.get(..14)?;
    let n = chrono::NaiveDateTime::parse_from_str(cifras, "%Y%m%d%H%M%S").ok()?.and_utc().timestamp();
    let z = s[14..].trim();
    let desfase = if z.len() == 5 && z.is_ascii() {
        let m = z[1..3].parse::<i64>().ok()? * 3600 + z[3..5].parse::<i64>().ok()? * 60;
        if z.starts_with('-') { -m } else { m }
    } else {
        0
    };
    Some(n - desfase)
}

pub fn lee(r: impl Read) -> Result<Datos, String> {
    let mut x = Reader::from_reader(BufReader::new(r));
    let mut nombres: HashMap<String, Vec<String>> = HashMap::new();
    let mut progs: HashMap<String, Vec<Programa>> = HashMap::new();
    let (mut canal, mut etiqueta) = (String::new(), Vec::new());
    let mut p: Option<Programa> = None;
    let mut acumulado = String::new();
    let mut buf = vec![];
    let limite = crate::ahora() - 6 * 3600;
    loop {
        match x.read_event_into(&mut buf).map_err(|e| format!("XMLTV no válido: {e}"))? {
            Event::Start(e) => {
                let at = |n: &str| {
                    e.try_get_attribute(n).ok().flatten().map(|a| String::from_utf8_lossy(&a.value).into_owned())
                };
                etiqueta = e.name().as_ref().to_vec();
                acumulado.clear();
                match etiqueta.as_slice() {
                    b"channel" => canal = at("id").unwrap_or_default(),
                    b"programme" => {
                        canal = at("channel").unwrap_or_default();
                        let i = at("start").and_then(|s| fecha(&s));
                        let f = at("stop").and_then(|s| fecha(&s));
                        p = i.map(|i| Programa { inicio: i, fin: f.unwrap_or(i + 3600), ..Default::default() });
                    }
                    _ => {}
                }
            }
            Event::Text(t) => acumulado.push_str(&String::from_utf8_lossy(&t)),
            Event::CData(t) => acumulado.push_str(&String::from_utf8_lossy(&t)),
            Event::GeneralRef(r) => {
                let n = String::from_utf8_lossy(&r).into_owned();
                if let Ok(Some(c)) = r.resolve_char_ref() {
                    acumulado.push(c);
                } else if let Some(s) = quick_xml::escape::resolve_predefined_entity(&n) {
                    acumulado.push_str(s);
                }
            }
            Event::End(e) => {
                let t = acumulado.trim();
                match (e.name().as_ref(), p.as_mut()) {
                    (b"display-name", _) => nombres.entry(canal.clone()).or_default().push(t.to_string()),
                    (b"title", Some(p)) if p.titulo.is_empty() => p.titulo = t.to_string(),
                    (b"desc", Some(p)) if p.resumen.is_empty() => p.resumen = t.to_string(),
                    (b"programme", _) => {
                        if let Some(p) = p.take().filter(|p| p.fin > limite && !p.titulo.is_empty()) {
                            progs.entry(canal.clone()).or_default().push(p);
                        }
                    }
                    _ => {}
                }
                acumulado.clear();
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    let _ = etiqueta;
    let mut sale = Datos::new();
    for (id, ps) in progs {
        let mut claves: Vec<String> = nombres.get(&id).into_iter().flatten().map(|n| normaliza(n)).collect();
        claves.push(normaliza(id.split('.').next().unwrap_or(&id)));
        claves.sort();
        claves.dedup();
        for k in claves.into_iter().filter(|k| !k.is_empty()) {
            sale.entry(k).or_insert_with(|| ps.clone());
        }
    }
    Ok(sale)
}

#[cfg(test)]
mod pruebas {
    use super::*;
    #[test]
    fn xmltv() {
        let x = r#"<?xml version="1.0"?><tv><channel id="La1.es"><display-name>La 1 HD</display-name></channel>
        <programme start="20991222180000 +0100" stop="20991222190000 +0100" channel="La1.es"><title lang="es">Corazón &amp; m&#225;s</title><desc>Hola</desc></programme>
        <programme start="20001222180000" stop="20001222190000" channel="La1.es"><title>Viejo</title></programme></tv>"#;
        let d = lee(x.as_bytes()).unwrap();
        let p = &d["la1"];
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].titulo.as_str(), p[0].resumen.as_str()), ("Corazón & más", "Hola"));
        assert_eq!(p[0].inicio % 86400, 17 * 3600);
        assert_eq!(p[0].fin - p[0].inicio, 3600);
    }
}
