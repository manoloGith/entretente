//! Hilos de trabajo: conexión con el Viark, vídeo y guía.

use crate::ajustes::{self, Ajustes};
use crate::video::{Evento, Opciones, Reproductor};
use crate::{en_ui, Conexion};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use viark_nucleo::canales::{cuenta_cifrados, satelites, url_satip, Canal, Forma, Transpondedor};
use viark_nucleo::epg::Guia;
use viark_nucleo::protocolo::{peticion, Cliente, Fallo, AVISO_CANAL, AVISO_LISTA, PUERTO};
use viark_nucleo::registro::anota;
use viark_nucleo::puente::{self, Destino, Hola, Servidor};
use viark_nucleo::{ahora, buscar, eit, satip, xmltv};

// Primero se prueba la petición idéntica a la de G-MScreen: sin PID extra de EPG.
const FORMAS: [Forma; 3] = [Forma::Oficial, Forma::ConGuia, Forma::Generica];

pub enum Orden {
    Ver(Canal),
    Para,
    Recoge,
}

pub struct Motor {
    pub dir: PathBuf,
    pub ajustes: Mutex<Ajustes>,
    pub cliente: Mutex<Option<Arc<Cliente>>>,
    pub canales: Mutex<Arc<Vec<Canal>>>,
    pub sats: Mutex<HashMap<u32, String>>,
    tps: Mutex<HashMap<u32, Transpondedor>>,
    pub guia: Mutex<Guia>,
    pub guia_sucia: AtomicBool,
    pub volumen: Arc<AtomicU32>,
    /// Pista de audio de la reproducción en curso.
    pub pista: Mutex<Arc<AtomicI32>>,
    pub nombres_pistas: Mutex<Vec<String>>,
    pub escaneando: AtomicBool,
    /// Corta lo que esté haciendo el hilo de vídeo.
    corta: Mutex<Arc<AtomicBool>>,
    ordenes: Sender<Orden>,
    /// El usuario quiere ver la tele: si el Viark está en reposo, se enciende.
    /// En las reconexiones automáticas no, para no contradecir a quien lo apagó.
    pub despertar: AtomicBool,
    /// Despierta al hilo de conexión para buscar ya.
    busca_ya: AtomicBool,
    pub cuadro: Mutex<Option<crate::video::Imagen>>,
    pub movil: bool,
    /// Índice en FORMAS de la petición que aceptó este receptor.
    forma: AtomicUsize,
    /// Por dónde se llega al Viark: None si es directo.
    via: Mutex<Option<SocketAddr>>,
    destino: Destino,
    servidor: Mutex<Option<Servidor>>,
}

impl Motor {
    pub fn nuevo(dir: PathBuf, movil: bool) -> Arc<Self> {
        std::fs::create_dir_all(&dir).ok();
        let mut a: Ajustes = ajustes::lee(&dir, "ajustes.json").unwrap_or_default();
        if a.uuid.is_empty() {
            a.uuid = ajustes::uuid_nuevo();
            ajustes::guarda(&dir, "ajustes.json", &a);
        }
        let mut guia: Guia = ajustes::lee(&dir, "guia.json").unwrap_or_default();
        guia.limpia(ahora());
        let (tx, rx) = channel();
        let m = Arc::new(Motor {
            volumen: Arc::new(AtomicU32::new(a.volumen.to_bits())),
            canales: Mutex::new(Arc::new(ajustes::lee(&dir, "canales.json").unwrap_or_default())),
            sats: Mutex::new(ajustes::lee(&dir, "satelites.json").unwrap_or_default()),
            tps: Default::default(),
            guia: Mutex::new(guia),
            guia_sucia: AtomicBool::new(true),
            ajustes: Mutex::new(a),
            cliente: Default::default(),
            pista: Default::default(),
            nombres_pistas: Default::default(),
            escaneando: AtomicBool::new(false),
            corta: Default::default(),
            ordenes: tx,
            despertar: AtomicBool::new(true),
            busca_ya: AtomicBool::new(false),
            cuadro: Default::default(),
            movil,
            forma: AtomicUsize::new(0),
            via: Default::default(),
            destino: Default::default(),
            servidor: Default::default(),
            dir,
        });
        let (a, b) = (m.clone(), m.clone());
        std::thread::spawn(move || a.hilo_conexion());
        std::thread::spawn(move || b.hilo_video(rx));
        m
    }

