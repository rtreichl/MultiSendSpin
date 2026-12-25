# Phase 2: Karten und Custom Sinks

## Was geht
- **Karten:** Profil, Stummschaltung, Stummschaltung beim Start, maximale Lautstärke. Eine neu eingesteckte
  Karte bekommt zuerst ihr gespeichertes Profil, erst danach werden ihre Ausgänge verwendet.
- **Zonen (Remap):** einzelne Kanäle einer Mehrkanal-Karte als eigener Ausgang, stereo oder mono.
- **Kombinieren (Combine):** ein Ausgang spielt auf mehreren anderen, auch auf Zonen.
- **Umstecken:** Zonen folgen ihrer Karte am selben USB-Port, auch mit neuer Kartennummer.
- **Import** von Zonen aus `/etc/pulse/default.pa`. Die Zeilen werden auskommentiert, eine Sicherung bleibt.
- **Start:** Ausgänge von Soundkarten werden einmal angehalten und fortgesetzt (`RESET_SINKS=false` schaltet es ab).
- `card-profiles.yaml` und `custom-sinks.yaml` wie in der Baseline.

## Aufbau
Bei jeder Änderung an Karten oder Ausgängen läuft derselbe Abgleich (`devices::refresh`): Profile
wiederherstellen, umbenannte Ausgänge verfolgen, fehlende Zonen laden. Eine laufende Zone mit gleichen
Argumenten wird übernommen und nicht neu geladen, auch nach einem Neustart des Programms.

## Anders als bei der Baseline
- Fehlt der Karte ein Kanal, meldet die Zone einen Fehler. PulseAudio würde sie laden und stumm bleiben.
- Was PulseAudio nicht laden kann, wird nicht gespeichert.
- Ein gelöschter Custom Sink behält seine Relais-Zuordnung, weil die Web-UI zum Bearbeiten löscht und neu anlegt.
- Nur vom Nutzer geänderte Karten stehen in `card-profiles.yaml`, die Baseline speichert beim Start alle.
- Kombinieren braucht mindestens zwei Ausgänge, Lautstärken über 100 % werden abgelehnt.

## Zu beachten
- Nach dem Wechsel auf 7.1 folgt ein vorhandener Player dem neuen Ausgang und spielt eventuell auf allen
  Buchsen. Danach dem Player seine Zone zuweisen.
- Die Karte läuft mit 80 % oder ihrer gespeicherten Grenze, auch wenn nur Zonen sie benutzen.
  Zonen haben eine eigene Lautstärke.
- Beim Bearbeiten in der Web-UI geht die Lautstärke der Zone verloren, sie steht danach auf 100 %.
- Schlägt das Bearbeiten in der Web-UI fehl, ist der alte Sink gelöscht (wie in der Baseline).

## Geprüft
- `tests/audio/zones.sh`, mit virtueller 7.1-Karte: kein Übersprechen, Umstecken während der Wiedergabe,
  Neustart von Programm und PulseAudio, Kombinieren mit fehlender Karte, Profile einer nachgebildeten USB-Karte.
- Gleichlauf an den Kanälen der Karte (`ZONES=1 tests/audio/run.sh`, je 45 s, FLAC):

| Median des Versatzes | ohne Last | mit CPU-Last |
|---|---|---|
| zwei Zonen einer Karte | 0,10 ms | 0,04 ms |
| Zone und anderer Ausgang | 0,12 ms | 0,13 ms |

- Eine Karte, die nach dem Einschalten das Profil dreimal ablehnt, bekommt es trotzdem (bis zu 5 Versuche).
- Import aus `default.pa`, Reset der Ausgänge beim Start, `custom-sinks.yaml` und `card-profiles.yaml`
  aus der Baseline.
- Keine Aussetzer. `tests/contract/contract.py`: 121 von 121 Aufrufen wie erwartet, davon 12 absichtlich anders.
- Web-UI im Browser: Profil wechseln, Zone anlegen und bearbeiten, kombinieren, Auswahl bei Player und Relais.
- Der Docker-Kernel hat keine Sound-Treiber, Profile laufen im Test über eine Nachbildung von `pactl`.
- **Echte Karte** (ICUSBAUDIO7D am Raspberry Pi, arm64, Docker, 2026-12-25): Das 7.1-Profil kommt nach einem
  Programmstart zurück, vier Stereo-Zonen und danach zwei Mono-Zonen (Front links, LFE) wurden geladen.
  Wiedergabe in der Mono-Zone Front links vom Nutzer bestätigt. Laut API war ihr Relais nach dem Ende wieder aus.
- **Mit echter Karte offen:** Wiedergabe über LFE, Gleichlauf zweier Zonen, Umstecken mit Zonen.
