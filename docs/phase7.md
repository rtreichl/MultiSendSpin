# Phase 7: Neue Namen, neues Aussehen, Deutsch

Stand: 26.12.2026, noch nicht veröffentlicht.

## Namen

Die Web-UI sagt, was die Dinge sind: „12V Triggers“ heißt **Relais**, „Custom Sinks“ **Zonen**, „Override“ **Dauerhaft an**,
„Setup“ **Übersicht**. API, YAML-Schlüssel und MQTT-Kennungen sind gleich geblieben, damit vorhandene Einstellungen und der
Vergleich mit dem Original weiter gelten. Im Code heißen die Dinge deshalb weiter `trigger` und `sink`.

„Startup: No Change“ ist aus der Auswahl verschwunden: Beim Start gingen auch damit alle Relais aus.

## Aussehen

Player, Übersicht, Zonen, Relais und Einstellungen sind Seiten mit eigener Adresse (`#relays`), Dialoge gibt es nur noch
zum Anlegen und Bearbeiten. Alle Farben stehen am Anfang von `wwwroot/css/style.css`, je einmal für hell und dunkel.

## Sprachen

- Ein JSON je Sprache in `wwwroot/translations/`, verschachtelt wie bei Home Assistant. Was fehlt, erscheint englisch.
- `t()` gibt einfachen Text zurück, `th()` dasselbe für HTML. In den Texten steht nie HTML.
- Der Server spricht nur Englisch. `serverText()` erkennt seine Meldungen an den englischen Texten unter `server` und
  übersetzt sie. **Ändert sich eine Meldung in Rust, muss `en.json` folgen**, ein Test vergleicht beides.
- Die Tests finden fehlende, übrige und fest eingebaute Texte sowie falsche Platzhalter.
- Englisch bleiben die Logs, die Namen in Home Assistant und was Hardware und PulseAudio selbst melden.
- Eine neue Sprache: siehe README, Abschnitt „Languages“.

## Geprüft

In Chrome mit simulierter Hardware auf Deutsch: alle Seiten, zehn Dialoge und der Assistent mit 390 Pixeln Breite, alle
Seiten mit 1280 Pixeln. Kein Kontrast unter 4,5, nichts ragt über den Rand. Nicht geprüft: andere Browser, ein echtes
Handy, ein Screenreader.
