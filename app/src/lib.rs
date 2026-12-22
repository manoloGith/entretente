//! Viark TV: interfaz y unión con los hilos de trabajo.

mod ajustes;
mod audio;
mod motor;
mod video;

slint::include_modules!();

use ajustes::Orden as Criterio;
use motor::{Motor, Orden};
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::Duration;
use viark_nucleo::ahora;
use viark_nucleo::canales::Canal;
use viark_nucleo::epg::{normaliza, Programa};

thread_local! {
    static VISTA: RefCell<Option<Vista>> = const { RefCell::new(None) };
}

/// Lleva una acción al hilo de la interfaz.
pub(crate) fn en_ui(f: impl FnOnce(&mut Vista) + Send + 'static) {
    slint::invoke_from_event_loop(move || con_vista(f)).ok();
}

fn con_vista(f: impl FnOnce(&mut Vista)) {
    VISTA.with(|v| {
        if let Some(v) = v.borrow_mut().as_mut() {
            f(v)
        }
    });
}

#[derive(Clone, PartialEq)]
enum Grupo {
    Todos,
    Favoritos,
    Tele,
    Radio,
    Satelite(u32),
}

pub(crate) struct Vista {
    app: App,
    motor: Arc<Motor>,
    /// Canales que pasan el filtro, en el orden en que se ven.
    lista: Vec<Canal>,
    modelo: Rc<VecModel<CanalUi>>,
    grupos: Vec<Grupo>,
    grupo: Grupo,
    busca: String,
    actual: Option<Canal>,
    cifras: String,
    espera_cifras: Timer,
    guia_abierta: bool,
    guia_desde: i64,
    /// Minuto que se conserva al subir y bajar por la guía.
    guia_eje: i64,
    borra_error: Timer,
}

/// Orden alfabético natural: sin acentos y con "La 2" antes que "La 10".
fn alfabetico(n: &str) -> String {
    use std::fmt::Write;
    let (mut s, mut cifras) = (String::new(), String::new());
    for c in n.to_lowercase().chars().chain([' ']) {
        if c.is_ascii_digit() {
            cifras.push(c);
            continue;
        }
        if !cifras.is_empty() {
            write!(s, "{cifras:0>8}").ok();
            cifras.clear();
        }
        s.push(match c {
            'á' | 'à' | 'ä' | 'â' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            c => c,
        });
    }
    s
}

/// Coloca los canales; los que no están en `manual` van al final por número.
fn ordena(v: &mut [Canal], o: Criterio, manual: &[String]) {
    match o {
        Criterio::Numero => v.sort_by_key(|c| c.numero),
        Criterio::Nombre => v.sort_by_cached_key(|c| (alfabetico(&c.nombre), c.numero)),
        Criterio::Manual => {
            let p: std::collections::HashMap<&str, usize> = manual.iter().enumerate().map(|(i, s)| (s.as_str(), i)).collect();
            v.sort_by_key(|c| (p.get(c.id.as_str()).copied().unwrap_or(usize::MAX), c.numero))
        }
    }
}

/// Lleva `que` al sitio de `donde`, empujando a los demás.
fn recoloca(v: &mut Vec<String>, que: &str, donde: &str) {
    let (Some(a), Some(b)) = (v.iter().position(|x| x == que), v.iter().position(|x| x == donde)) else { return };
    let x = v.remove(a);
    v.insert(b, x);
}

#[cfg(test)]
mod pruebas {
    use super::*;
    fn nombres(v: &[Canal]) -> String {
        v.iter().map(|c| c.id.as_str()).collect()
    }
    #[test]
    fn orden() {
        let c = |i: &str, n, t: &str| Canal { id: i.into(), numero: n, nombre: t.into(), ..Default::default() };
        let mut v = vec![c("a", 1, "La 10"), c("b", 2, "la 2"), c("c", 3, "Ávila TV"), c("d", 4, "Bilbao")];
        ordena(&mut v, Criterio::Nombre, &[]);
        assert_eq!(nombres(&v), "cdba");
        ordena(&mut v, Criterio::Manual, &["d".into(), "b".into()]);
        assert_eq!(nombres(&v), "dbac");
        ordena(&mut v, Criterio::Numero, &[]);
        assert_eq!(nombres(&v), "abcd");
        let mut o: Vec<String> = ["a", "b", "c", "d"].map(String::from).into();
        recoloca(&mut o, "a", "c");
        assert_eq!(o.concat(), "bcad");
        recoloca(&mut o, "d", "b");
        assert_eq!(o.concat(), "dbca");
    }
}

