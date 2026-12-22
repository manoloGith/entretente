//! Lee la programación que viaja dentro de la propia señal (tablas EIT, PID 18).

use crate::epg::Programa;
use unicode_normalization::UnicodeNormalization;

/// Programas de un canal concreto, identificado como en la señal DVB.
#[derive(Debug, Clone)]
pub struct Tanda {
    pub tsid: u16,
    pub sid: u16,
    pub programas: Vec<Programa>,
}

#[derive(Default)]
struct Montador {
    buf: Vec<u8>,
    activo: bool,
    cont: u8,
}

impl Montador {
    /// Junta secciones repartidas entre varios paquetes TS.
    fn mete(&mut self, pkt: &[u8], sale: &mut impl FnMut(&[u8])) {
        let ini = pkt[1] & 0x40 != 0;
        let cc = pkt[3] & 15;
        let afc = pkt[3] >> 4 & 3;
        if afc & 1 == 0 {
            return;
        }
        let mut d = &pkt[4..];
        if afc & 2 != 0 {
            let l = d[0] as usize + 1;
            if l >= d.len() {
                return;
            }
            d = &d[l..];
        }
        if self.activo && cc != (self.cont + 1) & 15 {
            self.activo = false;
            self.buf.clear();
        }
        self.cont = cc;
        if ini {
            let p = d[0] as usize;
            if p + 1 > d.len() {
                return;
            }
            if self.activo {
                self.buf.extend_from_slice(&d[1..1 + p]);
                self.vacia(sale);
            }
            self.buf.clear();
            self.buf.extend_from_slice(&d[1 + p..]);
            self.activo = true;
        } else if self.activo {
            self.buf.extend_from_slice(d);
        }
        if self.activo {
            self.vacia(sale);
        }
    }

    fn vacia(&mut self, sale: &mut impl FnMut(&[u8])) {
        while self.buf.len() >= 3 && self.buf[0] != 0xff {
            let l = 3 + ((self.buf[1] as usize & 15) << 8 | self.buf[2] as usize);
            if self.buf.len() < l {
                return;
            }
            if crc(&self.buf[..l]) == 0 {
                sale(&self.buf[..l]);
            }
            self.buf.drain(..l);
        }
    }
}

pub fn crc(d: &[u8]) -> u32 {
    d.iter().fold(!0u32, |c, b| {
        (0..8).fold(c ^ (*b as u32) << 24, |c, _| if c >> 31 != 0 { c << 1 ^ 0x04c1_1db7 } else { c << 1 })
    })
}

/// Se alimenta con TS y va soltando programación.
#[derive(Default)]
pub struct Lector {
    pat: Montador,
    eit: Montador,
    /// Identidad del transpondedor recibido, según su propia PAT.
    pub tsid: Option<u16>,
}

impl Lector {
    pub fn mete(&mut self, ts: &[u8], mut sale: impl FnMut(Tanda)) {
        for p in ts.chunks_exact(188) {
            if p[0] != 0x47 || p[1] & 0x80 != 0 {
                continue;
            }
            match u16::from_be_bytes([p[1] & 0x1f, p[2]]) {
                0 => {
                    let t = &mut self.tsid;
                    self.pat.mete(p, &mut |s| {
                        if s[0] == 0 && s.len() >= 12 {
                            *t = Some(u16::from_be_bytes([s[3], s[4]]));
                        }
                    });
                }
                18 => self.eit.mete(p, &mut |s| {
                    if let Some(t) = lee_seccion(s) {
                        sale(t)
                    }
                }),
                _ => {}
            }
        }
    }
}

fn bcd(b: u8) -> i64 {
    (b >> 4) as i64 * 10 + (b & 15) as i64
}

pub fn lee_seccion(s: &[u8]) -> Option<Tanda> {
    if !(0x4e..=0x6f).contains(&s[0]) || s.len() < 18 {
        return None;
    }
    let n = |i: usize| u16::from_be_bytes([s[i], s[i + 1]]);
    let mut t = Tanda { sid: n(3), tsid: n(8), programas: vec![] };
    let mut e = &s[14..s.len() - 4];
    while e.len() >= 12 {
        let l = (e[10] as usize & 15) << 8 | e[11] as usize;
        let desc = e.get(12..12 + l)?;
        let mjd = u16::from_be_bytes([e[2], e[3]]) as i64;
        let inicio = (mjd - 40587) * 86400 + bcd(e[4]) * 3600 + bcd(e[5]) * 60 + bcd(e[6]);
        let dur = bcd(e[7]) * 3600 + bcd(e[8]) * 60 + bcd(e[9]);
        if mjd != 0xffff && dur > 0 && dur < 86400 * 2 {
            let mut p = Programa { inicio, fin: inicio + dur, ..Default::default() };
            descriptores(desc, &mut p);
            if !p.titulo.is_empty() {
                t.programas.push(p);
            }
        }
        e = &e[12 + l..];
    }
    Some(t)
}

