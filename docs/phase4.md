# Phase 4: Line-in

Ein Audio-Eingang des Hosts, zum Beispiel ein Plattenspieler, wird zur Quelle in Music Assistant.

## Einrichten

1. In der Web-UI unter **Line-in sources** den Eingang wählen und einen Namen vergeben. Fehlt der Eingang,
   unter **Settings → Sound Cards** ein Profil mit Eingang wählen, zum Beispiel
   „Analog Surround 7.1 Output + Analog Stereo Input“.
2. Der Status wechselt auf **Allow in Music Assistant**. Dort die Einrichtung des neuen Geräts öffnen und
   **Connect unpaired with audio input** wählen (Music Assistant 2.11.2 oder neuer).
3. Der Status wird **Ready**. Aufgenommen wird erst, wenn Music Assistant den Eingang abspielt (**Streaming**).

## Sicherheit

Die Verbindung ist verschlüsselt, aber keine Seite prüft, wer die andere ist: `sendspin-rs` kann noch kein
Pairing mit PIN. Wer im selben Netz einen Server vortäuscht, könnte mithören. Die Spezifikation verbietet das
für Mikrofone. Deshalb ist jeder Eingang einzeln einzuschalten, und die Web-UI warnt davor.

## Aufbau

- `src/line_in.rs`: je Eingang ein eigener Sendspin-Client mit der Rolle `source@v1`.
- `src/audio/capture.rs`: Aufnahme direkt über die Crate `pulseaudio`, PCM 48 kHz, 16 Bit, Stereo, 20-ms-Blöcke.
  Der Stream darf nicht wandern: Verschwindet der Eingang, endet die Aufnahme.
- `vendor/sendspin`: die Rolle selbst, siehe `UPSTREAM.md` dort.
- `line-ins.yaml` hat dasselbe Format wie in der C#-Version. Pairings werden nicht übernommen.

## Geprüft

`bash tests/audio/line_in.sh` (rund 45 s, möglichst ohne andere Last) spielt ein bekanntes Signal in Echtzeit in
einen virtuellen Eingang und vergleicht, was bei aiosendspin 14.0.0 ankommt:

| Prüfung | Ergebnis |
|---|---|
| Vor der Freigabe und vor dem Start | keine Aufnahme |
| Audio | Wert für Wert gleich, keine Lücke (12 s und zweimal 4 s, ohne die ersten 0,2 s) |
| Aufnahmezeitpunkt | im Median 0,6 bis 1,0 ms zu spät angegeben, höchstens 1,2 ms (Ziel 5 ms) |
| Eingang verschwindet | Aufnahme endet sofort, kein anderer Eingang springt ein |
| Eingang kommt zurück, Programm startet neu | nach rund 5 s wieder bereit, Freigabe bleibt |
| Meldungen des Servers über Regelverstöße | keine |

Mit abgeschaltetem Schutz („Don't move“) schlägt der Test fehl, er erkennt einen falschen Eingang also wirklich.

## Grenzen

- **Nicht geprüft:** echte Soundkarten mit Eingang und das echte Music Assistant.
- Der Eingang meldet immer „Signal vorhanden“. Music Assistant kann die Wiedergabe deshalb nicht von selbst
  starten, sobald eine Platte läuft. Dafür müsste das Programm ständig aufnehmen.
- Ein verschwundener Eingang steht je nach Zustand erst nach bis zu 12 s in der Web-UI.