fn hora(t: i64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_opt(t, 0).single().map(|h| h.format("%H:%M").to_string()).unwrap_or_default()
}

fn dia(t: i64) -> String {
    use chrono::{Datelike, TimeZone};
    let l = |t| chrono::Local.timestamp_opt(t, 0).single().unwrap_or_default().date_naive();
    match (l(t) - l(ahora())).num_days() {
        0 => "Hoy".into(),
        1 => "Mañana".into(),
        -1 => "Ayer".into(),
        _ => {
            let d = l(t);
            let n = ["Lunes", "Martes", "Miércoles", "Jueves", "Viernes", "Sábado", "Domingo"];
            format!("{} {}", n[d.weekday().num_days_from_monday() as usize], d.day())
        }
    }
}

impl Vista {
    fn p(&self) -> Puente<'_> {
        self.app.global::<Puente>()
    }

    fn a_ui(&self, c: &Canal, favs: &[String], t: i64) -> CanalUi {
        let (a, s) = self.motor.guia.lock().unwrap().ahora(c, t);
        let avance = a.as_ref().map(|p| (t - p.inicio) as f32 / (p.fin - p.inicio) as f32).unwrap_or(0.0);
        CanalUi {
            numero: c.numero as i32,
            nombre: c.nombre.as_str().into(),
            radio: c.radio,
            hd: c.hd,
            codificado: c.codificado,
            favorito: favs.contains(&c.id),
            ahora: a.map(|p| p.titulo).unwrap_or_default().into(),
            avance,
            luego: s.map(|p| format!("{}  {}", hora(p.inicio), p.titulo)).unwrap_or_default().into(),
        }
    }

    fn grupos_nuevos(&mut self) {
        let cs = self.motor.canales.lock().unwrap().clone();
        let sats = self.motor.sats.lock().unwrap().clone();
        let mut g = vec![(Grupo::Todos, "Todos".to_string()), (Grupo::Favoritos, "Favoritos".into())];
        if cs.iter().any(|c| c.radio) {
            g.push((Grupo::Tele, "Tele".into()));
            g.push((Grupo::Radio, "Radio".into()));
        }
        let mut ss: Vec<u32> = cs.iter().map(Canal::satelite).collect();
        ss.sort();
        ss.dedup();
        if ss.len() > 1 {
            g.extend(ss.into_iter().map(|s| (Grupo::Satelite(s), sats.get(&s).cloned().unwrap_or(format!("Satélite {s}")))));
        }
        let i = g.iter().position(|x| x.0 == self.grupo).unwrap_or(0);
        self.grupo = g[i].0.clone();
        let n: Vec<SharedString> = g.iter().map(|x| x.1.as_str().into()).collect();
        self.grupos = g.into_iter().map(|x| x.0).collect();
        self.p().set_grupos(ModelRc::new(VecModel::from(n)));
        self.p().set_grupo(i as i32);
    }

    fn filtra(&mut self) {
        let cs = self.motor.canales.lock().unwrap().clone();
        let a = self.motor.ajustes.lock().unwrap().clone();
        let b = normaliza(&self.busca);
        self.lista = cs
            .iter()
            .filter(|c| !(a.solo_abiertos && c.codificado))
            .filter(|c| match &self.grupo {
                Grupo::Todos => true,
                Grupo::Favoritos => a.favoritos.contains(&c.id),
                Grupo::Tele => !c.radio,
                Grupo::Radio => c.radio,
                Grupo::Satelite(s) => c.satelite() == *s,
            })
            .filter(|c| b.is_empty() || normaliza(&c.nombre).contains(&b) || c.numero.to_string() == self.busca.trim())
            .cloned()
            .collect();
        let (o, m) = self.criterio(&a);
        ordena(&mut self.lista, o, m);
        self.p().set_orden(o as i32);
        let t = ahora();
        let v: Vec<CanalUi> = self.lista.iter().map(|c| self.a_ui(c, &a.favoritos, t)).collect();
        self.modelo.set_vec(v);
        self.p().set_total(cs.len() as i32);
        let i = self.actual.as_ref().and_then(|x| self.lista.iter().position(|c| c.id == x.id)).unwrap_or(0);
        self.p().set_elegido(i as i32);
        self.pon_guia();
    }

    /// Orden vigente: los favoritos llevan el suyo aparte.
    fn criterio<'a>(&self, a: &'a ajustes::Ajustes) -> (Criterio, &'a [String]) {
        match self.grupo {
            Grupo::Favoritos => (a.orden_favoritos, &a.favoritos),
            _ => (a.orden_lista, &a.manual),
        }
    }

    fn pon_orden(&mut self, o: Criterio) {
        let fav = self.grupo == Grupo::Favoritos;
        self.motor.cambia(|a| *(if fav { &mut a.orden_favoritos } else { &mut a.orden_lista }) = o);
        self.filtra();
    }

    /// Mueve el canal de la fila `i` a la fila `j` y pasa a orden manual.
    fn mueve(&mut self, i: i32, j: i32) {
        let j = j.clamp(0, self.lista.len() as i32 - 1);
        if i == j || i < 0 || i as usize >= self.lista.len() {
            return;
        }
        let (que, donde) = (self.lista[i as usize].id.clone(), self.lista[j as usize].id.clone());
        let fav = self.grupo == Grupo::Favoritos;
        let a = self.motor.ajustes.lock().unwrap().clone();
        let (o, m) = self.criterio(&a);
        // Se parte de lo que se está viendo, con todos los canales, no solo los filtrados.
        let mut cs: Vec<Canal> = self.motor.canales.lock().unwrap().as_ref().clone();
        if fav {
            cs.retain(|c| a.favoritos.contains(&c.id));
        }
        ordena(&mut cs, o, m);
        let mut ids: Vec<String> = cs.into_iter().map(|c| c.id).collect();
        // Favoritos que ahora no están en el receptor: no se pierden.
        if fav {
            ids.extend(a.favoritos.iter().filter(|f| !ids.contains(f)).cloned().collect::<Vec<_>>());
        }
        recoloca(&mut ids, &que, &donde);
        self.motor.cambia(|a| {
            if fav {
                a.favoritos = ids;
                a.orden_favoritos = Criterio::Manual;
            } else {
                a.manual = ids;
                a.orden_lista = Criterio::Manual;
            }
        });
        self.filtra();
        self.p().set_elegido(j);
    }

    /// Actualiza "ahora" y "luego" tocando solo las filas que cambian.
    fn refresca(&mut self) {
        let t = ahora();
        let f = self.motor.ajustes.lock().unwrap().favoritos.clone();
        for (i, c) in self.lista.iter().enumerate() {
            let n = self.a_ui(c, &f, t);
            if self.modelo.row_data(i).as_ref() != Some(&n) {
                self.modelo.set_row_data(i, n);
            }
        }
        self.pon_actual();
        self.pon_guia();
    }

    fn pon_actual(&self) {
        let p = self.p();
        p.set_hay_actual(self.actual.is_some());
        if let Some(c) = &self.actual {
            let t = ahora();
            let f = self.motor.ajustes.lock().unwrap().favoritos.clone();
            p.set_actual(self.a_ui(c, &f, t));
            let (a, _) = self.motor.guia.lock().unwrap().ahora(c, t);
            p.set_horario(a.as_ref().map(|a| format!("{} a {}", hora(a.inicio), hora(a.fin))).unwrap_or_default().into());
            p.set_resumen(a.map(|a| a.resumen).unwrap_or_default().into());
        }
    }

    // ---------- Avisos de los hilos ----------

    pub fn pon_conexion(&mut self, c: Conexion, t: &str) {
        self.p().set_conexion(c);
        self.p().set_conexion_texto(t.into());
    }
    pub fn pon_receptor(&mut self, m: &str) {
        self.p().set_receptor(m.into());
    }
    pub fn pon_en_la_tele(&mut self, n: &str) {
        self.p().set_en_la_tele(n.into());
    }
    pub fn pon_puente(&mut self, d: &str) {
        self.p().set_puente(d.into());
    }
    pub fn pon_puente_estado(&mut self, t: &str) {
        self.p().set_puente_estado(t.into());
    }
    pub fn canales_nuevos(&mut self) {
        self.grupos_nuevos();
        self.filtra();
    }
    /// Al entrar vuelve al último canal, como una tele.
    pub fn al_conectar(&mut self) {
        let id = match &self.actual {
            Some(c) => c.id.clone(),
            None => self.motor.ajustes.lock().unwrap().ultimo_canal.clone(),
        };
        let c = self.motor.canales.lock().unwrap().iter().find(|c| c.id == id).cloned();
        if let Some(c) = c {
            self.app.set_panel(Panel::Ninguno);
            self.ve(c);
            let i = self.actual.as_ref().and_then(|x| self.lista.iter().position(|c| c.id == x.id)).unwrap_or(0);
            self.p().set_elegido(i as i32);
        }
    }
    pub fn pinta(&mut self, i: video::Imagen) {
        let p = self.p();
        p.set_cuadro(Image::from_rgba8(i));
        if !p.get_hay_imagen() {
            p.set_hay_imagen(true);
            p.set_cargando(false);
            p.set_error("".into());
            self.app.invoke_muestra_zocalo();
        }
    }
    pub fn listo(&mut self, d: &str, pistas: &[String]) {
        let p = self.p();
        p.set_formato(d.into());
        p.set_pistas(pistas.len() as i32);
        p.set_pista(pistas.first().map(|s| s.as_str()).unwrap_or("").into());
        if self.actual.as_ref().is_some_and(|c| c.radio) {
            p.set_cargando(false);
        }
    }
    pub fn falla(&mut self, t: &str) {
        let mut t = t.to_string();
        if let Some(c) = t.get_mut(0..1) {
            c.make_ascii_uppercase();
        }
        let p = self.p();
        p.set_error(t.into());
        p.set_cargando(false);
        p.set_hay_imagen(false);
    }
    pub fn recuperando(&mut self) {
        self.p().set_cargando(true);
        self.p().set_hay_imagen(false);
    }
    /// Mensaje pasajero que no interrumpe el vídeo.
    pub fn avisa(&mut self, t: &str) {
        self.pon_tarea(t, self.motor.escaneando.load(Relaxed));
        self.borra_error.start(TimerMode::SingleShot, Duration::from_secs(8), || {
            con_vista(|v| {
                if !v.motor.escaneando.load(Relaxed) {
                    v.pon_tarea("", false)
                }
            })
        });
    }
    pub fn pon_tarea(&mut self, t: &str, e: bool) {
        self.p().set_tarea(t.into());
        self.p().set_escaneando(e);
    }

    // ---------- Acciones ----------

    fn ve(&mut self, c: Canal) {
        let p = self.p();
        p.set_hay_imagen(false);
        p.set_cuadro(Image::default());
        p.set_formato("".into());
        p.set_pistas(0);
        self.motor.cuadro.lock().unwrap().take();
        self.motor.cambia(|a| a.ultimo_canal = c.id.clone());
        self.actual = Some(c.clone());
        self.pon_actual();
        if c.codificado {
            self.motor.ordena(Orden::Para);
            return self.falla("Este canal está codificado y la app solo muestra canales en abierto. Puedes ponerlo en la tele desde Mando.");
        }
        if c.bloqueado {
            self.motor.ordena(Orden::Para);
            return self.falla("Este canal está bloqueado con contraseña en el Viark.");
        }
        self.p().set_error("".into());
        self.p().set_cargando(true);
        self.motor.ordena(Orden::Ver(c));
    }

    pub fn repite(&mut self) {
        if let Some(c) = self.actual.clone() {
            self.ve(c);
        }
    }

    fn zap(&mut self, d: i32) {
        if self.lista.is_empty() {
            return;
        }
        let n = self.lista.len() as i32;
        let i = self.actual.as_ref().and_then(|x| self.lista.iter().position(|c| c.id == x.id));
        let i = i.map(|i| (i as i32 + d).rem_euclid(n)).unwrap_or(0);
        self.p().set_elegido(i);
        self.ve(self.lista[i as usize].clone());
    }

    fn cifra(&mut self, c: &str) {
        if self.cifras.len() < 5 {
            self.cifras.push_str(c);
        }
        self.p().set_marcando(self.cifras.as_str().into());
        self.espera_cifras.start(TimerMode::SingleShot, Duration::from_millis(1500), || {
            con_vista(|v| {
                let n: u32 = std::mem::take(&mut v.cifras).parse().unwrap_or(0);
                v.p().set_marcando("".into());
                let c = v.motor.canales.lock().unwrap().iter().find(|c| c.numero == n).cloned();
                if let Some(c) = c {
                    if let Some(i) = v.lista.iter().position(|x| x.id == c.id) {
                        v.p().set_elegido(i as i32);
                    }
                    v.motor.despertar.store(true, Relaxed);
                    v.ve(c);
                    v.app.invoke_muestra_zocalo();
                }
            })
        });
    }

    fn favorito(&mut self, i: usize) {
        let Some(c) = self.lista.get(i).cloned() else { return };
        self.motor.cambia(|a| match a.favoritos.iter().position(|f| *f == c.id) {
            Some(k) => {
                a.favoritos.remove(k);
            }
            None => a.favoritos.push(c.id.clone()),
        });
        if self.grupo == Grupo::Favoritos {
            self.filtra();
        } else {
            self.refresca();
        }
    }

    // ---------- Guía ----------

    fn ventana(&self) -> i64 {
        self.p().get_guia_minutos() as i64
    }

    fn programas(&self, fila: usize, desde: i64, hasta: i64) -> Vec<Programa> {
        match self.lista.get(fila) {
            Some(c) => self.motor.guia.lock().unwrap().programas(c, desde * 60, hasta * 60),
            None => vec![],
        }
    }

    fn guia_a(&mut self, minuto: i64) {
        self.guia_desde = minuto.div_euclid(30) * 30;
    }

    fn pon_guia(&mut self) {
        if !self.guia_abierta {
            return;
        }
        let (d, n) = (self.guia_desde, self.ventana());
        let filas: Vec<FilaGuia> = (0..self.lista.len())
            .map(|i| {
                let ps: Vec<ProgramaUi> = self
                    .programas(i, d, d + n)
                    .into_iter()
                    .map(|p| ProgramaUi {
                        titulo: p.titulo.into(),
                        ini: (p.inicio / 60) as i32,
                        fin: (p.fin / 60) as i32,
                        genero: p.genero as i32,
                    })
                    .collect();
                FilaGuia {
                    numero: self.lista[i].numero as i32,
                    nombre: self.lista[i].nombre.as_str().into(),
                    programas: ModelRc::new(VecModel::from(ps)),
                }
            })
            .collect();
        let con = filas.iter().filter(|f| f.programas.row_count() > 0).count();
        let p = self.p();
        p.set_guia_vacia(!filas.is_empty() && con * 3 < filas.len());
        // Se conserva el modelo para que la lista no pierda el desplazamiento.
        let m = p.get_guia();
        match m.as_any().downcast_ref::<VecModel<FilaGuia>>() {
            Some(v) if v.row_count() == filas.len() => {
                for (i, f) in filas.into_iter().enumerate() {
                    v.set_row_data(i, f);
                }
            }
            _ => p.set_guia(ModelRc::new(VecModel::from(filas))),
        }
        p.set_guia_desde(d as i32);
        p.set_ahora_min((ahora() / 60) as i32);
        p.set_guia_dia(dia(d * 60).into());
        let h: Vec<SharedString> = (0..n / 30).map(|i| hora((d + i * 30) * 60).into()).collect();
        p.set_guia_horas(ModelRc::new(VecModel::from(h)));
        self.pon_detalle();
    }

    /// Fija el programa resaltado según la fila elegida y el eje de tiempo.
    fn pon_detalle(&mut self) {
        let fila = self.p().get_elegido().max(0) as usize;
        let e = self.guia_eje;
        let x = self.programas(fila, e, e + 1).into_iter().next();
        let nombre = self.lista.get(fila).map(|c| c.nombre.clone()).unwrap_or_default();
        let p = self.p();
        match x {
            Some(x) => {
                p.set_guia_ini((x.inicio / 60) as i32);
                p.set_guia_titulo(x.titulo.as_str().into());
                p.set_guia_detalle(x.resumen.as_str().into());
                p.set_guia_horario(format!("{}   {} {} a {}", nombre, dia(x.inicio), hora(x.inicio), hora(x.fin)).into());
            }
            None => {
                p.set_guia_ini(0);
                p.set_guia_titulo(nombre.into());
                p.set_guia_detalle("Aún no hay programación de este canal.".into());
                p.set_guia_horario(format!("{} {}", dia(e * 60), hora(e * 60)).into());
            }
        }
    }

    fn guia_mueve(&mut self, dx: i32, dy: i32) {
        if self.lista.is_empty() {
            return;
        }
        let n = self.lista.len() as i32;
        let fila = (self.p().get_elegido() + dy).clamp(0, n - 1);
        self.p().set_elegido(fila);
        if dx != 0 {
            let e = self.guia_eje;
            let ps = self.programas(fila as usize, e - 1440, e + 1440);
            let i = ps.iter().position(|p| p.inicio / 60 <= e && p.fin / 60 > e);
            let otro = i.and_then(|i| ps.get((i as i32 + dx).max(-1) as usize));
            self.guia_eje = match otro {
                Some(p) => p.inicio.div_euclid(60) + if p.inicio % 60 != 0 { 1 } else { 0 },
                None => e + dx as i64 * 60,
            };
            // No tiene sentido retroceder más de unas horas.
            self.guia_eje = self.guia_eje.max(ahora() / 60 - 360);
            let v = self.ventana();
            if self.guia_eje < self.guia_desde || self.guia_eje >= self.guia_desde + v {
                self.guia_a(if dx > 0 { self.guia_eje - 30 } else { self.guia_eje });
                return self.pon_guia();
            }
        }
        self.pon_detalle();
    }

    fn guia_salta(&mut self, d: i32) {
        let paso = self.ventana() * 2 / 3;
        self.guia_a((self.guia_desde + d as i64 * paso).max(ahora() / 60 - 360));
        if d != 0 {
            self.guia_eje = self.guia_desde.max(if d < 0 { 0 } else { ahora() / 60 });
        }
        self.pon_guia();
    }

    fn guia_ahora(&mut self) {
        self.guia_eje = ahora() / 60;
        self.guia_a(self.guia_eje - 15);
        self.pon_guia();
    }

    fn abre_panel(&mut self, p: Panel) {
        self.guia_abierta = p == Panel::Guia;
        if self.guia_abierta {
            self.guia_ahora();
        }
    }
}