fn descriptores(mut d: &[u8], p: &mut Programa) {
    let mut largo = String::new();
    while d.len() >= 2 {
        let l = d[1] as usize;
        let Some(c) = d.get(2..2 + l) else { break };
        match d[0] {
            0x4d if l >= 5 && p.titulo.is_empty() => {
                let n = c[3] as usize;
                if let Some(t) = c.get(4..4 + n) {
                    p.titulo = texto_dvb(t);
                }
                if let Some(t) = c.get(5 + n..) {
                    p.resumen = texto_dvb(&t[..t.len().min(*c.get(4 + n).unwrap_or(&0) as usize)]);
                }
            }
            0x4e if l >= 6 => {
                let i = 5 + c[4] as usize;
                if let Some(&n) = c.get(i) {
                    if let Some(t) = c.get(i + 1..i + 1 + n as usize) {
                        largo.push_str(&texto_dvb(t));
                    }
                }
            }
            0x54 if l >= 2 => p.genero = c[0] >> 4,
            _ => {}
        }
        d = &d[2 + l..];
    }
    let largo = largo.trim();
    if !largo.is_empty() && !p.resumen.contains(largo) {
        if !p.resumen.is_empty() {
            p.resumen.push('\n');
        }
        p.resumen.push_str(largo);
    }
}

/// Descodifica un texto DVB (EN 300 468, anexo A).
pub fn texto_dvb(b: &[u8]) -> String {
    use encoding_rs as e;
    let Some(&p) = b.first() else { return String::new() };
    let iso = |n: u8| match n {
        1 | 9 => e::WINDOWS_1252,
        2 => e::ISO_8859_2,
        3 => e::ISO_8859_3,
        4 => e::ISO_8859_4,
        5 => e::ISO_8859_5,
        6 => e::ISO_8859_6,
        7 => e::ISO_8859_7,
        8 => e::ISO_8859_8,
        10 => e::ISO_8859_10,
        11 => e::WINDOWS_874,
        13 => e::ISO_8859_13,
        14 => e::ISO_8859_14,
        _ => e::ISO_8859_15,
    };
    let (tabla, d) = match p {
        1..=0x0b => (Some(iso(p + 4)), &b[1..]),
        0x10 if b.len() > 3 => (Some(iso(b[2])), &b[3..]),
        0x11 => (Some(e::UTF_16BE), &b[1..]),
        0x15 => (Some(e::UTF_8), &b[1..]),
        0..=0x1f => return String::new(), // compresión propietaria
        _ => (None, b),
    };
    let s: String = match tabla {
        Some(t) => {
            let ancho = t == e::UTF_8 || t == e::UTF_16BE;
            let limpio: Vec<u8> = d
                .iter()
                .filter(|c| ancho || !(0x80..0xa0).contains(*c) || **c == 0x8a)
                .map(|c| if !ancho && *c == 0x8a { b'\n' } else { *c })
                .collect();
            t.decode_without_bom_handling(&limpio).0.chars().map(|c| if c == '\u{8a}' { '\n' } else { c }).collect()
        }
        None => iso6937(d),
    };
    let s: String = s.chars().filter(|c| *c == '\n' || !c.is_control()).collect();
    s.trim().to_string()
}

/// Tabla por defecto: los acentos van delante de la letra.
fn iso6937(d: &[u8]) -> String {
    let mut s = String::new();
    let mut acento = None;
    for &b in d {
        let c = match b {
            0x8a => '\n',
            0x80..=0x9f => continue,
            0xc1..=0xcf => {
                acento = [
                    '\u{300}', '\u{301}', '\u{302}', '\u{303}', '\u{304}', '\u{306}', '\u{307}', '\u{308}', '\u{308}',
                    '\u{30a}', '\u{327}', '\u{327}', '\u{30b}', '\u{328}', '\u{30c}',
                ]
                .get(b as usize - 0xc1)
                .copied();
                continue;
            }
            0xa4 => '€',
            0xa9 => '‘',
            0xaa => '“',
            0xb4 => '×',
            0xb8 => '÷',
            0xb9 => '’',
            0xba => '”',
            0xd0 => '—',
            0xd4 => '™',
            0xe1 => 'Æ',
            0xe3 => 'ª',
            0xe8 => 'Ł',
            0xe9 => 'Ø',
            0xea => 'Œ',
            0xeb => 'º',
            0xf1 => 'æ',
            0xf5 => 'ı',
            0xf8 => 'ł',
            0xf9 => 'ø',
            0xfa => 'œ',
            0xfb => 'ß',
            0xe0 | 0xe2 | 0xe4..=0xe7 | 0xec..=0xf0 | 0xf2..=0xf4 | 0xf6 | 0xf7 | 0xfc..=0xff | 0xd1..=0xd3 | 0xd5..=0xdf => continue,
            b => b as char,
        };
        s.push(c);
        if let Some(a) = acento.take() {
            s.push(a);
        }
    }
    s.nfc().collect()
}