    pub fn cambia(&self, f: impl FnOnce(&mut Ajustes)) {
        let mut a = self.ajustes.lock().unwrap();
        f(&mut a);
        ajustes::guarda(&self.dir, "ajustes.json", &*a);
    }

    pub fn guarda_guia(&self) {
        let mut g = self.guia.lock().unwrap();
        g.limpia(ahora());
        ajustes::guarda(&self.dir, "guia.json", &*g);
    }

    /// Enciende o apaga el puente según los ajustes.
    pub fn comparte(&self) {
        let quiere = self.ajustes.lock().unwrap().compartir && !self.movil;
        let mut s = self.servidor.lock().unwrap();
        if !quiere {
            s.take();
        } else if s.is_none() {
            match Servidor::arranca(self.destino.clone()) {
                Ok(x) => *s = Some(x),
                Err(e) => anota(format!("puente: {e}")),
            }
        }
        let t = match (quiere, s.is_some(), puente::mis_direcciones().first()) {
            (false, ..) => String::new(),
            (_, false, _) => "No se ha podido activar: puede que ya haya otro puente en este ordenador.".into(),
            (_, _, Some(d)) => format!("Activo en {d}. Deja la app abierta mientras estés fuera."),
            _ => "Activo, pero este ordenador no tiene Tailscale conectado.".into(),
        };
        en_ui(move |v| v.pon_puente_estado(&t));
    }

    /// Estando en casa, apunta la dirección Tailscale del puente para usarla fuera.
    fn aprende_puente(self: &Arc<Self>, serie: String) {
        let m = self.clone();
        std::thread::spawn(move || {
            let h = buscar::busca_puentes().into_iter().find(|h| (h.serie == serie || h.serie.is_empty()) && !h.tailscale.is_empty());
            if let Some(d) = h.and_then(|h| h.tailscale.into_iter().next()) {
                if m.ajustes.lock().unwrap().puente != d {
                    anota(format!("puente de casa: {d}"));
                    m.cambia(|a| a.puente = d.clone());
                    en_ui(move |v| v.pon_puente(&d));
                }
            }
        });
    }

    pub fn cliente(&self) -> Option<Arc<Cliente>> {
        self.cliente.lock().unwrap().clone().filter(|c| c.viva())
    }

    pub fn ordena(&self, o: Orden) {
        self.corta.lock().unwrap().store(true, Relaxed);
        self.ordenes.send(o).ok();
    }

    /// Ejecuta algo contra el receptor sin bloquear la interfaz.
    pub fn con_cliente(self: &Arc<Self>, f: impl FnOnce(&Cliente) -> Result<(), Fallo> + Send + 'static) {
        let m = self.clone();
        std::thread::spawn(move || {
            let e = match m.cliente() {
                Some(c) => f(&c).err().map(|e| e.to_string()),
                None => Some("el Viark no está conectado".into()),
            };
            if let Some(e) = e {
                anota(e.clone());
                en_ui(move |v| v.avisa(&e));
            }
        });
    }

    // ---------- Conexión ----------

    pub fn busca_ya(&self) {
        self.busca_ya.store(true, Relaxed);
    }

    pub fn busca_de_nuevo(&self) {
        self.cambia(|a| {
            a.ultima_ip.clear();
            a.serie.clear();
        });
        self.busca_ya.store(true, Relaxed);
        if let Some(c) = self.cliente.lock().unwrap().take() {
            c.cierra();
        }
    }

    fn estado(&self, c: Conexion, t: impl Into<String>) {
        let t = t.into();
        anota(t.clone());
        en_ui(move |v| v.pon_conexion(c, &t));
    }

