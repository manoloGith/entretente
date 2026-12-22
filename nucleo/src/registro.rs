//! Registro en memoria para la pantalla de diagnóstico.

use std::collections::VecDeque;
use std::sync::Mutex;

const MAX: usize = 400;
static LINEAS: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

pub fn anota(texto: impl Into<String>) {
    let mut texto: String = texto.into();
    if texto.len() > 1500 {
        let mut corte = 1500;
        while !texto.is_char_boundary(corte) {
            corte -= 1;
        }
        texto.truncate(corte);
        texto.push('…');
    }
    let s = crate::ahora().rem_euclid(86400);
    let linea = format!("{:02}:{:02}:{:02}Z  {}", s / 3600, s / 60 % 60, s % 60, texto);
    eprintln!("{linea}");
    let mut l = LINEAS.lock().unwrap();
    if l.len() >= MAX {
        l.pop_front();
    }
    l.push_back(linea);
}

pub fn volcado() -> String {
    let l = LINEAS.lock().unwrap();
    l.iter().cloned().collect::<Vec<_>>().join("\n")
}
