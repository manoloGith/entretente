//! Reproductor: recibe TS, lo separa y descodifica con FFmpeg y entrega imágenes.
//!
//! Hilo lector -> (audio, vídeo) por colas acotadas. La imagen sigue al sonido.

use crate::audio::Altavoz;
use ffmpeg_sys_next as ff;
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::ffi::{c_int, c_void, CStr, CString};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use viark_nucleo::registro::anota;

pub type Imagen = SharedPixelBuffer<Rgba8Pixel>;

pub enum Evento {
    Imagen(Imagen),
    /// Descripción del vídeo y nombre de cada pista de audio.
    Listo(String, Vec<String>),
    Fallo(String),
}

#[derive(Clone)]
pub struct Opciones {
    pub programa: u16,
    pub hardware: bool,
    pub max: (u32, u32),
    /// 50 imágenes por segundo al desentrelazar; más fluido y más costoso.
    pub fluido: bool,
    pub volumen: Arc<AtomicU32>,
}

pub struct Reproductor {
    para: Arc<AtomicBool>,
    pub pista: Arc<AtomicI32>,
    hilo: Option<JoinHandle<()>>,
}

impl Reproductor {
    /// `entrada` trae TS; al cerrarse el otro extremo termina la reproducción.
    pub fn arranca(
        entrada: Receiver<Vec<u8>>,
        op: Opciones,
        sale: impl Fn(Evento) + Send + Sync + 'static,
    ) -> Self {
        let para = Arc::new(AtomicBool::new(false));
        let pista = Arc::new(AtomicI32::new(0));
        let (p, t) = (para.clone(), pista.clone());
        let hilo = std::thread::spawn(move || {
            let sale: Arc<dyn Fn(Evento) + Send + Sync> = Arc::new(sale);
            if let Err(e) = unsafe { separa(entrada, op, p.clone(), t, sale.clone()) } {
                if !p.load(Ordering::Relaxed) {
                    anota(format!("reproductor: {e}"));
                    sale(Evento::Fallo(e));
                }
            }
        });
        Self { para, pista, hilo: Some(hilo) }
    }
}

impl Drop for Reproductor {
    fn drop(&mut self) {
        self.para.store(true, Ordering::Relaxed);
        if let Some(h) = self.hilo.take() {
            h.join().ok();
        }
    }
}

fn error(c: c_int) -> String {
    let mut b = [0 as std::ffi::c_char; 128];
    unsafe {
        ff::av_strerror(c, b.as_mut_ptr(), b.len());
        CStr::from_ptr(b.as_ptr()).to_string_lossy().into_owned()
    }
}
fn ok(c: c_int, que: &str) -> Result<c_int, String> {
    if c < 0 { Err(format!("{que}: {}", error(c))) } else { Ok(c) }
}

/// Punteros de FFmpeg con dueño único que se liberan solos.
macro_rules! caja {
    ($n:ident, $t:ty, $crea:expr, $libera:path) => {
        struct $n(*mut $t);
        unsafe impl Send for $n {}
        #[allow(dead_code, unused_unsafe)]
        impl $n {
            fn nuevo() -> Self {
                Self(unsafe { $crea })
            }
        }
        impl Drop for $n {
            fn drop(&mut self) {
                unsafe { $libera(&mut self.0) }
            }
        }
    };
}
caja!(Paquete, ff::AVPacket, ff::av_packet_alloc(), ff::av_packet_free);
caja!(Cuadro, ff::AVFrame, ff::av_frame_alloc(), ff::av_frame_free);
caja!(Codec, ff::AVCodecContext, null_mut(), ff::avcodec_free_context);
caja!(Param, ff::AVCodecParameters, ff::avcodec_parameters_alloc(), ff::avcodec_parameters_free);
caja!(Grafo, ff::AVFilterGraph, ff::avfilter_graph_alloc(), ff::avfilter_graph_free);

struct Pista {
    param: Param,
    base: f64,
    tb: ff::AVRational,
}
unsafe impl Send for Pista {}

