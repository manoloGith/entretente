# Viark TV

App de televisión para **Windows** y **Android** (móvil, tableta y Android TV) que usa un
**Viark SAT 4K** como sintonizador. Hecha en Rust con [Slint](https://slint.dev).

* Encuentra el Viark en la red ella sola, también si el router le cambia la dirección.
* Lista de canales con favoritos, grupos por satélite, búsqueda y orden por número, por nombre o a mano.
* Guía de programación, recogida de la propia antena o de un archivo XMLTV.
* Mando a distancia del receptor.
* Se puede ver fuera de casa con Tailscale.

La app reproduce los canales **sin cifrar**. Los de pago se ven en la tele conectada al Viark, pero el
receptor los manda cifrados por la red y la app no los descifra. El candado de la lista es la marca que
trae cada canal; si está desfasada y el canal llega sin cifrar, se ve igualmente.

## Instalar

En la pestaña **Actions**, abre la última compilación correcta y descarga:

* `ViarkTV-windows-portable`: descomprímelo donde quieras y abre `viark-tv.exe`. Lleva dentro todo lo que
  necesita; no se instala nada.
* `ViarkTV-android`: el APK. Al instalarlo, Android pide permiso para «orígenes desconocidos».

El Viark y el dispositivo tienen que estar en el mismo router. La primera vez, permite el acceso en
redes privadas si lo pregunta el cortafuegos de Windows.

## Encender el Viark desde la app

Si el Viark está en reposo normal, la app lo enciende sola al abrirla o al elegir un canal, también
desde fuera de casa. Para eso su red tiene que seguir activa durante el reposo:

* En el menú del Viark, dentro de **Tiempos**, desactiva el reposo de bajo consumo («Low power
  standby»). El nombre y el sitio exactos cambian con el firmware.
* En el mismo menú, revisa **Configuración Apagado Automático**: de fábrica puede apagarse tras unas
  horas sin tocar el mando, aunque se esté viendo por la app.

Con el reposo de bajo consumo activado, el Viark desaparece de la red y no hay paquete que lo
despierte: ni el manual ni las especificaciones mencionan Wake-on-LAN, y la documentación del
protocolo llega a la misma conclusión. En ese caso hay que usar su mando, un emisor de infrarrojos
o un enchufe inteligente, si el Viark arranca solo al recibir corriente.

## Un solo sintonizador

El Viark SAT 4K solo envía por red canales de la frecuencia que tiene sintonizada. Por eso, al elegir
un canal de otra frecuencia, **la tele conectada al Viark también cambia**. Si prefieres que no toque la
tele, desactiva **Ajustes → Cambiar la tele si hace falta**; entonces solo se verán los canales que
compartan frecuencia con el que esté puesto.

## Fuera de casa, con Tailscale

El Viark no puede llevar Tailscale, así que un ordenador de casa hace de puente:

1. Instala Tailscale en ese ordenador y en el dispositivo que te llevas, con la misma cuenta.
2. En el ordenador, abre Viark TV y activa **Ajustes → Compartir el Viark desde este ordenador**.
3. Abre la app en el otro dispositivo una vez estando en casa: aprende sola la dirección del puente.
   También se puede escribir a mano en Ajustes.

En un equipo sin pantalla vale `viark-puente`, que va en el portable de Windows y se compila para Linux con
`cargo build --release -p viark-nucleo`. El vídeo sale sin recomprimir: la subida de casa tiene que
aguantar de 3 a 15 Mb/s según el canal.

El puente solo acepta conexiones de la red local y de Tailscale (TCP 25861).

## Teclado y mando

| Tecla | Viendo la tele | En la lista |
|---|---|---|
| ↑ ↓ | Cambiar de canal | Moverse |
| ← / OK | Abrir la lista | Cambiar de grupo / ver el canal |
| → | Abrir la guía | Cambiar de grupo |
| 0-9 | Ir a un canal | |
| O / R | | Cambiar el orden / mover el canal |
| F | | Favorito |
| C G M A | Canales, guía, mando, ajustes | |
| S, + −, L | Silencio, volumen, idioma | |
| P o F11 | Pantalla completa | |

Con el mando de Android TV, sube desde el primer canal para llegar al orden y a la búsqueda.

## Desarrollo

```
nucleo/   protocolo, búsqueda, SAT>IP, puente, EIT y XMLTV (sin interfaz)
app/      reproductor (FFmpeg + cpal) y pantallas en Slint
android/  empaquetado del APK
```

Hace falta FFmpeg 8.1 (`FFMPEG_DIR`). Se puede trabajar sin el aparato:

```
cargo run -p viark-nucleo --example simulador    # abre el puerto 554: necesita permisos
cargo run -p viark-tv
```

## Créditos

* Protocolo: documentación de [jorgediez/ha-viark](https://github.com/jorgediez/ha-viark), verificada
  con un Viark SAT 4K, y notas de [gabonator](https://gist.github.com/gabonator/2c8885127cf6e0954c24e5d698ff99b6)
  sobre el vídeo por red. El código es propio.
* FFmpeg (LGPL 2.1+), fuente Barlow (OFL), iconos Lucide (ISC), Slint (licencia sin coste 2.0).

Proyecto independiente, sin relación con la marca Viark.
