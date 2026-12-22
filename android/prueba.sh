#!/usr/bin/env bash
# Instala el APK en un emulador y comprueba que abre, encuentra el simulador y reproduce.
set -uo pipefail
adb install -r ViarkTV-android.apk || exit 1
adb logcat -c
adb shell am start -W -n es.viarktv/android.app.NativeActivity
sleep 25; adb exec-out screencap -p > capturas/1-lista.png
adb shell input keyevent DPAD_DOWN; sleep 1; adb shell input keyevent DPAD_CENTER
sleep 25; adb exec-out screencap -p > capturas/2-canal.png
adb logcat -d > capturas/logcat.txt
grep -E "RTSP|SETUP|PLAY|control" capturas/simulador.txt | head
grep -iE "viark|FATAL|slint|RustStdoutStderr" capturas/logcat.txt | grep -vE "ActivityManager|WindowManager|AppFetcher|AppIndexer|IconCache|GraphicsEnv|CollectorType|CPU variant" | tail -60
# En el registro, para poder verlas sin descargar nada.
for f in 1-lista 2-canal; do
  ffmpeg -loglevel error -y -i capturas/$f.png -vf scale=400:-2 -q:v 6 capturas/$f.jpg && echo "CAPTURA $f $(base64 -w0 capturas/$f.jpg)"
done
adb shell pidof es.viarktv || { echo "la app se ha cerrado"; exit 1; }
grep -q PLAY capturas/simulador.txt || { echo "no ha llegado a pedir vídeo"; exit 1; }