enum Orden {
    Abre(Pista),
    Trozo(Paquete),
}

struct Entrada {
    rx: Receiver<Vec<u8>>,
    buf: Vec<u8>,
    pos: usize,
    para: Arc<AtomicBool>,
}

unsafe extern "C" fn lee(op: *mut c_void, d: *mut u8, n: c_int) -> c_int {
    let e = &mut *(op as *mut Entrada);
    while e.pos >= e.buf.len() {
        if e.para.load(Ordering::Relaxed) {
            return ff::AVERROR_EOF;
        }
        match e.rx.recv_timeout(Duration::from_millis(100)) {
            Ok(b) => (e.buf, e.pos) = (b, 0),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return ff::AVERROR_EOF,
        }
    }
    let k = (n as usize).min(e.buf.len() - e.pos);
    std::ptr::copy_nonoverlapping(e.buf.as_ptr().add(e.pos), d, k);
    e.pos += k;
    k as c_int
}

/// Contexto de lectura con su E/S propia.
struct Formato {
    ctx: *mut ff::AVFormatContext,
    io: *mut ff::AVIOContext,
    ent: *mut Entrada,
}
impl Drop for Formato {
    fn drop(&mut self) {
        unsafe {
            ff::avformat_close_input(&mut self.ctx);
            if !self.io.is_null() {
                ff::av_freep(&mut (*self.io).buffer as *mut _ as *mut c_void);
                ff::avio_context_free(&mut self.io);
            }
            drop(Box::from_raw(self.ent));
        }
    }
}

