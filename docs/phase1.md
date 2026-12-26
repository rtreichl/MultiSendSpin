# Phase 1: Player-Kern mit Web-UI

Stand: 24.12.2026. Alle Punkte der Phase sind umgesetzt. Geprüft im Container mit virtuellen Ausgängen.
Auf einem Raspberry Pi (arm64, USB-Karte ICUSBAUDIO7D, echtes Music Assistant) liefen Verbindung, Play und Pause.

## Ergebnisse

| Prüfung | Ergebnis |
|---|---|
| API-Vertrag gegen die Baseline | 57 von 57 Aufrufen, drei davon absichtlich anders (unten) |
| Unit-Tests, UI-Tests der Baseline | 18 und 24 bestanden |
| Web-UI im Browser | Assistent, Player anlegen, ändern, umbenennen, stoppen, neu starten, löschen, Delay, Statistik, Logs, Diagnose, Puffer, Testton; Karte und Statistik auch während der Wiedergabe |
| Ausfälle (`recovery.sh`) | Server-Neustart, eingefrorener Server, Ausgang fünfmal entfernt mit Auto-Resume, PulseAudio abgestürzt und eingefroren, ein Raum fällt aus und der andere spielt weiter, mDNS, SIGTERM |
| Einstellungen (`config.sh`) | YAML-Dateien der Baseline werden gelesen, Player behalten ihre Identität nach einem Neustart, Start mit kaputter Datei und ohne PulseAudio |

| 4 Player, FLAC 48/24, unter Last | Rust | Baseline |
|---|---|---|
| RAM | 55–69 MB | 221–230 MB |
| CPU, Programm + PulseAudio | 4,5–5,2 % | 5,6–7,0 % |
| Versatz, größter Median in drei Läufen | 0,07 / 0,11 / 0,20 ms | 0,12 / 0,10 / 3,7 ms |
| Aussetzer | keine | keine |

Die 3,7 ms der Baseline stammen aus einem einzelnen Lauf und sind nicht untersucht, also kein Beleg für einen Nachteil.
Beim Titelwechsel ist Rust weiterhin rund 0,45 s still, die Baseline rund 0,2 s.

## Gefundene Fehler, alle behoben

1. Verschwand ein Ausgang während der Wiedergabe, blieb das ganze Programm stehen, also alle Räume und die UI.
   `cpal` wartete beim Abbau auf ein Ende, das PulseAudio für einen schon beendeten Stream nie meldet
   ([Fork von `cpal`](https://github.com/rtreichl/cpal/compare/e1612d5...multisendspin)). Der Abbau läuft jetzt außerdem in einem eigenen Thread. Phase 0 prüfte nur, dass
   kein Ton woanders landet. Das Programm aus dem Hörtest enthielt denselben `cpal`-Code.
2. „Auto-resume“ ging verloren, wenn PulseAudio den Verlust vor der Geräteliste meldete.
3. In Docker kam eine wieder eingesteckte USB-Karte nicht zurück, weil das Startskript Karten nur einmal lädt.
   `src/audio/hotplug.rs` lädt sie jetzt nach. Der Container braucht dafür `-v /dev/snd:/dev/snd` und
   `--device-cgroup-rule 'c 116:* rmw'` statt `--device /dev/snd`. Mit einer echten Karte ist das noch nicht bestätigt.
4. Karten ohne Seriennummer verloren ihre Einstellungen, wenn Linux ihnen eine neue Nummer gab. Jetzt zählt der USB-Port.

## Absichtlich anders als die Baseline

- Standardformat ist FLAC 48 kHz statt PCM bis 192 kHz.
- Lautstärken über 100 % werden abgelehnt.
- Player mit Umlauten im Namen lassen sich ohne Fehlermeldung anlegen.
- Unlesbare YAML-Dateien werden nie überschrieben, die API meldet stattdessen den Fehler.
- Nach einem Neustart des Servers verbindet sich ein Player neu, startet die Musik aber nicht von selbst.
  „Auto-resume“ gilt nur für zurückgekehrte Ausgänge.
- Karten, Sinks, Trigger und Line-in zeigen leere Listen, Änderungen dort enden mit „nicht unterstützt“.
- Der Menüpunkt „API Docs“ fehlt.

## Wiederholen

```
docker build -t multisendspin -f docker/Dockerfile .
docker build -t mss-test-baseline -f tests/audio/Dockerfile --build-arg BASE=ghcr.io/chrisuthe/multiroom-audio:dev .
bash tests/audio/recovery.sh
bash tests/contract/config.sh
docker run --rm --init -e MOCK_HARDWARE=true -p 127.0.0.1:18097:8096 multisendspin
python tests/contract/contract.py check http://127.0.0.1:18097
cd tests/js && npm ci && npm test
```
