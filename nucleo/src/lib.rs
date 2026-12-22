//! Todo lo que la aplicación sabe del Viark, sin nada de interfaz.
//!
//! * [`protocolo`]: control por TCP 20000 (canales, sintonía, mando).
//! * [`buscar`]: encuentra el receptor en la red local sin ayuda del usuario.
//! * [`satip`]: pide el vídeo por RTSP y lo recibe por RTP.
//! * [`puente`]: lo mismo desde fuera de casa, a través de Tailscale.
//! * [`eit`] y [`xmltv`]: las dos fuentes de la guía de programación.
//! * [`epg`]: almacén común de programas.

pub mod buscar;
pub mod canales;
pub mod eit;
pub mod epg;
pub mod protocolo;
pub mod puente;
pub mod registro;
pub mod satip;
pub mod xmltv;

/// Segundos desde 1970 en UTC.
pub fn ahora() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
