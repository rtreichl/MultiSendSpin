# Phase 0: Audio-Nachweis

Stand 24.12.2026. Server ist `aiosendspin` 14.0.0, die Version aus Music Assistant 2.11.2.
Referenz ist die Baseline am Commit `7c9f0f3`, Image `ghcr.io/chrisuthe/multiroom-audio:dev` mit Digest
`sha256:274cb94a832d3f99a24a69110e93a10f0bbf6fa9bf26116ca3f906dfcf681acf`. Beide Programme liefen im
selben Container-Image neben demselben PulseAudio, mit je zwei Kernen und 48 kHz, auf Null-Sinks.

## Ergebnis

| Kriterium | Rust | Baseline | Erfüllt |
|---|---|---|---|
| Versatz zwischen Playern, Median je Lauf | 0,02 bis 0,24 ms | 0,01 bis 0,24 ms | ja |
| Größter Versatz in einem Messfenster | 0,64 ms | 0,51 ms | ja |
| FLAC, Opus, PCM richtig dekodiert | ja | nur FLAC gemessen | ja |
| Aussetzer oder Sprünge unter Last | keine in 4 × 90 s | keine in 30 s je Lauf | ja |
| Ton auf fremdem Sink nach Entfernen des eigenen | 0 ms | 0 ms | ja |
| Bestätigung mit echtem MA und echten DACs | Hörtest erfolgreich (24.12.2026) | | ja |

Die Bereiche umfassen Läufe im Dauerbetrieb, unter Last, nach einer Pause von 5 s und nach einem
Titelwechsel. Beim Gleichlauf sind beide Programme gleich gut, ein Vorteil für Rust ist nicht messbar.
Die Last waren 29 bis 32 Endlosschleifen auf den zwei Kernen der Player.

**Korrektur:** Eine frühere Fassung nannte 0,5 bis 5,0 ms für die Baseline. Das war ein Messfehler, siehe
„Fehler in der eigenen Messung“.

Dekodierung: Die Aufnahme stimmt bei FLAC und PCM mit dem Testsignal überein (Korrelation 1,00),
bei Opus zu 0,95, links und rechts getrennt geprüft. Opus ist verlustbehaftet, das Signal ist Rauschen.
Der Pegel stimmt bei FLAC und Opus auf 0,5 % mit dem Testsignal überein.

Zeitleiste des Servers: Rust weicht im Median höchstens 0,3 ms ab, die Baseline spielt 35 bis 37 ms zu früh. Mit der
Baseline abgestimmte Werte für `outputDelayMs` passen in Rust deshalb vielleicht nicht mehr.

| Ressourcen, vier Player, FLAC 24 Bit | Rust | Baseline |
|---|---|---|
| RAM (PSS) | 59 MB | 237 MB |
| CPU Programm | 4,1 % | 3,5 % |
| CPU PulseAudio | 2,5 % | 4,1 % |
| CPU zusammen | 6,5 % | 7,6 % |

CPU in Prozent eines Kerns. Dem Rust-Programm fehlen noch Web-Server, API und Geräteverwaltung,
der RAM-Wert steigt also noch.

Beide Programme gleichen Uhrenabweichungen aus, indem sie einzelne Frames einfügen oder weglassen:
Rust etwa 2,5-mal, die Baseline etwa 4,9-mal pro Sekunde. Größere Schritte kamen nicht vor. Ob das
bei leiser Musik hörbar ist, zeigt nur der Hörtest.

## Offen: Beginn des Streams

Auf laufenden Sinks beginnen alle drei Codecs pünktlich, es fehlt nichts, auch nach einer Pause.
Nach einem Titelwechsel ist es in Rust rund 0,4 bis 0,5 s still, in der Baseline rund 0,25 s. Rust
verlangt 500 ms Vorlauf (`required_lead_time_ms`), der Wert lässt sich in Phase 1 noch senken. Auf leerlaufenden Null-Sinks
fehlen in Rust 0,5 bis 1,4 s, in der Baseline 0,1 bis 0,6 s. Ein leerlaufender Null-Sink rendert 2 s im
Voraus. Ob echte Karten nach einer Pause betroffen sind, muss der Test mit DACs zeigen.

## Gefundene Fehler in cpal 0.18.2

Alle drei sind in `vendor/cpal` behoben, siehe `vendor/cpal/UPSTREAM.md`:

1. PulseAudio verschob den Stream beim Entfernen des Sinks auf einen anderen, der Ton lief dort weiter.
2. PulseAudio brauchte 36 bis 49 % CPU, weil die Sink-Latenz auf null fiel.
3. Die ersten 3,8 s jedes Streams liefen 150 ms versetzt, dann sprang der Ton.

## Fehler in der eigenen Messung

Beide sind in `tests/audio` behoben:

1. PulseAudio hält bei Aufnahmen bis zu 12,5 ms Ton zurück und meldet das nicht. Je nach Lauf sah das wie
   ein Versatz von bis zu 5 ms aus. Die Test-Sinks laufen deshalb jetzt mit `norewinds=1`.
2. Der Server verschiebt seine Zeitleiste, wenn er beim Start stockt. Der Test merkt sich jetzt den neuen
   Startwert, sonst wirken alle Player um denselben Betrag verspätet.

## Abweichungen vom Plan

- Statt einer eigenen Ausgabe auf der Crate `pulseaudio` gibt es eine gepatchte Kopie von `cpal`.
  Das sind wenige Zeilen, und der Sync-Code der Bibliothek bleibt unverändert.
- Der Puffer ist 2 × 100 ms statt 2 × 50 ms. Mit 50 ms gab es unter Last einen Sprung von rund 2 ms.
  Das kann auch Messfehler 1 gewesen sein und ist nicht erneut geprüft. 100 ms sind die sichere Wahl.

## Wiederholen

```
docker build -f tests/audio/Dockerfile -t mss-test .
bash tests/audio/run.sh "rust flac 24 0 30 a b" "baseline flac 24 0 30 a b"
WARM=1 SETTLE=0 bash tests/audio/run.sh "rust flac 24 0 8 a b"  # Beginn des Streams
WARM=1 SETTLE=0 RESTART=pause bash tests/audio/run.sh "rust flac 24 0 20 a b"  # oder RESTART=skip
LOSE=1 bash tests/audio/run.sh "rust flac 24 0 10 a"         # Sink entfernen
```

## Test mit echten DACs

Auf einem Linux-Host mit Docker. `uname -m` zeigt den Prozessor: Für `x86_64` ist es `out/multisendspin`, für
`aarch64` `out/arm64/multisendspin`. Die passende Datei und `tests/audio/dac-test.sh` in denselben Ordner kopieren. Ein laufender Multi-Room-Container muss gestoppt sein, weil nur ein PulseAudio die Karten
öffnen kann.

```
bash dac-test.sh
```

Dann `http://HOST:8096` öffnen und zwei Player anlegen. Das Protokoll steht in `dac.log`, die Einstellungen in
`mss-config/`, Strg+C beendet den Test. (Der Hörtest in Phase 0 lief noch mit einem Programm ohne Web-UI.)
In Music Assistant die beiden neuen Player gruppieren und Musik mit klaren Anschlägen abspielen.

Darauf achten:

- Beide Räume sind gleichzeitig zu hören, ohne Echo.
- Der Anfang des Titels fehlt nicht, auch nach einigen Minuten Pause.
- In den ersten fünf Sekunden springt der Ton nicht.
- In leisen Passagen klickt nichts.
