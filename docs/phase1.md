# Phase 1: Player-Kern mit Web-UI

Stand: 24.12.2026. Alle Punkte der Phase sind umgesetzt. Geprüft im Container mit virtuellen Ausgängen,
nicht mit echten Karten, echtem Music Assistant oder arm64.

## Ergebnisse

| Prüfung | Ergebnis |
|---|---|
| API-Vertrag gegen die Baseline | 57 von 57 Aufrufen, drei davon absichtlich anders (unten) |
| Unit-Tests, UI-Tests der Baseline | 15 und 24 bestanden |
| Web-UI im Browser | Assistent, Player anlegen, ändern, umbenennen, stoppen, neu starten, löschen, Delay, Statistik, Logs, Puffer, Testton |
| Ausfälle (`recovery.sh`) | Server-Neustart, eingefrorener Server, Ausgang fünfmal entfernt, PulseAudio-Absturz, mDNS, SIGTERM |

| 4 Player, FLAC 48/24, unter Last | Rust | Baseline |
|---|---|---|
| RAM | 55–69 MB | 221–223 MB |
| CPU, Programm + PulseAudio | 4,5–5,2 % | 5,6–6,7 % |
| Versatz, Median / Maximum | ≤ 0,11 / 0,11 ms | ≤ 0,12 / 0,32 ms |
| Aussetzer | keine | keine |

## Gefundener Fehler

Verschwand ein Ausgang während der Wiedergabe, blieb das ganze Programm stehen, also alle Räume und die UI.
`cpal` wartete beim Abbau auf ein Ende, das PulseAudio für einen schon beendeten Stream nie meldet.
Behoben in `vendor/cpal`, siehe `UPSTREAM.md`. Phase 0 prüfte nur, dass kein Ton woanders landet, und übersah
das. Das Programm aus dem Hörtest hatte den Fehler auch.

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
docker build -f tests/audio/Dockerfile -t mss-test .
bash tests/audio/recovery.sh
docker run --rm --init -e MOCK_HARDWARE=true -v "$PWD/wwwroot:/app/wwwroot:ro" -p 127.0.0.1:18097:8096 mss-test multisendspin
python tests/contract/contract.py check http://127.0.0.1:18097
cd tests/js && npm ci && npm test
```