fn mantiene_pantalla() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Power::*;
        SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
    }
}

fn enlaza(app: &App) {
    let p = app.global::<Puente>();
    p.on_ver(|i| {
        con_vista(|v| {
            if let Some(c) = v.lista.get(i.max(0) as usize).cloned() {
                // Pulsar el canal que ya se ve no lo reinicia.
                if v.actual.as_ref().map(|a| &a.id) != Some(&c.id) || !v.p().get_hay_imagen() {
                    v.motor.despertar.store(true, Relaxed);
                    v.ve(c);
                }
            }
        })
    });
    p.on_zap(|d| {
        con_vista(|v| {
            v.motor.despertar.store(true, Relaxed);
            v.zap(d)
        })
    });
    p.on_cifra(|c| con_vista(|v| v.cifra(&c)));
    p.on_favorito(|i| con_vista(|v| v.favorito(i.max(0) as usize)));
    p.on_cambia_grupo(|i| {
        con_vista(|v| {
            if let Some(g) = v.grupos.get(i.max(0) as usize).cloned() {
                v.grupo = g;
                v.p().set_grupo(i);
                v.filtra();
            }
        })
    });
    p.on_busca_texto(|t| {
        con_vista(|v| {
            v.busca = t.to_string();
            v.filtra();
            if !v.busca.is_empty() {
                v.p().set_elegido(0);
            }
        })
    });
    p.on_cambia_pista(|| {
        con_vista(|v| {
            let n = v.motor.nombres_pistas.lock().unwrap().clone();
            if n.len() > 1 {
                let p = v.motor.pista.lock().unwrap().clone();
                let i = (p.load(Relaxed) + 1).rem_euclid(n.len() as i32);
                p.store(i, Relaxed);
                v.p().set_pista(n[i as usize].as_str().into());
            }
        })
    });
    p.on_cambia_volumen(|| {
        con_vista(|v| {
            let (n, m) = (v.p().get_volumen(), v.p().get_mudo());
            v.motor.volumen.store(if m { 0f32 } else { n * n }.to_bits(), Relaxed);
            v.motor.ajustes.lock().unwrap().volumen = n;
        })
    });
    p.on_reintenta(|| {
        con_vista(|v| {
            v.motor.despertar.store(true, Relaxed);
            v.repite()
        })
    });
    p.on_tecla(|k| con_vista(|v| v.motor.con_cliente(move |c| c.tecla(k as u8))));
    p.on_enciende(|| con_vista(|v| v.motor.con_cliente(|c| c.enciende_apaga())));
    p.on_ver_en_tele(|_| {
        con_vista(|v| {
            if let Some(a) = v.actual.clone() {
                v.motor.con_cliente(move |c| c.sintoniza(&a.id, a.radio));
            }
        })
    });
    p.on_guia_mueve(|x, y| con_vista(|v| v.guia_mueve(x, y)));
    p.on_guia_elige(|f, i| {
        con_vista(|v| {
            v.p().set_elegido(f);
            if i > 0 {
                v.guia_eje = (i as i64).max(v.guia_desde);
            }
            v.pon_detalle();
        })
    });
    p.on_guia_salta(|d| con_vista(|v| v.guia_salta(d)));
    p.on_guia_ahora(|| con_vista(|v| v.guia_ahora()));
    p.on_abre_panel(|p| con_vista(|v| v.abre_panel(p)));
    p.on_busca_viark(|| {
        con_vista(|v| {
            v.p().set_ip("".into());
            v.motor.cambia(|a| a.ip_fija.clear());
            v.motor.busca_de_nuevo();
        })
    });
    p.on_pon_ip(|t| {
        con_vista(|v| {
            let t = t.trim().to_string();
            if !t.is_empty() && t.parse::<std::net::IpAddr>().is_err() {
                return v.avisa("Eso no es una dirección válida; tiene que ser como 192.168.1.50.");
            }
            v.p().set_ip(t.as_str().into());
            v.motor.busca_de_nuevo();
            v.motor.cambia(|a| a.ip_fija = t);
        })
    });
    p.on_mueve_canal(|i, j| con_vista(|v| v.mueve(i, j)));
    p.on_cambia_orden(|| {
        con_vista(|v| {
            let a = v.motor.ajustes.lock().unwrap().clone();
            v.pon_orden(match v.criterio(&a).0 {
                Criterio::Numero => Criterio::Nombre,
                Criterio::Nombre => Criterio::Manual,
                Criterio::Manual => Criterio::Numero,
            })
        })
    });
    p.on_pon_puente(|t| {
        con_vista(|v| {
            let t = t.trim().to_string();
            v.pon_puente(&t);
            v.motor.cambia(|a| a.puente = t);
            if v.motor.cliente().is_none() {
                v.motor.busca_ya();
            }
        })
    });
    p.on_pon_compartir(|b| {
        con_vista(|v| {
            v.p().set_compartir(b);
            v.motor.cambia(|a| a.compartir = b);
            v.motor.comparte();
        })
    });
    p.on_pon_xmltv(|t| {
        con_vista(|v| {
            let t = t.trim().to_string();
            v.p().set_xmltv(t.as_str().into());
            v.motor.cambia(|a| a.xmltv = t);
            v.motor.baja_xmltv();
        })
    });
    p.on_pon_abiertos(|b| {
        con_vista(|v| {
            v.p().set_solo_abiertos(b);
            v.motor.cambia(|a| a.solo_abiertos = b);
            v.filtra();
        })
    });
    p.on_pon_hardware(|b| {
        con_vista(|v| {
            v.p().set_hardware(b);
            v.motor.cambia(|a| a.hardware = b);
            v.repite();
        })
    });
    p.on_escanea_guia(|| {
        con_vista(|v| {
            if v.motor.escaneando.load(Relaxed) {
                match v.actual.clone() {
                    Some(c) => v.ve(c),
                    None => v.motor.ordena(Orden::Para),
                }
            } else if v.motor.cliente().is_none() {
                v.avisa("El Viark no está conectado.");
            } else {
                v.falla("Recogiendo la guía. El canal volverá al terminar.");
                v.motor.ordena(Orden::Recoge);
            }
        })
    });
    p.on_pide_diagnostico(|| {
        con_vista(|v| {
            let t = viark_nucleo::registro::volcado();
            std::fs::write(v.motor.dir.join("diagnostico.txt"), &t).ok();
            v.p().set_diagnostico(t.into());
        })
    });
}