unsafe fn separa(
    rx: Receiver<Vec<u8>>,
    op: Opciones,
    para: Arc<AtomicBool>,
    pista: Arc<AtomicI32>,
    sale: Arc<dyn Fn(Evento) + Send + Sync>,
) -> Result<(), String> {
    ff::av_log_set_level(ff::AV_LOG_FATAL);
    let ent = Box::into_raw(Box::new(Entrada { rx, buf: vec![], pos: 0, para: para.clone() }));
    let mut f = Formato { ctx: null_mut(), io: null_mut(), ent };
    const T: usize = 188 * 64;
    f.io = ff::avio_alloc_context(ff::av_malloc(T) as *mut u8, T as c_int, 0, ent as *mut c_void, Some(lee), None, None);
    f.ctx = ff::avformat_alloc_context();
    (*f.ctx).pb = f.io;
    (*f.ctx).flags |= ff::AVFMT_FLAG_CUSTOM_IO as c_int;
    (*f.ctx).probesize = 3_000_000;
    (*f.ctx).max_analyze_duration = 2_000_000;
    let ts = ff::av_find_input_format(c"mpegts".as_ptr());
    ok(ff::avformat_open_input(&mut f.ctx, c"".as_ptr(), ts, null_mut()), "no llega señal")?;
    ok(ff::avformat_find_stream_info(f.ctx, null_mut()), "señal no reconocida")?;

    let todos = std::slice::from_raw_parts((*f.ctx).streams, (*f.ctx).nb_streams as usize);
    let mut indices: Vec<usize> = vec![];
    for i in 0..(*f.ctx).nb_programs as usize {
        let p = *(*f.ctx).programs.add(i);
        if (*p).id == op.programa as c_int {
            indices = (0..(*p).nb_stream_indexes as usize).map(|k| *(*p).stream_index.add(k) as usize).collect();
        }
    }
    let de_tipo = |lista: &[usize], t: ff::AVMediaType| -> Vec<usize> {
        lista.iter().copied().filter(|i| (*(*todos[*i]).codecpar).codec_type == t).collect()
    };
    let all: Vec<usize> = (0..todos.len()).collect();
    let (tv, ta) = (ff::AVMediaType::AVMEDIA_TYPE_VIDEO, ff::AVMediaType::AVMEDIA_TYPE_AUDIO);
    if de_tipo(&indices, tv).is_empty() && de_tipo(&indices, ta).is_empty() {
        indices = all;
    }
    let video = de_tipo(&indices, tv).into_iter().next();
    let audios: Vec<usize> =
        de_tipo(&indices, ta).into_iter().filter(|i| (*(*todos[*i]).codecpar).sample_rate > 0).collect();
    if video.is_none() && audios.is_empty() {
        return Err("el canal no emite imagen ni sonido que se pueda ver (¿codificado?)".into());
    }

    let nombre_codec = |i: usize| CStr::from_ptr(ff::avcodec_get_name((*(*todos[i]).codecpar).codec_id)).to_string_lossy().to_uppercase();
    let nombres = audios
        .iter()
        .enumerate()
        .map(|(n, i)| {
            let l = ff::av_dict_get((*todos[*i]).metadata, c"language".as_ptr(), null(), 0);
            let l = if l.is_null() { format!("pista {}", n + 1) } else { CStr::from_ptr((*l).value).to_string_lossy().into_owned() };
            format!("{} {}", idioma(&l), nombre_codec(*i))
        })
        .collect();
    let desc = video
        .map(|i| {
            let p = (*todos[i]).codecpar;
            format!("{}×{} {}", (*p).width, (*p).height, nombre_codec(i).replace("MPEG2VIDEO", "MPEG-2"))
        })
        .unwrap_or_else(|| "Radio".into());
    anota(format!("señal: {desc}, {} audio(s)", audios.len()));

    let abre = |i: usize| -> Pista {
        let s = todos[i];
        let param = Param::nuevo();
        ff::avcodec_parameters_copy(param.0, (*s).codecpar);
        let tb = (*s).time_base;
        Pista { param, base: tb.num as f64 / tb.den as f64, tb }
    };

    let altavoz: Arc<std::sync::OnceLock<Option<Arc<crate::audio::Mezcla>>>> = Default::default();
    let mut colas: (Option<SyncSender<Orden>>, Option<SyncSender<Orden>>) = (None, None);
    let mut hilos = vec![];
    if audios.is_empty() {
        altavoz.set(None).ok();
    } else {
        let (tx, rx) = sync_channel(800);
        colas.1 = Some(tx);
        let (p, a, v) = (para.clone(), altavoz.clone(), op.volumen.clone());
        hilos.push(std::thread::spawn(move || {
            if let Err(e) = unsafe { hilo_audio(rx, v, &a, &p) } {
                anota(format!("audio: {e}"));
            }
            a.set(None).ok();
        }));
    }
    if let Some(i) = video {
        let (tx, rx) = sync_channel(800);
        tx.send(Orden::Abre(abre(i))).ok();
        colas.0 = Some(tx);
        let (p, a, s, o) = (para.clone(), altavoz.clone(), sale.clone(), op.clone());
        hilos.push(std::thread::spawn(move || {
            if let Err(e) = unsafe { hilo_video(rx, o, &a, &p, &s) } {
                if !p.load(Ordering::Relaxed) {
                    anota(format!("vídeo: {e}"));
                    s(Evento::Fallo(e));
                }
            }
        }));
    }
    sale(Evento::Listo(desc, nombres));

    let mut actual = None;
    let mut fin = Ok(());
    while !para.load(Ordering::Relaxed) {
        let q = Paquete::nuevo();
        let r = ff::av_read_frame(f.ctx, q.0);
        if r < 0 {
            if r != ff::AVERROR_EOF && r != ff::AVERROR(ff::EAGAIN) {
                fin = Err(error(r));
            }
            break;
        }
        let n = (*q.0).stream_index as usize;
        if !audios.is_empty() {
            let quiero = audios[pista.load(Ordering::Relaxed).max(0) as usize % audios.len()];
            if actual != Some(quiero) {
                actual = Some(quiero);
                manda(&colas.1, Orden::Abre(abre(quiero)), &para);
            }
        }
        if Some(n) == video {
            manda(&colas.0, Orden::Trozo(q), &para);
        } else if Some(n) == actual {
            manda(&colas.1, Orden::Trozo(q), &para);
        }
    }
    drop(colas);
    for h in hilos {
        h.join().ok();
    }
    fin
}

