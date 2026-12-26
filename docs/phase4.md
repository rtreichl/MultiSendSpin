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

Die Verbindung ist verschlüsselt, aber beim ersten Mal prüft keine Seite, wer die andere ist: `sendspin-rs` kann noch
kein Pairing mit PIN. Wer genau dann im selben Netz einen Server vortäuscht, könnte mithören. Die Spezifikation verbietet
das für Mikrofone. Deshalb ist jeder Eingang einzeln einzuschalten, und die Web-UI warnt davor.

Mit der Freigabe merkt sich der Eingang den Schlüssel des Servers (`server_id`). Danach verbindet er sich nur noch mit
diesem, die Verschlüsselung beweist den Schlüssel. Antwortet ein anderer, steht **Unknown server** in der Web-UI. Nach
einer Neuinstallation von Music Assistant hilft dort **Trust new server**.

## Von selbst starten

**Start by itself** ist je Eingang wählbar und standardmäßig aus. Das Programm nimmt dann ständig auf, sendet aber nur,
während Music Assistant spielt. Lauter als etwa -50 dBFS für 0,5 s gilt als Musik, 5 s unter -56 dBFS als Stille. Diese
Werte sind geschätzt, nicht an echten Plattenspielern gemessen. Der Ton selbst wird nicht verändert.

- Auch in Music Assistant muss der automatische Start für diesen Eingang eingeschaltet sein.
- Music Assistant beendet einen Eingang nach etwa 60 s Stille, auch einen von Hand gestarteten.
- Läuft beim Verbinden schon Musik, startet sie nicht von selbst. Sonst würde jede kurze Störung sie wieder starten.

## Aufbau

- `src/line_in.rs`: je Eingang ein eigener Sendspin-Client mit der Rolle `source@v1`.
- `src/audio/capture.rs`: Aufnahme direkt über die Crate `pulseaudio`, PCM 48 kHz, 16 Bit, Stereo, 20-ms-Blöcke.
  Der Stream darf nicht wandern: Verschwindet der Eingang, endet die Aufnahme.
- Ein Eingang gehört zu seiner Soundkarte an ihrem USB-Port, nicht zum Namen in PulseAudio. In Docker enthält der
  Name die Kartennummer, und die kann nach einem Neustart eine andere Karte haben.
- [Fork von `sendspin-rs`](https://github.com/rtreichl/sendspin-rs/compare/524d5d2...multisendspin): die Rolle selbst.
- `line-ins.yaml` der C#-Version wird gelesen. Dort steht nur der Name, die Karte wird beim ersten Fund ergänzt.
  Pairings werden nicht übernommen.

## Geprüft

`bash tests/audio/line_in.sh` (rund 45 s, möglichst ohne andere Last) spielt ein bekanntes Signal in Echtzeit in
einen virtuellen Eingang und vergleicht, was bei aiosendspin 14.0.0 ankommt:

| Prüfung | Ergebnis |
|---|---|
| Vor der Freigabe und vor dem Start | keine Aufnahme |
| Audio | Wert für Wert gleich, keine Lücke (12 s und zweimal 4 s, ohne die ersten 0,2 s) |
| Aufnahmezeitpunkt | im Median 0,6 bis 1,0 ms zu spät angegeben, höchstens 1,2 ms (Ziel 5 ms) |
| Eingang verschwindet | Aufnahme endet sofort, kein anderer Eingang springt ein |
| Andere Karte bekommt den alten Namen | wird nicht aufgenommen |
| Eingang kommt unter neuer Nummer zurück, Programm startet neu | nach rund 5 s wieder bereit, Freigabe bleibt |
| Meldungen des Servers über Regelverstöße | keine |

`tests/audio/line_in_options.py` läuft dabei mit: Stille und Musik erkennen, ein zweiter Start während der Wiedergabe,
anderer Eingang ohne neue Freigabe, gescheiterte Aufnahme ohne Trennung, Server mit anderem Schlüssel.

Mit abgeschaltetem Schutz („Don't move“) schlägt der Test fehl, er erkennt einen falschen Eingang also wirklich.

## Grenzen

- **Nicht geprüft:** echte Soundkarten mit Eingang und das echte Music Assistant.
- Steckt die Karte in einem anderen USB-Port, gilt sie als andere Karte: in der Liste den Eingang neu wählen. Die
  Freigabe bleibt.
  Billige Karten haben oft alle dieselbe Seriennummer, an ihr ist eine Verwechslung nicht zu erkennen.
- Ohne **Start by itself** meldet der Eingang immer „Signal vorhanden“.
- Ein verschwundener Eingang steht je nach Zustand erst nach bis zu 12 s in der Web-UI.
