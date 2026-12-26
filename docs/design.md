# MultiSendSpin: Rust-Neuimplementierung des Multi-Room Audio Controllers

## Context

Die Baseline ([chrisuthe/Multi-SendSpin-Player-Container](https://github.com/chrisuthe/Multi-SendSpin-Player-Container), C#/.NET, MIT) macht aus einem Host mit mehreren Soundkarten mehrere Sendspin-Player für Music Assistant (MA). Sie soll in Rust neu entstehen, in einem eigenen Repository.

**Deine Ziele:** weniger Ressourcen, stabilere Wiedergabe, eigene wartbare Codebasis.

**Umfang V1:** Player-Kern mit bestehender Web-UI, Custom Sinks + Karten, 12V-Trigger, Line-in. Läuft als HAOS-Add-on und in Docker, amd64 und arm64.

**Nicht in V1:**
- MQTT (von dir abgewählt; die UI ruft es nicht auf)
- Lautstärketasten an USB-DACs (HID-Buttons): Die Endpunkte antworten sauber mit „nicht unterstützt“
- Swagger-Seite unter `/docs`
- Übernahme der Player-Identitäten: MA sieht die Player einmalig als neu
- Übernahme der HAOS-Konfiguration: Das neue Add-on hat ein eigenes `/data`. In Docker bleiben Dateinamen und YAML-Schlüssel gleich, vorhandene Dateien sind also lesbar

## Entscheidungen (bitte prüfen, hier kannst du widersprechen)

1. **Referenz ist der `dev`-Branch**, fest auf `7c9f0f3`. Nur dort gibt es Line-in, GPIO und das verschlüsselte Protokoll.

2. **Protokoll: offizielle Bibliothek `sendspin-rs`**, aus einem [Fork mit unseren Änderungen](https://github.com/rtreichl/sendspin-rs/compare/524d5d2...multisendspin) (bis 0.2.1 als Kopie in `vendor/`).
   - Liefert Verschlüsselung, FLAC/Opus/PCM-Decoder, Uhren-Sync und Driftkorrektur.
   - Stand: PR [Sendspin/sendspin-rs#125](https://github.com/Sendspin/sendspin-rs/pull/125) (`524d5d2`), weil er das aktuelle Audio-Format spricht. Er ist offen und noch nicht freigegeben. Rückfallebene ist `main` (`18dc94f`), das MA 2.11.2 nur mit aktiver Legacy-Option akzeptiert.
   - Die Version 0.4.0 auf crates.io ist noch unverschlüsselt und scheidet aus.
   - Verworfen: `syncspin`. Es kann Pairing, hat aber keine Driftkorrektur und keine Decoder, was dem Ziel „stabiler“ widerspricht.

3. **Audioausgabe: `SyncedPlayer` aus `sendspin-rs` über `cpal` mit Feature `pulseaudio`.** Kein eigener Sync-Code.
   - Puffergröße explizit setzen (Start: 2 × 50 ms), sonst gilt der große PulseAudio-Standardpuffer.
   - `cpal` setzt kein „Don't move“. Deshalb schließt der Player den Stream sofort, wenn sein Sink verschwindet.
   - Rückfallebene: eigene `PlayerOutput`-Implementierung direkt auf der Crate `pulseaudio`.
   - **Stand nach Phase 0:** [Fork von `cpal`](https://github.com/rtreichl/cpal/compare/e1612d5...multisendspin) mit „Don't move“, Puffer 2 × 100 ms. Gründe in [phase0.md](phase0.md).

4. **PulseAudio-Verwaltung über `pactl`**, wie in der Baseline (Geräte, Profile, Remap/Combine, `subscribe`).

5. **Web-UI fast unverändert übernehmen.** Das Backend liefert dieselbe REST-API und den kleinen Teil von SignalR-JSON, den die UI nutzt: negotiate, Handshake, Server-Nachrichten, Ping. Die UI ruft selbst keine Hub-Methoden auf.

6. **Line-in ohne PIN-Pairing.** `sendspin-rs` kann noch kein Pairing, und die `source`-Rolle fehlt ganz. V1 ergänzt die Rolle; du gibst den Eingang in MA einmal ausdrücklich frei.
   - **Folge:** Die Verbindung ist verschlüsselt, aber die Gegenseite ist nicht authentifiziert. Die Spezifikation verbietet das für Mikrofone. Jeder Eingang ist deshalb einzeln einzuschalten, mit Warnhinweis in der UI.

7. **Standardformat 48 kHz / 24 Bit FLAC**, Hi-Res wählbar. `dev` nimmt PCM bis 192 kHz und braucht damit laut eigenem Changelog rund 46 statt 11,5 MB Puffer pro Player.

## Aufbau

```
src/
  main.rs         Start, Router, geordnetes Herunterfahren
  env.rs          HAOS/Docker-Erkennung, Pfade, Einstellungen
  config.rs       YAML lesen und atomar schreiben
  signalr.rs      Minimaler SignalR-JSON-Hub (status, logs)
  api/            players, devices, cards, sinks, triggers, line_ins, onboarding, logs, system
  audio/          pactl.rs, formats.rs, tone.rs
  player/         mod.rs (ein Task je Player), session.rs (Sendspin-Sitzung)
  discovery.rs    mDNS-Suche nach MA
  devices.rs  cards.rs  sinks.rs  line_in.rs  mock.rs
  triggers/       mod.rs, hid.rs, ftdi.rs, modbus.rs, lcus.rs, gpio.rs
wwwroot/  docker/  addon/  tests/
```

- **Ein Task je Player** mit Befehlskanal und Statuskanal. Ablauf: Server finden, verbinden, spielen, bei Fehler mit wachsender Pause neu verbinden. Der 169 KB große `PlayerManagerService.cs` wird nicht 1:1 übertragen.
- **`sendspin`-Typen nur in `player/session.rs` und `line_in.rs`**, damit ein Bibliotheks-Update klein bleibt.
- **Crates:** `tokio`, `axum`, `tower-http`, `serde`, `serde_json`, ein gepflegter serde-YAML-Fork, `mdns-sd`, `cpal`, `pulseaudio`, `tracing`. Für Relais `hidapi`, `nusb`, `serialport`, `gpiocdev`; damit entfallen `libftdi` und `libgpiod` im Image.
- **Aus der Baseline übernommen:** `wwwroot/`, `docker/entrypoint.sh`, `docker/pulse-system.pa`, `docker/pulse-daemon.conf`, `multiroom-audio/config.yaml` und `apparmor.txt` (angepasst, neuer Slug, ohne MQTT-Optionen). MIT-Hinweis in `LICENSES.md`.

## Phasen

Jede Phase endet lauffähig, mit Tests und einem Commit.

### Phase 0: Audio-Nachweis (hartes Tor)
Minimalprogramm: zwei Player auf zwei PulseAudio-Null-Sinks im Container, gegen `aiosendspin` 14.0.0 (die Version aus MA 2.11.2). Beide Monitore aufnehmen und den Versatz per Kreuzkorrelation messen.

Weiter geht es nur, wenn:
- FLAC, Opus und PCM hörbar korrekt dekodiert werden
- der Versatz im eingeschwungenen Zustand im Median ≤ 1 ms liegt (Vorgabe der Spezifikation: ±1 ms)
- unter CPU-Last keine Aussetzer entstehen, verglichen mit der Baseline im selben Test
- beim Entfernen eines Sinks kein Ton auf dem anderen landet
- **du** es einmal mit echtem MA und echten DACs bestätigst

Scheitert ein Punkt an `cpal`, kommt zuerst die Rückfallebene aus Entscheidung 3.

### Phase 1: Player-Kern mit UI
- Player anlegen, ändern, umbenennen, löschen, starten, stoppen; Lautstärke, Mute, Delay, Format, Statistik
- Geräte mit Alias, Ausblenden, Maximallautstärke; Wiedererkennung nach Umstecken; Auto-Resume
- Alle übrigen Endpunkte, die die UI aufruft: Startup, Onboarding, Testton, Logs, Diagnose, Puffer-Einstellung, Health
- Ein Fehler in einer Startphase blockiert nie die UI
- `MOCK_HARDWARE=true` für Entwicklung ohne Audio

### Phase 2: Karten und Custom Sinks
- Profile, Mute und Maximallautstärke je Karte; Remap, Combine, Stereo-Paare, Import, Neuladen
- Verhalten, das erhalten bleiben muss: Mono-Remap ohne Übersprechen, Beschreibungen mit Leerzeichen, einmaliges Suspend/Resume beim Start (`reset_sinks`)
- Beim Start vorhandene Module abgleichen: Auf HAOS läuft PulseAudio weiter, wenn das Add-on neu startet

### Phase 3: 12V-Trigger
- HID, FTDI (Denkovi 8/4, generisch), Modbus, LCUS, GPIO, Mock
- Zuordnung zu Playern und Sinks, Ein-/Ausschaltverzögerung, Override, Test, Verhalten bei Start und Ende. Standard ist „alles aus“, auch bei SIGTERM
- Board-IDs wie in der Baseline ableiten, damit Zuordnungen lesbar bleiben

### Phase 4: Line-in
- `source@v1` in `sendspin-rs` ergänzen: Rolle im Builder, `client-stream/start` und `/end`, `source` in `client/state` und `server/command`, Binärtyp 12. Dazu prüfen, dass Uhren-Sync und erster Status auch ohne Player-Rolle laufen
- Aufnahme direkt über die Crate `pulseaudio` mit „Don't move“, damit nie ein anderes Mikrofon einspringt; PCM 48 kHz/16 Bit/Stereo in 20-ms-Blöcken
- `wwwroot/js/line-ins.js`: PIN-Anzeige durch „In Music Assistant freigeben“ und Warnhinweis ersetzen

### Phase 5: Auslieferung
- Mehrstufiges Dockerfile auf Debian slim, Add-on-Metadaten, CI für fmt, clippy, Tests und beide Architekturen
- README mit Einrichtung und bekannten Grenzen

## Verifikation

- **API-Vertrag:** Baseline-Image `:dev` mit `MOCK_HARDWARE=true` starten, JSON aller von der UI genutzten Endpunkte als Fixtures speichern, Feldnamen und Typen vergleichen.
- **UI:** alle Dialoge im Browser gegen das Rust-Backend durchklicken; vorhandene JS-Tests der Baseline mitlaufen lassen.
- **Unit-Tests:** Format-Katalog, YAML-Migration des Delays, Sink-Reihenfolge, Trigger-Logik, SignalR-Framing. Relais-Bytes aus `RelayProtocolTests.cs` und `GpioRelayBoardTests.cs`.
- **Sync-Test:** etwa eine Minute je Lauf, reproduzierbar im Container. Unabhängige Testgruppen laufen parallel.
- **Ressourcen, Baseline und Rust mit gleicher Player-Zahl und gleichem Format:**

| Messwert | Baseline | Ziel |
|---|---|---|
| Image amd64, komprimiert | 254,7 MB (`dev`), 204,8 MB (5.3.0) | ≤ 100 MB |
| RAM und CPU, 4 Player | noch nicht gemessen, folgt in Phase 0 | höchstens halb so viel RAM, nicht mehr CPU |

- **Nur du kannst prüfen:** Gleichlauf echter DACs, Relais-Boards, GPIO, physischer Line-in, Installation auf deinem HAOS.

## Voraussetzungen und Risiken

- **Docker Desktop muss laufen**, es ist aktuell gestoppt. Rust ist lokal nicht installiert; gebaut und getestet wird im Container.
- **Downloads bei der Umsetzung:** Rust- und Debian-Images, Crates, das Baseline-Image (rund 255 MB) und `aiosendspin` als Testserver.
- **Größtes Risiko ist `sendspin-rs`:** offiziell, aber als „WIP“ markiert. Bekannt sind hörbare Klicks der Sync-Korrektur unter Last ([Sendspin/sendspin-rs#129](https://github.com/Sendspin/sendspin-rs/issues/129)). Phase 0 deckt das früh auf.
- **Das Protokoll ändert sich noch** (1.0.0-rc2). Updates der Bibliothek sind einzuplanen.
- **Getrennte Freigabe nötig:** GitHub-Repo anlegen, pushen, Images veröffentlichen, die `source`-Rolle upstream anbieten.

## Nächster Schritt nach Freigabe

Git-Repo in `D:\Projekte\MultiSendSpin` anlegen, diesen Plan als `docs/design.md` ablegen und Phase 0 umsetzen. Danach lege ich dir die Messwerte vor, bevor Phase 1 beginnt.
