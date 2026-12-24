# Phase 3: 12V-Trigger (Teil 1: FTDI)

Vorgezogen, weil das Relais auf dem Testhost den USB-DAC mit Strom versorgt.

## Was geht
- FTDI-Boards mit FT245 (Denkovi 4 und 8 Kanäle, generisch) und virtuelle Boards.
- Zuordnung zu Sinks, Ein- und Ausschaltverzögerung, Test, Override, Verhalten bei Start und Ende.
- Alle 2 Sekunden wird geprüft, ob ein Board fehlt oder neu eingesteckt wurde. Es bekommt dann seine
  Relais zurück, auch ohne offene Web-UI. Die Baseline verbindet nur neu, wenn die UI den Status abfragt.
- `triggers.yaml` und Board-IDs wie in der Baseline.

## Was noch fehlt
- USB-HID, Modbus, LCUS und GPIO. Einträge bleiben in der Datei erhalten, das Board zeigt einen Fehler.
- In der Web-UI lassen sich nur Custom Sinks zuordnen, also erst mit Phase 2. Über die API geht jeder Sink.

## Zu beachten
- **Relais, das den DAC selbst versorgt:** nicht dem Player zuordnen. Ohne Strom gibt es keinen Ausgang,
  ohne Ausgang keine Wiedergabe, und ohne Wiedergabe keinen Strom. „Override“ hält es an, aber nur bis zum
  Neustart des Programms. „Startup: All ON“ gilt dauerhaft, schaltet aber alle Kanäle des Boards ein.
- Beim Hinzufügen eines Boards gehen zuerst alle Relais aus.
- Liest das Board andere Pins zurück als geschrieben, steht das als Fehler am Board und im Log. Es wird
  dann nicht neu verbunden, sonst würden die Relais dauernd klicken.
- „Startup: No Change“ schaltet wie in der Baseline alles aus.
- Ein Player ohne Serververbindung oder ohne Ausgang zählt als gestoppt, die Ausschaltverzögerung läuft dann.
- Docker braucht `-v /dev/bus/usb:/dev/bus/usb --device-cgroup-rule 'c 189:* rmw'`.

## Geprüft
- `tests/triggers/run.sh`: simuliertes FT245 am virtuellen USB-Controller des Kernels, Server mit denselben
  Rechten wie in `dac-test.sh`. Pins je Kanal, 400 Schaltvorgänge, dreimal abziehen, Neustart.
- `tests/audio/recovery.sh`: ein Relais ohne Verzögerung folgt der Wiedergabe in allen Ausfalltests.
- `tests/contract/contract.py`: 83 von 83 Aufrufen wie die Baseline.
- Echtes FT245R-Board am Raspberry Pi (arm64, Docker): vom Nutzer am 2026-12-24 bestätigt, Wiedergabe ohne
  bemerktes Stocken. Umstecken des DACs während der Wiedergabe ist noch nicht zurückgemeldet.
- **Offen:** ob auf dem Host der serielle Kernel-Treiber `ftdi_sio` geladen war und das Board abgeben musste.