/// Arranca la aplicación y no vuelve hasta que se cierra.
fn abre(dir: std::path::PathBuf, movil: bool) -> Result<(), slint::PlatformError> {
    std::panic::set_hook(Box::new(|i| viark_nucleo::registro::anota(format!("FALLO INTERNO: {i}"))));
    let app = App::new()?;
    let motor = Motor::nuevo(dir, movil);
    let p = app.global::<Puente>();
    let modelo = Rc::new(VecModel::default());
    p.set_canales(modelo.clone().into());
    {
        let a = motor.ajustes.lock().unwrap();
        p.set_ip(a.ip_fija.as_str().into());
        p.set_xmltv(a.xmltv.as_str().into());
        p.set_puente(a.puente.as_str().into());
        p.set_compartir(a.compartir);
        p.set_solo_abiertos(a.solo_abiertos);
        p.set_hardware(a.hardware);
        p.set_volumen(a.volumen);
    }
    motor.volumen.store((p.get_volumen() * p.get_volumen()).to_bits(), Relaxed);
    p.set_version(env!("CARGO_PKG_VERSION").into());
    p.set_movil(movil);
    enlaza(&app);
    let mut v = Vista {
        app: app.clone_strong(),
        motor: motor.clone(),
        lista: vec![],
        modelo,
        grupos: vec![],
        grupo: Grupo::Todos,
        busca: String::new(),
        actual: None,
        cifras: String::new(),
        espera_cifras: Timer::default(),
        guia_abierta: false,
        guia_desde: ahora() / 60,
        guia_eje: ahora() / 60,
        borra_error: Timer::default(),
    };
    v.canales_nuevos();
    VISTA.with(|x| *x.borrow_mut() = Some(v));
    motor.comparte();
    motor.baja_xmltv();

    let reloj = Timer::default();
    let mut n = 0u32;
    reloj.start(TimerMode::Repeated, Duration::from_secs(1), move || {
        n += 1;
        con_vista(|v| {
            v.p().set_reloj(hora(ahora()).into());
            let sucia = n % 3 == 0 && v.motor.guia_sucia.swap(false, Relaxed);
            if sucia || n % 30 == 0 {
                v.refresca();
            }
            if n % 300 == 0 {
                let m = v.motor.clone();
                std::thread::spawn(move || m.guarda_guia());
            }
            if n % 45 == 1 {
                mantiene_pantalla();
            }
        })
    });
    let r = app.run();
    motor.ordena(Orden::Para);
    motor.cambia(|_| {});
    motor.guarda_guia();
    VISTA.with(|x| x.borrow_mut().take());
    // Da tiempo a despedirse del receptor y liberar el sintonizador.
    std::thread::sleep(Duration::from_millis(500));
    if let Some(c) = motor.cliente() {
        c.cierra();
    }
    r
}

#[cfg(not(target_os = "android"))]
pub fn escritorio() {
    if let Err(e) = abre(ajustes::carpeta(), false) {
        eprintln!("no se puede abrir la ventana: {e}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    use slint::android::android_activity::{MainEvent, PollEvent, WindowManagerFlags};
    video::prepara_android(app.vm_as_ptr() as *mut _);
    app.set_window_flags(WindowManagerFlags::KEEP_SCREEN_ON, WindowManagerFlags::empty());
    let dir = app.internal_data_path().unwrap_or_else(|| "/data/local/tmp".into());
    slint::android::init_with_event_listener(app, |e| match e {
        // En segundo plano se libera el sintonizador del Viark.
        PollEvent::Main(MainEvent::Stop) => con_vista(|v| {
            v.motor.ordena(Orden::Para);
            v.motor.guarda_guia();
        }),
        PollEvent::Main(MainEvent::Start) => en_ui(|v| {
            v.motor.despertar.store(true, Relaxed);
            v.repite()
        }),
        _ => {}
    })
    .unwrap();
    abre(dir, true).unwrap();
}