    fn hilo_conexion(self: Arc<Self>) {
        let mut vueltas = 0;
        loop {
            self.busca_ya.store(false, Relaxed);
            match self.encuentra(vueltas) {
                Ok(c) => {
                    vueltas = 0;
                    let ip = c.ip;
                    let f = c.ficha.clone();
                    let via = *self.via.lock().unwrap();
                    self.cambia(|a| {
                        if via.is_none() {
                            a.ultima_ip = ip.to_string();
                        }
                        a.serie = f.serie.clone();
                    });
                    if via.is_none() {
                        let h = Hola { serie: f.serie.clone(), modelo: f.modelo.clone(), ..Default::default() };
                        *self.destino.lock().unwrap() = Some((ip, h));
                        self.aprende_puente(f.serie.clone());
                    }
                    *self.cliente.lock().unwrap() = Some(c.clone());
                    if let Err(e) = self.carga(&c) {
                        anota(format!("carga: {e}"));
                        c.cierra();
                    } else {
                        let modelo = f.modelo.clone();
                        en_ui(move |v| {
                            v.pon_receptor(&modelo);
                            v.pon_conexion(Conexion::Conectado, &match via {
                                Some(d) => format!("Conectado a través de casa ({})", d.ip()),
                                None => format!("Conectado en {ip}"),
                            });
                            v.al_conectar();
                        });
                        self.lee_actual(&c);
                    }
                    while c.viva() {
                        std::thread::sleep(Duration::from_millis(400));
                    }
                    self.cliente.lock().unwrap().take();
                    self.estado(Conexion::Buscando, "Se ha perdido la conexión. Buscando tu Viark…");
                    std::thread::sleep(Duration::from_secs(1));
                }
                Err(e) => {
                    vueltas += 1;
                    self.estado(Conexion::Nada, e);
                    let t = Instant::now();
                    while t.elapsed() < Duration::from_secs(4) && !self.busca_ya.load(Relaxed) {
                        std::thread::sleep(Duration::from_millis(200));
                    }
                }
            }
        }
    }

    fn conecta(self: &Arc<Self>, ip: IpAddr) -> Result<Arc<Cliente>, Fallo> {
        *self.via.lock().unwrap() = None;
        let uuid = self.ajustes.lock().unwrap().uuid.clone();
        Cliente::conecta(SocketAddr::new(ip, PUERTO), "Viark TV", &uuid, self.avisos())
    }

    fn conecta_puente(self: &Arc<Self>, dir: SocketAddr) -> Result<Arc<Cliente>, Fallo> {
        let uuid = self.ajustes.lock().unwrap().uuid.clone();
        let c = Cliente::entra(puente::control(dir)?, dir.ip(), "Viark TV", &uuid, self.avisos())?;
        *self.via.lock().unwrap() = Some(dir);
        Ok(c)
    }

