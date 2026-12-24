# Phase 0: Audio-Nachweis

Stand 24.12.2026. Server ist `aiosendspin` 14.0.0, die Version aus Music Assistant 2.11.2.
Referenz ist das Image `ghcr.io/chrisuthe/multiroom-audio:dev`. Beide Programme liefen im selben
Container-Image neben demselben PulseAudio, mit je zwei Kernen, 48 kHz und 30 s Messdauer.

## Ergebnis

| Kriterium | Rust | Baseline | Erfüllt |
|---|---|---|---|
| Versatz FLAC, Median / Maximum | 0,02 / 0,08 ms | 0,95 / 0,98 ms | ja |
| Versatz Opus, Median / Maximum | 0,12 / 0,23 ms | nicht gemessen | ja |
| Versatz PCM, Median / Maximum | 0,03 / 0,14 ms | nicht gemessen | ja |
| Versatz bei vier Playern, größter Median | 0,11 ms | 1,29 ms | ja |
| Aussetzer unter Last (31 und 32 Endlosschleifen auf zwei Kernen) | 0 ms, kein Sprung | 0 ms, kein Sprung | ja |
| Ton auf fremdem Sink nach Entfernen des eigenen | 0 ms | 0 ms | ja |
| Bestätigung mit echtem MA und echten DACs | offen | | offen |

Dekodierung: Die Aufnahme stimmt bei FLAC und PCM mit dem Testsignal überein (Korrelation 1,00),
bei Opus zu 0,95, links und rechts getrennt geprüft. Opus ist verlustbehaftet, das Signal ist Rauschen.

| Ressourcen, vier Player, FLAC 24 Bit | Rust | Baseline |
|---|---|---|
| RAM (PSS) | 56 MB | 229 MB |
| CPU Programm | 4,1 % | 3,5 % |
| CPU PulseAudio | 2,3 % | 3,8 % |
| CPU zusammen | 6,4 % | 7,3 % |

CPU in Prozent eines Kerns. Dem Rust-Programm fehlen noch Web-Server, API und Geräteverwaltung,
der RAM-Wert steigt also noch.

Beide Programme gleichen Uhrenabweichungen aus, indem sie einzelne Frames einfügen oder weglassen:
Rust etwa 2,5-mal, die Baseline etwa 4,9-mal pro Sekunde. Größere Schritte kamen nicht vor. Ob das
bei leiser Musik hörbar ist, zeigt nur der Hörtest.

## Gefundene Fehler in cpal 0.18.2

Alle drei sind in `vendor/cpal` behoben, siehe `vendor/cpal/UPSTREAM.md`:

1. PulseAudio verschob den Stream beim Entfernen des Sinks auf einen anderen, der Ton lief dort weiter.
2. PulseAudio brauchte 36 bis 49 % CPU, weil die Sink-Latenz auf null fiel.
3. Die ersten 3,8 s jedes Streams liefen 150 ms versetzt, dann sprang der Ton.

## Abweichungen vom Plan

- Statt einer eigenen Ausgabe auf der Crate `pulseaudio` gibt es eine gepatchte Kopie von `cpal`.
  Das sind wenige Zeilen, und der Sync-Code der Bibliothek bleibt unverändert.
- Der Puffer ist 2 × 100 ms statt 2 × 50 ms. Mit 50 ms gab es unter Last einen Sprung von rund 2 ms.

## Wiederholen

```
docker build -f tests/audio/Dockerfile -t mss-test .
bash tests/audio/run.sh "rust flac 24 0 30 a b" "baseline flac 24 0 30 a b"
SETTLE=0 bash tests/audio/run.sh "rust flac 24 0 12 a b"     # Start des Streams
LOSE=1 bash tests/audio/run.sh "rust flac 24 0 10 a"         # Sink entfernen
```

## Test mit echten DACs

Auf einem Linux-Host (amd64) mit Docker. Die Datei `out/multisendspin` dorthin kopieren, dann:

```
chmod +x multisendspin
# Zeigt die Namen der Sinks und endet mit einem Hinweis zur Benutzung.
docker run --rm --network host --device /dev/snd --cap-add SYS_NICE \
  -v "$PWD/multisendspin:/app/MultiRoomAudio:ro" ghcr.io/chrisuthe/multiroom-audio:dev
# Startet zwei Player mit 20 % Lautstärke.
docker run --rm --network host --device /dev/snd --cap-add SYS_NICE -e VOLUME=20 \
  -v "$PWD/multisendspin:/app/MultiRoomAudio:ro" ghcr.io/chrisuthe/multiroom-audio:dev \
  ws://IP_VON_MA:8927/sendspin flac 24 /tmp/data SINK1 SINK2
```

Der laufende Baseline-Container muss dafür gestoppt sein, weil nur ein PulseAudio die Karten öffnen kann.
In Music Assistant die beiden neuen Player gruppieren und Musik mit klaren Anschlägen abspielen.