/// Crea una sección EIT "ahora y después" (simulador y pruebas).
pub fn crea_seccion(tabla: u8, tsid: u16, sid: u16, num: u8, programas: &[Programa]) -> Vec<u8> {
    let abcd = |n: i64| ((n / 10) << 4 | n % 10) as u8;
    let mut c = vec![];
    for (i, p) in programas.iter().enumerate() {
        let (mut t, mut r) = (vec![0x15u8], vec![0x15u8]);
        t.extend(p.titulo.as_bytes());
        r.extend(p.resumen.as_bytes());
        let mut d = vec![0x4d, (5 + t.len() + r.len()) as u8, b's', b'p', b'a', t.len() as u8];
        d.extend(t);
        d.push(r.len() as u8);
        d.extend(r);
        d.extend([0x54, 2, p.genero << 4, 0]);
        let s = p.inicio.rem_euclid(86400);
        let l = p.fin - p.inicio;
        c.extend((num as u16 * 16 + i as u16 + 1).to_be_bytes());
        c.extend(((p.inicio.div_euclid(86400) + 40587) as u16).to_be_bytes());
        c.extend([s, l].iter().flat_map(|x| [abcd(x / 3600), abcd(x / 60 % 60), abcd(x % 60)]));
        c.extend((0x8000 | d.len() as u16).to_be_bytes());
        c.extend(d);
    }
    let largo = 11 + c.len() + 4;
    let mut s = vec![tabla, 0xf0 | (largo >> 8) as u8, largo as u8];
    s.extend(sid.to_be_bytes());
    s.extend([0xc1, num, num]);
    s.extend(tsid.to_be_bytes());
    s.extend([0, 1, num, tabla]);
    s.extend(c);
    s.extend(crc(&s).to_be_bytes());
    s
}

/// Reparte una sección en paquetes TS.
pub fn empaqueta(pid: u16, sec: &[u8], cc: &mut u8) -> Vec<u8> {
    let mut d = vec![0u8];
    d.extend(sec);
    let mut v = vec![];
    for (i, t) in d.chunks(184).enumerate() {
        v.extend([0x47, (pid >> 8) as u8 | if i == 0 { 0x40 } else { 0 }, pid as u8, 0x10 | *cc]);
        *cc = (*cc + 1) & 15;
        v.extend(t);
        v.resize(v.len().div_ceil(188) * 188, 0xff);
    }
    v
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn ida_y_vuelta_en_varios_paquetes() {
        let ps: Vec<_> = (0..4)
            .map(|i| Programa {
                inicio: 1_790_000_000 + i * 3600,
                fin: 1_790_003_600 + i * 3600,
                titulo: format!("Programa ñ {i}"),
                resumen: "Descripción larga. ".repeat(8).trim().into(),
                genero: 4,
            })
            .collect();
        let mut cc = 0;
        let mut ts = empaqueta(18, &crea_seccion(0x50, 77, 30850, 0, &ps), &mut cc);
        ts.extend(empaqueta(18, &crea_seccion(0x4e, 77, 5, 0, &ps[..1]), &mut cc));
        assert!(ts.len() > 188 * 4);
        let mut l = Lector::default();
        let mut v = vec![];
        l.mete(&ts, |t| v.push(t));
        assert_eq!(v.len(), 2);
        assert_eq!((v[0].tsid, v[0].sid), (77, 30850));
        assert_eq!(v[0].programas, ps);
        // Con un paquete perdido la sección se descarta entera.
        ts.drain(188..376);
        let mut n = vec![];
        Lector::default().mete(&ts, |t| n.push(t.sid));
        assert_eq!(n, [5]);
    }

    #[test]
    fn textos() {
        assert_eq!(texto_dvb(b"Espa\xc4na"), "España");
        assert_eq!(texto_dvb(b"\xc2Aguila"), "Águila");
        assert_eq!(texto_dvb(b"\x10\x00\x0fEspa\xf1a \x86HD\x87"), "España HD");
        assert_eq!(texto_dvb(b"\x05Espa\xf1a"), "España");
        assert_eq!(texto_dvb("\u{15}Ñu".as_bytes()), "Ñu");
        assert_eq!(texto_dvb(b"\x1f\x01zzz"), "");
    }
}