    fn avisos(self: &Arc<Self>) -> impl Fn(u32) + Send + 'static {
        let debil = Arc::downgrade(self);
        move |aviso| {
            let Some(m) = debil.upgrade() else { return };
            // Aquí no se puede preguntar nada: es el hilo que lee respuestas.
            if aviso == AVISO_CANAL || aviso == AVISO_LISTA {
                std::thread::spawn(move || {
                    if let Some(c) = m.cliente() {
                        if aviso == AVISO_LISTA {
                            m.carga(&c).ok();
                        }
                        m.lee_actual(&c);
                    }
                });
            }
        }
    }

    fn encuentra(self: &Arc<Self>, vueltas: u32) -> Result<Arc<Cliente>, String> {
        let (fija, ultima, serie, casa) = {
            let a = self.ajustes.lock().unwrap();
            (a.ip_fija.clone(), a.ultima_ip.clone(), a.serie.clone(), a.puente.clone())
        };
        if let Ok(ip) = fija.parse::<IpAddr>() {
            self.estado(Conexion::Conectando, format!("Conectando con {ip}…"));
            match self.conecta(ip) {
                Ok(c) => return Ok(c),
                Err(e) if casa.is_empty() => return Err(format!("No responde el Viark en {ip}: {e}")),
                Err(e) => anota(format!("{ip}: {e}")),
            }
        }
        // Lo normal: sigue donde estaba y se entra en el acto.
        if let Ok(ip) = ultima.parse::<IpAddr>() {
            self.estado(Conexion::Conectando, "Conectando con tu Viark…");
            match self.conecta(ip) {
                Ok(c) if serie.is_empty() || c.ficha.serie == serie => return Ok(c),
                Ok(_) => anota("en esa dirección hay ahora otro receptor"),
                Err(e) => anota(format!("{ip}: {e}")),
            }
        }
        if vueltas == 0 {
            self.estado(Conexion::Buscando, "Buscando tu Viark en la red…");
        }
        let s = serie.clone();
        let v = buscar::busca(Duration::from_secs(if casa.is_empty() { 7 } else { 4 }), move |h| {
            h.ficha.as_ref().is_some_and(|f| s.is_empty() || f.serie == s)
        });
        let mut motivo = "No aparece ningún Viark en la red.".to_string();
        let suyo = |h: &buscar::Hallado| h.ficha.as_ref().is_some_and(|f| f.serie == serie);
        let mut v = v;
        v.sort_by_key(|h| !suyo(h));
        // Si el tuyo no está en esta red, estás fuera: se entra por casa.
        if !casa.is_empty() && !v.first().is_some_and(suyo) {
            self.estado(Conexion::Conectando, "Conectando con casa por Tailscale…");
            let r = puente::resuelve(&casa)
                .ok_or(Fallo::Conexion("no se encuentra ese equipo".into()))
                .and_then(|d| self.conecta_puente(d));
            match r {
                Ok(c) => return Ok(c),
                Err(e) => {
                    anota(format!("puente {casa}: {e}"));
                    motivo = "No aparece el Viark en esta red ni responde el ordenador de casa. Comprueba que Tailscale está conectado en los dos.".into();
                }
            }
        }
        for h in v {
            match self.conecta(h.ip) {
                Ok(c) => return Ok(c),
                Err(e) => {
                    anota(format!("{}: {e}", h.ip));
                    if h.ficha.is_some() {
                        motivo = format!("He encontrado el Viark en {}, pero no deja entrar: {e}", h.ip);
                    }
                }
            }
        }
        Err(motivo)
    }

    fn carga(&self, c: &Cliente) -> Result<(), Fallo> {
        let hay = !self.canales.lock().unwrap().is_empty();
        let crudos = c.canales(|n, t| {
            if !hay {
                en_ui(move |v| v.pon_conexion(Conexion::Conectando, &format!("Cargando canales: {n} de {t}")));
            }
        })?;
        if let Some(x) = crudos.first() {
            anota(format!("primer canal: {x}"));
        }
        let v: Vec<Canal> = crudos.iter().filter_map(Canal::de_json).collect();
        anota(format!("{} canales", v.len()));
        match c.lista(peticion::SATELITES) {
            Ok(s) => {
                let s = satelites(&s);
                ajustes::guarda(&self.dir, "satelites.json", &s);
                *self.sats.lock().unwrap() = s;
            }
            Err(e) => anota(format!("satélites: {e}")),
        }
        match c.lista(peticion::TRANSPONDEDORES) {
            Ok(t) => {
                if let Some(x) = t.first() {
                    anota(format!("{} transpondedores; el primero: {x}", t.len()));
                }
                *self.tps.lock().unwrap() = t.iter().filter_map(Transpondedor::de_json).map(|t| (t.indice, t)).collect();
            }
            Err(e) => anota(format!("transpondedores: {e}")),
        }
        if !v.is_empty() {
            ajustes::guarda(&self.dir, "canales.json", &v);
            *self.canales.lock().unwrap() = Arc::new(v);
        }
        en_ui(|v| v.canales_nuevos());
        Ok(())
    }

    fn lee_actual(&self, c: &Cliente) {
        if let Ok(Some(id)) = c.canal_actual() {
            let n = self.canales.lock().unwrap().iter().find(|c| c.id == id).map(|c| c.nombre.clone());
            en_ui(move |v| v.pon_en_la_tele(&n.unwrap_or_default()));
        }
    }

    // ---------- Vídeo ----------

    fn hilo_video(self: Arc<Self>, rx: Receiver<Orden>) {
        let mut pendiente = None;
        loop {
            let Some(mut o) = pendiente.take().or_else(|| rx.recv().ok()) else { return };
            // Al hacer zapping rápido solo interesa el último canal.
            while let Ok(n) = rx.try_recv() {
                o = n;
            }
            let para = Arc::new(AtomicBool::new(false));
            *self.corta.lock().unwrap() = para.clone();
            // Por si entró una orden justo antes de instalar el nuevo corte.
            if let Ok(n) = rx.try_recv() {
                pendiente = Some(n);
                continue;
            }
            match o {
                Orden::Para => {}
                Orden::Ver(c) => {
                    self.ve(&c, &para);
                    if let Some(x) = self.cliente() {
                        x.para_video();
                    }
                }
                Orden::Recoge => self.recoge(&para),
            }
        }
    }

    fn recibe(&self, url: &str, para: &Arc<AtomicBool>, entrega: impl FnMut(&[u8])) -> std::io::Result<bool> {
        let via = *self.via.lock().unwrap();
        match via {
            Some(d) => puente::recibe(d, url, para, entrega),
            None => satip::recibe(url, para, entrega),
        }
    }

    fn url(&self, c: &Canal, forma: Forma) -> Result<String, String> {
        let x = self.cliente().ok_or("El Viark no está conectado")?;
        match x.prepara_video(&c.id, c.radio) {
            Ok(Some(u)) if forma != Forma::Generica => return Ok(u),
            Ok(_) => {}
            Err(e @ Fallo::Rechazo(_, 9 | 16)) => return Err(e.to_string()),
            Err(e) => anota(format!("1009: {e}")),
        }
        let t = self.tps.lock().unwrap().get(&c.transpondedor()).cloned();
        let t = t.ok_or("El Viark no ha dicho en qué frecuencia está este canal")?;
        anota(format!("{c:?} en {t:?}"));
        Ok(url_satip(&x.ip.to_string(), c, &t, forma))
    }

    /// Pone el canal en la tele si la frecuencia no es la que está viendo.
    ///
    /// El Viark SAT 4K tiene un solo sintonizador: por red únicamente envía
    /// canales de la frecuencia activa y al resto contesta 907 o no manda nada.
    fn acompana_tele(&self, c: &Canal, para: &AtomicBool) -> Result<(), String> {
        let x = self.cliente().ok_or("El Viark no está conectado")?;
        self.enciende(&x)?;
        if !self.ajustes.lock().unwrap().cambia_tele {
            return Ok(());
        }
        // G-MScreen envía siempre SINTONIZAR (request 1000) antes de abrir
        // la sesión RTSP, incluso si el canal ya pertenece al TP activo.
        x.sintoniza(&c.id, c.radio).map_err(|e| e.to_string())?;
        anota(format!("request 1000: sintonizando {} ({})", c.nombre, c.id));

        // Esperar a que el receptor confirme el cambio antes de pedir el stream.
        // Algunos firmwares tardan unos segundos en actualizar CANAL_ACTUAL.
        let mut confirmado = false;
        for _ in 0..25 {
            if para.load(Relaxed) {
                return Ok(());
            }
            if x.canal_actual().ok().flatten().as_deref() == Some(c.id.as_str()) {
                confirmado = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        if confirmado {
            anota(format!("canal confirmado por el Viark: {}", c.nombre));
        } else {
            // La respuesta positiva a 1000 ya confirma que aceptó la orden.
            // No todos los firmwares actualizan a tiempo la consulta de canal.
            anota(format!("aviso: CANAL_ACTUAL no confirmó {} en 5 segundos; se continúa", c.nombre));
        }
        Ok(())
    }

    fn enciende(&self, x: &Cliente) -> Result<(), String> {
        if x.encendido() == Some(false) {
            if !self.despertar.swap(false, Relaxed) {
                return Err("El Viark está en reposo. Elige un canal para encenderlo".into());
            }
            en_ui(|v| v.pon_tarea("Encendiendo el Viark…", false));
            let r = x.despierta();
            en_ui(|v| v.pon_tarea("", false));
            r.map_err(|e| e.to_string())?;
        }
        self.despertar.store(false, Relaxed);
        Ok(())
    }

    fn ve(self: &Arc<Self>, c: &Canal, para: &Arc<AtomicBool>) {
        let primera = self.forma.load(Relaxed);
        let mut forma = primera;
        if let Err(e) = self.acompana_tele(c, para) {
            return en_ui(move |v| v.falla(&e));
        }
        // La sintonización ya se hizo antes de SETUP, como en G-MScreen.
        let mut en_tele = true;
        let mut cortes = 0;
        while !para.load(Relaxed) {
            let url = match self.url(c, FORMAS[forma]) {
                Ok(u) => u,
                Err(e) => return en_ui(move |v| v.falla(&e)),
            };
            let op = Opciones {
                programa: c.programa(),
                hardware: self.ajustes.lock().unwrap().hardware,
                max: if self.movil { (1280, 720) } else { (1920, 1080) },
                fluido: !self.movil,
                volumen: self.volumen.clone(),
            };
            let (tx, rx) = sync_channel::<Vec<u8>>(6000);
            let m = self.clone();
            let p = para.clone();
            let cifrado = Arc::new(AtomicBool::new(false));
            let ci = cifrado.clone();
            let rep = Reproductor::arranca(rx, op, move |e| {
                if !p.load(Relaxed) && !ci.load(Relaxed) {
                    m.evento(e)
                }
            });
            *self.pista.lock().unwrap() = rep.pista.clone();
            let mut lector = eit::Lector::default();
            let ini = Instant::now();
            let mut tx = Some(tx);
            let (mut vistos, mut cerrados) = (0u64, 0u64);
            let mut pids_av = Vec::with_capacity(1 + c.pids_audio.len());
            if (1..8191).contains(&c.pid_video) {
                pids_av.push(c.pid_video);
            }
            pids_av.extend(c.pids_audio.iter().copied().filter(|pid| (1..8191).contains(pid)));
            pids_av.sort_unstable();
            pids_av.dedup();

            // Diagnóstico temporal: observar 20 s completos, sin concluir por
            // los primeros 3.000 paquetes. Se cuentan también PAT/PMT y PID AV.
            let mut diag_inicio = Instant::now();
            let mut diag_ts = 0u64;
            let mut diag_pat = 0u64;
            let mut diag_pmt = 0u64;
            let mut diag_video = 0u64;
            let mut diag_audio = 0u64;
            let mut diag_segundo = 0u32;
            let mut cifrado_informado = false;
            let r = self.recibe(&url, para, |ts| {
                if vistos == 0 {
                    // Esta manera de pedirlo funciona: se empieza por ella la próxima vez.
                    self.forma.store(forma, Relaxed);
                }
                self.lee_guia(&mut lector, ts, c);
                let (n, k) = cuenta_cifrados(ts, &pids_av);
                vistos += n as u64;
                cerrados += k as u64;

                for p in ts.chunks_exact(188) {
                    if p[0] != 0x47 || p[1] & 0x80 != 0 { continue; }
                    let pid = (u16::from(p[1] & 0x1f) << 8) | u16::from(p[2]);
                    let control = (p[3] >> 4) & 3;
                    if control == 0 { continue; }
                    diag_ts += 1;
                    if pid == 0 { diag_pat += 1; }
                    if pid == c.pid_pmt { diag_pmt += 1; }
                    if pid == c.pid_video { diag_video += 1; }
                    if c.pids_audio.contains(&pid) { diag_audio += 1; }
                }

                if diag_inicio.elapsed() >= Duration::from_secs(1) && diag_segundo < 20 {
                    diag_segundo += 1;
                    let pct = if vistos == 0 { 0 } else { (cerrados * 100 / vistos) as u32 };
                    anota(format!(
                        "diagnóstico {} s: TS={diag_ts}, PAT={diag_pat}, PMT(pid {} )={diag_pmt}, vídeo(pid {})={diag_video}, audio={diag_audio}, AV cifrado={cerrados}/{vistos} ({pct}%)",
                        diag_segundo, c.pid_pmt, c.pid_video
                    ));
                    diag_inicio = Instant::now();
                    diag_ts = 0;
                    diag_pat = 0;
                    diag_pmt = 0;
                    diag_video = 0;
                    diag_audio = 0;
                }

                if diag_segundo >= 20 && !cifrado_informado && vistos >= 3000 && cerrados * 10 > vistos * 6 {
                    cifrado_informado = true;
                    cifrado.store(true, Relaxed);
                    tx = None;
                    anota(format!("diagnóstico final {}: {cerrados} de {vistos} paquetes AV marcados como cifrados", c.nombre));
                    en_ui(|v| v.falla("El flujo recibido sigue marcado como cifrado tras 20 segundos. Se ha guardado el diagnóstico."));
                }
                if let Some(tx) = &tx {
                    tx.try_send(ts.to_vec()).ok();
                }
            });
            drop(tx);
            drop(rep);
            if para.load(Relaxed) {
                return;
            }
            match r {
                Ok(true) => return,
                // Rechazado o sin datos: se prueba de otra manera antes de rendirse.
                Ok(false) | Err(_) if (r.is_ok() || r.as_ref().is_err_and(satip::es_rechazo)) => {
                    let e = r.err().map(|e| e.to_string());
                    anota(format!("{:?} no sirve para {}", FORMAS[forma], c.nombre));
                    if !en_tele && forma + 1 < FORMAS.len() {
                        forma += 1;
                        continue;
                    }
                    // Aun en la misma frecuencia puede exigir que sea el canal puesto.
                    if !en_tele && self.ajustes.lock().unwrap().cambia_tele {
                        en_tele = true;
                        forma = primera.max(1);
                        if let Some(x) = self.cliente() {
                            match x.sintoniza(&c.id, c.radio) {
                                Ok(()) => {
                                    anota("se pone el canal en la tele y se repite");
                                    std::thread::sleep(Duration::from_millis(2500));
                                    continue;
                                }
                                Err(e) => anota(format!("sintonizar: {e}")),
                            }
                        }
                    }
                    let t = match e {
                        Some(e) => format!("El Viark no quiere enviar este canal ({e}). Si la tele está en otro canal, activa «Cambiar la tele si hace falta». En Ajustes, «Ver diagnóstico» guarda los detalles."),
                        None => "El Viark no envía la imagen de este canal. Puede que no llegue la señal o que el cortafuegos de este equipo no deje entrar a Viark TV.".into(),
                    };
                    return en_ui(move |v| v.falla(&t));
                }
                Ok(false) => return,
                Err(e) => {
                    anota(format!("vídeo: {e}"));
                    if ini.elapsed() > Duration::from_secs(60) {
                        cortes = 0;
                    }
                    cortes += 1;
                    if cortes > 3 {
                        let t = format!("No se puede ver el canal: {e}");
                        return en_ui(move |v| v.falla(&t));
                    }
                    en_ui(|v| v.recuperando());
                    std::thread::sleep(Duration::from_millis(700));
                }
            }
        }
    }

    fn evento(self: &Arc<Self>, e: Evento) {
        match e {
            Evento::Imagen(i) => {
                // Si la interfaz va retrasada se queda solo con la última.
                let habia = self.cuadro.lock().unwrap().replace(i).is_some();
                if !habia {
                    let m = self.clone();
                    en_ui(move |v| {
                        let i = m.cuadro.lock().unwrap().take();
                        if let Some(i) = i {
                            v.pinta(i);
                        }
                    });
                }
            }
            Evento::Listo(d, p) => {
                *self.nombres_pistas.lock().unwrap() = p.clone();
                en_ui(move |v| v.listo(&d, &p));
            }
            Evento::Fallo(t) => en_ui(move |v| v.falla(&format!("No se puede ver el canal: {t}"))),
        }
    }

    fn lee_guia(&self, l: &mut eit::Lector, ts: &[u8], c: &Canal) {
        let antes = l.tsid;
        let mut tandas = vec![];
        l.mete(ts, |t| tandas.push(t));
        if tandas.is_empty() && l.tsid == antes {
            return;
        }
        let mut g = self.guia.lock().unwrap();
        if let Some(t) = l.tsid.filter(|_| l.tsid != antes) {
            g.aprende_tp(c, t);
        }
        for t in tandas {
            g.mete(c.satelite(), t);
        }
        self.guia_sucia.store(true, Relaxed);
    }

    // ---------- Guía ----------

    /// Recorre los transpondedores recogiendo la programación de cada uno.
    fn recoge(&self, para: &Arc<AtomicBool>) {
        self.escaneando.store(true, Relaxed);
        self.despertar.store(true, Relaxed);
        let favs: HashSet<String> = self.ajustes.lock().unwrap().favoritos.iter().cloned().collect();
        let mut cs: Vec<Canal> = self.canales.lock().unwrap().iter().filter(|c| !c.bloqueado).cloned().collect();
        // La guía viaja sin cifrar, también la de los canales con candado.
        cs.sort_by_key(|c| (!favs.contains(&c.id), c.radio, c.numero));
        let mut vistos = HashSet::new();
        cs.retain(|c| vistos.insert((c.satelite(), c.transpondedor())));
        let total = cs.len();
        let mut fin = "Guía al día.".to_string();
        let previo = self.cliente().and_then(|x| x.canal_actual().ok().flatten());
        for (i, c) in cs.iter().enumerate() {
            let t = format!("Recogiendo la guía: {} de {total}, unos {} min", i + 1, ((total - i) * 17).div_ceil(60));
            en_ui(move |v| v.pon_tarea(&t, true));
            if let Err(e) = self.acompana_tele(c, para) {
                if self.cliente().is_none() {
                    fin = e;
                    break;
                }
                anota(format!("guía de {}: {e}", c.nombre));
                continue;
            }
            let url = match self.url(c, FORMAS[self.forma.load(Relaxed)]) {
                Ok(u) => u,
                Err(e) => {
                    fin = e;
                    break;
                }
            };
            let basta = Arc::new(AtomicBool::new(false));
            let mut l = eit::Lector::default();
            let ini = Instant::now();
            let r = self.recibe(&url, &basta, |ts| {
                self.lee_guia(&mut l, ts, c);
                if ini.elapsed() > Duration::from_secs(12) || para.load(Relaxed) {
                    basta.store(true, Relaxed);
                }
            });
            if let Err(e) = r {
                anota(format!("guía de {}: {e}", c.nombre));
            }
            if para.load(Relaxed) {
                fin = String::new();
                break;
            }
        }
        if let Some(x) = self.cliente() {
            x.para_video();
            // La tele vuelve a lo que estuviera viendo.
            let cs = self.canales.lock().unwrap().clone();
            if let Some(o) = previo.and_then(|id| cs.iter().find(|o| o.id == id)) {
                x.sintoniza(&o.id, o.radio).ok();
            }
        }
        self.escaneando.store(false, Relaxed);
        self.guarda_guia();
        let sigue = !para.load(Relaxed);
        en_ui(move |v| {
            v.pon_tarea("", false);
            if !fin.is_empty() {
                v.avisa(&fin);
            }
            if sigue {
                v.repite();
            }
        });
    }

    pub fn baja_xmltv(self: &Arc<Self>) {
        let url = self.ajustes.lock().unwrap().xmltv.clone();
        if url.is_empty() {
            return;
        }
        let m = self.clone();
        std::thread::spawn(move || {
            en_ui(|v| v.pon_tarea("Descargando la guía de internet…", false));
            let t = match xmltv::descarga(&url) {
                Ok(d) => {
                    let cs = m.canales.lock().unwrap().clone();
                    let n = cs.iter().filter(|c| d.contains_key(&viark_nucleo::epg::normaliza(&c.nombre))).count();
                    m.guia.lock().unwrap().pon_xmltv(d);
                    m.guia_sucia.store(true, Relaxed);
                    m.guarda_guia();
                    format!("Guía de internet descargada: coincide con {n} canales.")
                }
                Err(e) => format!("No se ha podido descargar la guía: {e}"),
            };
            anota(t.clone());
            en_ui(move |v| v.pon_tarea(&t, false));
        });
    }
}
