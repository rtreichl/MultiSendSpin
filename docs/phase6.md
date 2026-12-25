# Phase 6: Übersicht, MQTT und Selbst-Update

Stand: 25.12.2026, Version 0.2.0.

## Übersicht

Eigene Seite `#setup` in `wwwroot/js/setup-view.js`: Programm → Soundkarten und Relaisboards → Ausgänge mit Kanälen und
Playern, Relais oder GPIO-Pins → Verstärker. `buildSetup()` leitet das Bild aus der vorhandenen API ab, das Zeichnen ist
davon getrennt. Auf schmalen Bildschirmen stehen die Verbindungen als Text in den Kästen. Die Seite zeigt nur an, geändert
wird in den vorhandenen Dialogen. Line-in ist nicht enthalten.

## MQTT

- `src/mqtt.rs`: Ein Vergleich je Sekunde, gesendet wird nur, was sich geändert hat. Je Entität ein eigenes
  Discovery-Topic, damit Gelöschtes auch in Home Assistant verschwindet, auch wenn das Programm dabei aus war.
- Umfang nach Absprache: Neustart, Version, Update, „läuft“, Relais und Störungen. Keine Player-Steuerung, die hat
  Music Assistant.
- Befehle, die der Broker aufbewahrt (retained), werden nie ausgeführt und gelöscht. Sonst gäbe es eine Neustart-Schleife.
- Ohne TLS. Anders als beim Original gibt es keine Umgebungsvariablen, nur die Web-UI und `mqtt.yaml`.
- Als Add-on übernimmt der Supervisor Neustart und Updates.
- Das Passwort gilt nur für die Adresse und den Port, für die es eingegeben wurde. Sonst könnte es sich jeder, der die
  Web-UI erreicht, an einen eigenen Rechner schicken lassen.

## Selbst-Update

Ein Container kann sich nicht selbst ersetzen. `src/update.rs` lädt das neue Image und startet einen Helfer aus dem alten.
Der Helfer benennt den alten Container um, legt den neuen an, stoppt den alten, startet den neuen und wartet bis zu 180 s
auf den Health-Check. Klappt etwas nicht, kommt der alte zurück und meldet den Grund.

- Angeboten wird das nur mit `/var/run/docker.sock`, Host-Netzwerk und dem Image `ghcr.io/rtreichl/multisendspin:latest`.
  Aus MQTT kommt nie eine Adresse, nur der Auftrag.
- **Risiko:** Der Docker-Zugriff bedeutet volle Kontrolle über den Rechner. So entschieden, deshalb ist die Zeile in der
  Compose-Datei auskommentiert und mit Hinweis versehen.
- Docker löscht das alte Image, sobald `latest` auf ein neues zeigt. Es heißt deshalb während des Updates
  `multisendspin:previous`.
- `docker compose up -d` legt den Container nach einem Update einmal neu an, mit derselben Version.
- Fällt genau zwischen Stopp und Start der Strom aus, bleiben beide Container gestoppt. Der alte heißt dann
  `multisendspin-old-<Nummer>` und stört spätere Updates nicht.
- Scheitert ein Update, bekommt das laufende Image den Namen `latest` zurück. Sonst startet das nächste
  `docker compose up -d` die kaputte Version.

## Geprüft

| Test | Ergebnis |
|---|---|
| `tests/mqtt.sh` | gegen einen echten Broker: falsches Passwort, Broker weg und wieder da, gelöschtes Board, Reste, Neustart |
| `tests/update.sh` | in eigenen Dockern: Image fehlt, stürzt ab, wird nicht gesund, danach `compose up`; gutes Update trotz Rest eines alten, danach Update von Hand |
| `tests/addon.sh` | Neustart über den nachgebauten Supervisor, keine Update-Entität |
| Home Assistant (Image `stable`) | findet alle Entitäten; Override, Neustart, Störungen und Update-Anzeige von dort aus ausgelöst |

Das echte Home Assistant lief einmal von Hand, es ist zu groß für die ständigen Tests. Nicht geprüft: ein Update auf dem
Raspberry Pi, von GitHub und als echtes Add-on.
