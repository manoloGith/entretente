//! Salida de sonido. También es el reloj al que se ajusta la imagen.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Segundos que se acumulan antes de empezar, para absorber tirones de la red.
const COLCHON: f64 = 0.4;

struct Cola {
    muestras: VecDeque<f32>,
    /// Instante (en segundos de la emisión) en que acaba lo encolado.
    fin: f64,
    llenando: bool,
    /// Reloj calculado en la última entrega a la tarjeta de sonido.
    reloj: Option<(f64, Instant)>,
}

pub struct Mezcla {
    cola: Mutex<Cola>,
    pub frecuencia: u32,
}

impl Mezcla {
    pub fn encola(&self, datos: &[f32], inicio: Option<f64>) {
        let mut c = self.cola.lock().unwrap();
        if let Some(i) = inicio {
            // Un salto grande en la emisión invalida lo que hubiera.
            if (i - c.fin).abs() > 0.5 && c.fin != 0.0 {
                c.muestras.clear();
                c.llenando = true;
                c.reloj = None;
            }
            c.fin = i;
        }
        c.muestras.extend(datos);
        c.fin += datos.len() as f64 / 2.0 / self.frecuencia as f64;
    }

    pub fn pendiente(&self) -> f64 {
        self.cola.lock().unwrap().muestras.len() as f64 / 2.0 / self.frecuencia as f64
    }

    /// Momento de la emisión que se está oyendo ahora mismo.
    pub fn reloj(&self) -> Option<f64> {
        let c = self.cola.lock().unwrap();
        c.reloj.map(|(t, i)| if c.llenando { t } else { t + i.elapsed().as_secs_f64().min(0.1) })
    }

    fn sirve(&self, sale: &mut [f32], canales: usize, volumen: f32) {
        let mut c = self.cola.lock().unwrap();
        let hay = c.muestras.len() as f64 / 2.0 / self.frecuencia as f64;
        if c.llenando {
            if hay < COLCHON {
                sale.fill(0.0);
                return;
            }
            c.llenando = false;
        }
        c.reloj = Some((c.fin - hay, Instant::now()));
        for m in sale.chunks_mut(canales) {
            let (i, d) = match (c.muestras.pop_front(), c.muestras.pop_front()) {
                (Some(i), Some(d)) => (i * volumen, d * volumen),
                _ => {
                    c.llenando = true;
                    (0.0, 0.0)
                }
            };
            if canales == 1 {
                m[0] = (i + d) * 0.5;
            } else {
                m.fill(0.0);
                m[0] = i;
                m[1] = d;
            }
        }
    }
}

pub struct Altavoz {
    pub mezcla: Arc<Mezcla>,
    _flujo: Option<cpal::Stream>,
}

impl Altavoz {
    /// `volumen` guarda los bits de un f32 entre 0 y 1.
    pub fn abre(volumen: Arc<AtomicU32>) -> Result<Self, String> {
        #[cfg(debug_assertions)]
        if std::env::var_os("VIARK_SONIDO_VIRTUAL").is_some() {
            return Ok(Self::virtual_());
        }
        let disp = cpal::default_host().default_output_device().ok_or("no hay salida de sonido")?;
        let conf = disp.default_output_config().map_err(|e| e.to_string())?;
        let formato = conf.sample_format();
        let conf: cpal::StreamConfig = conf.into();
        let canales = conf.channels as usize;
        let mezcla = Arc::new(Mezcla {
            frecuencia: conf.sample_rate,
            cola: Mutex::new(Cola { muestras: VecDeque::new(), fin: 0.0, llenando: true, reloj: None }),
        });
        let m = mezcla.clone();
        let vol = move || f32::from_bits(volumen.load(Ordering::Relaxed));
        let err = |e: cpal::Error| viark_nucleo::registro::anota(format!("sonido: {e}"));
        let flujo = match formato {
            cpal::SampleFormat::F32 => disp.build_output_stream(
                conf,
                move |d: &mut [f32], _: &cpal::OutputCallbackInfo| m.sirve(d, canales, vol()),
                err,
                None,
            ),
            cpal::SampleFormat::I16 => {
                let mut t = vec![];
                disp.build_output_stream(
                    conf,
                    move |d: &mut [i16], _: &cpal::OutputCallbackInfo| {
                        t.resize(d.len(), 0.0);
                        m.sirve(&mut t, canales, vol());
                        for (a, b) in d.iter_mut().zip(&t) {
                            *a = (b.clamp(-1.0, 1.0) * 32767.0) as i16;
                        }
                    },
                    err,
                    None,
                )
            }
            cpal::SampleFormat::I32 => {
                let mut t = vec![];
                disp.build_output_stream(
                    conf,
                    move |d: &mut [i32], _: &cpal::OutputCallbackInfo| {
                        t.resize(d.len(), 0.0);
                        m.sirve(&mut t, canales, vol());
                        for (a, b) in d.iter_mut().zip(&t) {
                            *a = (b.clamp(-1.0, 1.0) as f64 * i32::MAX as f64) as i32;
                        }
                    },
                    err,
                    None,
                )
            }
            f => return Err(format!("formato de sonido no admitido: {f}")),
        }
        .map_err(|e| e.to_string())?;
        flujo.play().map_err(|e| e.to_string())?;
        Ok(Self { mezcla, _flujo: Some(flujo) })
    }

    /// Consume a tiempo real sin sonar, para probar en equipos sin sonido.
    #[cfg(debug_assertions)]
    fn virtual_() -> Self {
        let mezcla = Arc::new(Mezcla {
            frecuencia: 48000,
            cola: Mutex::new(Cola { muestras: VecDeque::new(), fin: 0.0, llenando: true, reloj: None }),
        });
        let m = Arc::downgrade(&mezcla);
        std::thread::spawn(move || {
            let (ini, mut hechos) = (Instant::now(), 0u64);
            let (mut t, mut suena) = ([0f32; 960], 0u64);
            while let Some(m) = m.upgrade() {
                m.sirve(&mut t, 2, 1.0);
                suena += t.iter().any(|x| x.abs() > 0.01) as u64;
                hechos += 1;
                if hechos % 500 == 0 {
                    eprintln!("sonido virtual: {suena} de {hechos} bloques con señal");
                }
                let toca = std::time::Duration::from_millis(hechos * 10);
                std::thread::sleep(toca.saturating_sub(ini.elapsed()));
            }
        });
        Self { mezcla, _flujo: None }
    }
}