/// Espera hueco en la cola, pero sin quedarse colgado al parar.
fn manda(c: &Option<SyncSender<Orden>>, mut o: Orden, para: &AtomicBool) {
    use std::sync::mpsc::TrySendError::*;
    let Some(c) = c else { return };
    while !para.load(Ordering::Relaxed) {
        match c.try_send(o) {
            Err(Full(x)) => o = x,
            _ => return,
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn idioma(c: &str) -> String {
    match c {
        "spa" | "esp" | "cas" => "Español",
        "cat" => "Catalán",
        "glg" => "Gallego",
        "baq" | "eus" => "Euskera",
        "eng" => "Inglés",
        "fre" | "fra" => "Francés",
        "ger" | "deu" => "Alemán",
        "ita" => "Italiano",
        "por" => "Portugués",
        "ara" => "Árabe",
        "qaa" | "mis" | "mul" | "und" => "Versión original",
        o => o,
    }
    .to_string()
}

unsafe fn abre_codec(p: *mut ff::AVCodecParameters, tb: ff::AVRational, hardware: bool) -> Result<Codec, String> {
    let id = (*p).codec_id;
    let mut c = null();
    if cfg!(target_os = "android") && hardware {
        let n = match id {
            ff::AVCodecID::AV_CODEC_ID_H264 => c"h264_mediacodec",
            ff::AVCodecID::AV_CODEC_ID_HEVC => c"hevc_mediacodec",
            ff::AVCodecID::AV_CODEC_ID_MPEG2VIDEO => c"mpeg2_mediacodec",
            _ => c"",
        };
        c = ff::avcodec_find_decoder_by_name(n.as_ptr());
    }
    if c.is_null() {
        c = ff::avcodec_find_decoder(id);
    }
    if c.is_null() {
        return Err("formato no admitido".into());
    }
    let x = Codec(ff::avcodec_alloc_context3(c));
    ok(ff::avcodec_parameters_to_context(x.0, p), "parámetros")?;
    (*x.0).pkt_timebase = tb;
    (*x.0).thread_count = 0;
    #[cfg(windows)]
    if hardware && (*p).codec_type == ff::AVMediaType::AVMEDIA_TYPE_VIDEO {
        let mut d = null_mut();
        if ff::av_hwdevice_ctx_create(&mut d, ff::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA, null(), null_mut(), 0) >= 0 {
            (*x.0).hw_device_ctx = d;
            (*x.0).get_format = Some(elige_formato);
            (*x.0).thread_count = 1;
        }
    }
    ok(ff::avcodec_open2(x.0, c, null_mut()), "no se puede abrir el descodificador")?;
    Ok(x)
}

#[cfg(windows)]
unsafe extern "C" fn elige_formato(c: *mut ff::AVCodecContext, l: *const ff::AVPixelFormat) -> ff::AVPixelFormat {
    let mut p = l;
    while *p != ff::AVPixelFormat::AV_PIX_FMT_NONE {
        if *p == ff::AVPixelFormat::AV_PIX_FMT_D3D11 {
            return *p;
        }
        p = p.add(1);
    }
    ff::avcodec_default_get_format(c, l)
}

type Reloj = std::sync::OnceLock<Option<Arc<crate::audio::Mezcla>>>;

unsafe fn hilo_audio(rx: Receiver<Orden>, vol: Arc<AtomicU32>, reloj: &Reloj, para: &AtomicBool) -> Result<(), String> {
    let alt = match Altavoz::abre(vol) {
        Ok(a) => a,
        Err(e) => {
            // Sin tarjeta de sonido se ve la imagen igualmente.
            reloj.set(None).ok();
            for _ in rx {}
            return Err(e);
        }
    };
    reloj.set(Some(alt.mezcla.clone())).ok();
    let hz = alt.mezcla.frecuencia as c_int;
    let mut dec: Option<(Codec, f64)> = None;
    let mut swr: *mut ff::SwrContext = null_mut();
    let mut forma = (0, 0, 0);
    let fr = Cuadro::nuevo();
    let mut estereo: ff::AVChannelLayout = std::mem::zeroed();
    ff::av_channel_layout_default(&mut estereo, 2);
    let mut pcm: Vec<f32> = vec![];
    for o in rx {
        let q = match o {
            Orden::Abre(p) => {
                dec = match abre_codec(p.param.0, p.tb, false) {
                    Ok(c) => Some((c, p.base)),
                    Err(e) => {
                        anota(format!("audio: {e}"));
                        None
                    }
                };
                continue;
            }
            Orden::Trozo(q) => q,
        };
        let Some((c, base)) = &dec else { continue };
        ff::avcodec_send_packet(c.0, q.0);
        while ff::avcodec_receive_frame(c.0, fr.0) >= 0 {
            let f = &*fr.0;
            let ahora = (f.sample_rate, f.format, f.ch_layout.nb_channels);
            if swr.is_null() || ahora != forma {
                ff::swr_free(&mut swr);
                forma = ahora;
                let fmt: ff::AVSampleFormat = std::mem::transmute(f.format);
                let r = ff::swr_alloc_set_opts2(&mut swr, &estereo, ff::AVSampleFormat::AV_SAMPLE_FMT_FLT, hz, &f.ch_layout, fmt, f.sample_rate, 0, null_mut());
                if r < 0 || ff::swr_init(swr) < 0 {
                    ff::swr_free(&mut swr);
                    continue;
                }
            }
            let cabe = ff::swr_get_out_samples(swr, f.nb_samples).max(0);
            pcm.resize(cabe as usize * 2, 0.0);
            let mut d = pcm.as_mut_ptr() as *mut u8;
            let n = ff::swr_convert(swr, &mut d, cabe, f.extended_data as *mut *const u8, f.nb_samples);
            if n > 0 {
                let t = (f.best_effort_timestamp != ff::AV_NOPTS_VALUE).then(|| f.best_effort_timestamp as f64 * base);
                alt.mezcla.encola(&pcm[..n as usize * 2], t);
            }
        }
        while alt.mezcla.pendiente() > 1.5 && !para.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(10));
        }
        if para.load(Ordering::Relaxed) {
            break;
        }
    }
    ff::swr_free(&mut swr);
    Ok(())
}

/// Desentrelaza, corrige la proporción, reduce y pasa a RGBA.
struct Filtro {
    _g: Grafo,
    entra: *mut ff::AVFilterContext,
    sale: *mut ff::AVFilterContext,
    base: f64,
    forma: [c_int; 7],
}

fn forma(f: &ff::AVFrame) -> [c_int; 7] {
    let s = f.sample_aspect_ratio;
    [f.width, f.height, f.format, s.num, s.den, f.colorspace as c_int, f.color_range as c_int]
}

pub fn medida(w: u32, h: u32, sar: f64, max: (u32, u32)) -> (u32, u32) {
    let ancho = w as f64 * if sar > 0.0 { sar } else { 1.0 };
    let k = (max.0 as f64 / ancho).min(max.1 as f64 / h as f64).min(1.0);
    let par = |x: f64| ((x / 2.0).round() as u32 * 2).max(2);
    (par(ancho * k), par(h as f64 * k))
}

impl Filtro {
    unsafe fn nuevo(f: &ff::AVFrame, tb: ff::AVRational, op: &Opciones) -> Result<Self, String> {
        let g = Grafo::nuevo();
        let s = f.sample_aspect_ratio;
        let (sn, sd) = if s.num > 0 && s.den > 0 { (s.num, s.den) } else { (1, 1) };
        let (w, h) = medida(f.width as u32, f.height as u32, sn as f64 / sd as f64, op.max);
        let args = CString::new(format!(
            "video_size={}x{}:pix_fmt={}:time_base={}/{}:pixel_aspect={sn}/{sd}:colorspace={}:range={}",
            f.width, f.height, f.format, tb.num, tb.den, f.colorspace as c_int, f.color_range as c_int
        ))
        .unwrap();
        let (mut entra, mut sale) = (null_mut(), null_mut());
        ok(
            ff::avfilter_graph_create_filter(&mut entra, ff::avfilter_get_by_name(c"buffer".as_ptr()), c"in".as_ptr(), args.as_ptr(), null_mut(), g.0),
            "filtro de entrada",
        )?;
        ok(
            ff::avfilter_graph_create_filter(&mut sale, ff::avfilter_get_by_name(c"buffersink".as_ptr()), c"out".as_ptr(), null(), null_mut(), g.0),
            "filtro de salida",
        )?;
        let modo = if op.fluido { "send_field" } else { "send_frame" };
        let cad = CString::new(format!("yadif=mode={modo}:deint=interlaced,scale={w}:{h}:flags=fast_bilinear,format=rgba")).unwrap();
        let (mut i, mut o) = (ff::avfilter_inout_alloc(), ff::avfilter_inout_alloc());
        (*o).name = ff::av_strdup(c"in".as_ptr());
        (*o).filter_ctx = entra;
        (*i).name = ff::av_strdup(c"out".as_ptr());
        (*i).filter_ctx = sale;
        let r = ff::avfilter_graph_parse_ptr(g.0, cad.as_ptr(), &mut i, &mut o, null_mut());
        ff::avfilter_inout_free(&mut i);
        ff::avfilter_inout_free(&mut o);
        ok(r, "filtros")?;
        ok(ff::avfilter_graph_config(g.0, null_mut()), "filtros")?;
        let b = ff::av_buffersink_get_time_base(sale);
        Ok(Self { _g: g, entra, sale, base: b.num as f64 / b.den as f64, forma: forma(f) })
    }
}

unsafe fn a_imagen(f: &ff::AVFrame) -> Imagen {
    let (w, h) = (f.width as usize, f.height as usize);
    let mut b = Imagen::new(w as u32, h as u32);
    let d = b.make_mut_bytes();
    for y in 0..h {
        let o = std::slice::from_raw_parts(f.data[0].offset(y as isize * f.linesize[0] as isize), w * 4);
        d[y * w * 4..][..w * 4].copy_from_slice(o);
    }
    b
}

unsafe fn hilo_video(
    rx: Receiver<Orden>,
    op: Opciones,
    reloj: &Reloj,
    para: &AtomicBool,
    sale: &Arc<dyn Fn(Evento) + Send + Sync>,
) -> Result<(), String> {
    let mut dec: Option<(Codec, Pista)> = None;
    let mut filtro: Option<Filtro> = None;
    let (fr, sw, lista) = (Cuadro::nuevo(), Cuadro::nuevo(), Cuadro::nuevo());
    let mut pared: Option<(f64, Instant)> = None;
    let mut hardware = op.hardware;
    let (mut mudos, mut saltados) = (0, 0);
    #[cfg(debug_assertions)]
    let mut cuenta = 0;
    for o in rx {
        if para.load(Ordering::Relaxed) {
            break;
        }
        let q = match o {
            Orden::Abre(p) => {
                let c = match abre_codec(p.param.0, p.tb, hardware) {
                    Err(_) if hardware => {
                        hardware = false;
                        abre_codec(p.param.0, p.tb, false)?
                    }
                    r => r?,
                };
                dec = Some((c, p));
                continue;
            }
            Orden::Trozo(q) => q,
        };
        let Some((c, pista)) = dec.as_mut() else { continue };
        ff::avcodec_send_packet(c.0, q.0);
        mudos += 1;
        if hardware && mudos > 150 {
            // El chip aceptó el formato pero no devuelve imágenes.
            anota("el descodificador del equipo no responde; se usa el de la app");
            hardware = false;
            mudos = 0;
            *c = abre_codec(pista.param.0, pista.tb, false)?;
        }
        while ff::avcodec_receive_frame(c.0, fr.0) >= 0 {
            mudos = 0;
            if let Some(Some(m)) = reloj.get() {
                let t = (*fr.0).best_effort_timestamp as f64 * pista.base;
                let tarde = m.reloj().map(|r| r - t).unwrap_or(0.0);
                if tarde > 0.25 && tarde < 5.0 && saltados < 12 {
                    saltados += 1;
                    ff::av_frame_unref(fr.0);
                    continue;
                }
            }
            saltados = 0;
            let mut f = fr.0;
            if !(*f).hw_frames_ctx.is_null() {
                ff::av_frame_unref(sw.0);
                if ff::av_hwframe_transfer_data(sw.0, fr.0, 0) < 0 {
                    continue;
                }
                ff::av_frame_copy_props(sw.0, fr.0);
                f = sw.0;
            }
            (*f).pts = (*f).best_effort_timestamp;
            if filtro.as_ref().map(|x| x.forma) != Some(forma(&*f)) {
                filtro = Some(Filtro::nuevo(&*f, pista.tb, &op)?);
            }
            let x = filtro.as_ref().unwrap();
            if ff::av_buffersrc_add_frame(x.entra, f) < 0 {
                filtro = None;
                continue;
            }
            loop {
                ff::av_frame_unref(lista.0);
                if ff::av_buffersink_get_frame(x.sale, lista.0) < 0 {
                    break;
                }
                let t = (*lista.0).pts as f64 * x.base;
                let img = a_imagen(&*lista.0);
                espera(t, reloj, &mut pared, para);
                #[cfg(debug_assertions)]
                if let Some(Some(m)) = reloj.get() {
                    cuenta += 1;
                    if cuenta % 100 == 0 {
                        eprintln!("imagen {cuenta}: desfase {:?} ms", m.reloj().map(|r| ((t - r) * 1000.0).round()));
                    }
                }
                if para.load(Ordering::Relaxed) {
                    return Ok(());
                }
                sale(Evento::Imagen(img));
            }
        }
    }
    Ok(())
}

/// Duerme hasta que toque enseñar la imagen `t`.
fn espera(t: f64, reloj: &Reloj, pared: &mut Option<(f64, Instant)>, para: &AtomicBool) {
    let ini = Instant::now();
    while !para.load(Ordering::Relaxed) {
        let falta = match reloj.get() {
            None => 0.05,
            Some(Some(m)) => match m.reloj() {
                Some(r) => t - r,
                None => 0.02,
            },
            Some(None) => {
                let (t0, i0) = *pared.get_or_insert((t, Instant::now() + Duration::from_millis(300)));
                let ya = i0.elapsed().as_secs_f64() - i0.saturating_duration_since(Instant::now()).as_secs_f64();
                let falta = t - t0 - ya;
                if falta.abs() > 2.0 {
                    *pared = Some((t, Instant::now()));
                    return;
                }
                falta
            }
        };
        // Nunca se bloquea más de segundo y medio: si el audio falla, la imagen sigue.
        if falta <= 0.004 || falta > 5.0 || ini.elapsed() > Duration::from_millis(1500) {
            return;
        }
        std::thread::sleep(Duration::from_secs_f64(falta.min(0.01)));
    }
}

#[cfg(target_os = "android")]
pub fn prepara_android(vm: *mut c_void) {
    extern "C" {
        fn av_jni_set_java_vm(vm: *mut c_void, log: *mut c_void) -> c_int;
    }
    unsafe { av_jni_set_java_vm(vm, null_mut()) };
}

#[cfg(test)]
mod pruebas {
    #[test]
    fn medidas() {
        let m = (1920, 1080);
        assert_eq!(super::medida(720, 576, 64.0 / 45.0, m), (1024, 576));
        assert_eq!(super::medida(3840, 2160, 1.0, m), (1920, 1080));
        assert_eq!(super::medida(1440, 1080, 4.0 / 3.0, (1280, 720)), (1280, 720));
    }
}
