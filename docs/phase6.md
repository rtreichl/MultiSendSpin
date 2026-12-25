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
- Fällt genau zwischen Stopp und Start der Strom aus, bleiben beide Container gestoppt.

## Geprüft

| Test | Ergebnis |
|---|---|
| `tests/mqtt.sh` | gegen einen echten Broker: falsches Passwort, Broker weg und wieder da, gelöschtes Board, Reste, Neustart |
| `tests/update.sh` | in einem eigenen Docker: Image fehlt, stürzt ab, wird nicht gesund, gutes Update |
| `tests/addon.sh` | Neustart über den nachgebauten Supervisor, keine Update-Entität |
| Home Assistant (Image `stable`) | findet alle Entitäten; Override, Neustart, Störungen und Update-Anzeige von dort aus ausgelöst |

Das echte Home Assistant lief einmal von Hand, es ist zu groß für die ständigen Tests. Nicht geprüft: ein Update auf dem
Raspberry Pi, von GitHub und als echtes Add-on.
