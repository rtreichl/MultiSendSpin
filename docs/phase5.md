# Phase 5: Auslieferung

Stand: 25.12.2026. Version 1 ist vollständig umgesetzt. Nichts ist veröffentlicht.

## Ergebnis

- `docker/`: eigenes Image auf Debian slim für amd64 und arm64, dazu eine Compose-Datei, die mit dem Rechner startet.
- `addon/`: Add-on für Home Assistant. Es fehlt nur die Zeile `image:`, sobald ein Image veröffentlicht ist.
- `.github/workflows/ci.yml`: prüft jede Änderung und baut beide Architekturen, veröffentlicht nichts.

## Ziele aus dem Design

| Messwert | Ziel | Rust | Baseline |
|---|---|---|---|
| Image amd64, komprimiert | ≤ 100 MB | 68 MB | 254,7 MB |
| RAM, 4 Player | höchstens die Hälfte | 63–70 MB | 233 MB |
| CPU mit PulseAudio, ohne Last | nicht mehr | 6,7 % | 6,4 % |
| CPU mit PulseAudio, unter Last | nicht mehr | 4,7 % | 5,7 % |
| Versatz zwischen Playern, Median | ≤ 1 ms | 0,06–0,11 ms | 0,07–0,18 ms |
| Aussetzer | keine | keine | keine |

Je ein Lauf über 45 s mit FLAC 48 kHz/24 Bit auf virtuellen Ausgängen. Bei der CPU liegen beide Programme gleichauf:
Einmal war das eine etwas besser, einmal das andere. Ein sicherer Vorteil ist nur der kleinere RAM- und Platzbedarf.

## Geprüft

| Test | Ergebnis |
|---|---|
| `tests/check.sh` | 708 Rust-Tests und die UI-Tests |
| `tests/image.sh` | Start, Health-Check, alle Bibliotheken, sauberes Ende, Größe |
| `tests/addon.sh` | Add-on-Modus mit nachgebautem Supervisor und PulseAudio: Ingress-Port, Einstellungen in `/data`, lässt beim Ende keine Module zurück |
| API-Vertrag | 137 von 137 Aufrufen |
| Ausfälle, Zonen, Relais, Line-in | alle bestanden |

## Nicht geprüft

- Das Add-on auf echtem Home Assistant OS, auch nicht das AppArmor-Profil (nur die Syntax). Es hat weniger Rechte als das
  Original: kein `SYS_NICE`, kein Zugriff auf `/config` und `/share`.
- Die CI-Datei ist nur auf Syntax geprüft, sie lief noch nie auf GitHub.
- Das eigene Image auf dem Raspberry Pi. Das Programm lief dort bisher im Image der Baseline.
