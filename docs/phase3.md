# Phase 3: 12V-Trigger

FTDI wurde vorgezogen, weil das Relais auf dem Testhost den USB-DAC mit Strom versorgt.

## Was geht
- FTDI-Boards mit FT245 (Denkovi 4 und 8 Kanäle, generisch) und virtuelle Boards.
- USB-HID-Boards mit DCT-Tech-Protokoll, erkannt am USB-Port.
- Modbus (16 Kanäle) und LCUS (1 bis 8 Kanäle) hinter einem CH340-Chip. Der Chip steckt auch in vielen anderen
  Geräten. Deshalb wird nur beim Öffnen von **Add Relay Board** etwas an unbekannte Ports gesendet. Danach hat
  der Port wieder seine alten Einstellungen.
- Weniger Kanäle einstellen schaltet die wegfallenden Relais zuerst aus.
- GPIO am Raspberry Pi, 1 bis 16 Leitungen. Leitungen eines anderen Boards werden abgelehnt.
- Zuordnung zu Sinks, Ein- und Ausschaltverzögerung, Test, Override, Verhalten bei Start und Ende.
- Alle 2 Sekunden wird geprüft, ob ein Board fehlt oder neu eingesteckt wurde. Es bekommt dann seine
  Relais zurück, auch ohne offene Web-UI. Die Baseline verbindet nur neu, wenn die UI den Status abfragt.
- `triggers.yaml` und Board-IDs wie in der Baseline. Ein Modbus- oder LCUS-Board, das dort nach seinem Port heißt
  (`LCUS:/dev/ttyUSB0`), bekommt nach der ersten Antwort die ID seines USB-Ports. Dasselbe gilt für HID-Boards, die
  in alten Versionen nach ihrer Seriennummer hießen, wenn nur ein Board diese Nummer hat. Antwortet am seriellen Port etwas anderes
  nicht, wird es erst nach **Reconnect** oder erneutem Einstecken wieder gefragt.

## Was noch fehlt
- In der Web-UI lassen sich nur Custom Sinks zuordnen, über die API jeder Sink.

## Zu beachten
- **Relais, das den DAC selbst versorgt:** nicht dem Player zuordnen. Ohne Strom gibt es keinen Ausgang,
  ohne Ausgang keine Wiedergabe, und ohne Wiedergabe keinen Strom. „Override“ hält es an, aber nur bis zum
  Neustart des Programms. „Startup: All ON“ gilt dauerhaft, schaltet aber alle Kanäle des Boards ein.
- Beim Hinzufügen eines Boards gehen zuerst alle Relais aus.
- Liest das Board andere Pins zurück als geschrieben, steht das als Fehler am Board und im Log. Es wird
  dann nicht neu verbunden, sonst würden die Relais dauernd klicken.
- „Startup: No Change“ schaltet wie in der Baseline alles aus.
- Ein Player ohne Serververbindung oder ohne Ausgang zählt als gestoppt, die Ausschaltverzögerung läuft dann.
- Modbus und LCUS werden nach jedem Schalten zurückgelesen. Abweichungen oder Schweigen stehen als Warnung am Board. Ob der
  Kontakt wirklich schließt, meldet kein Board. GPIO meldet nichts.
- Boards schalten gleichzeitig. Am Ende des Programms haben alle zusammen 5 Sekunden, ein LCUS-Board mit 8 Relais braucht 1.
- Nach einem Absturz bleiben die Relais, wie sie sind, bis das Programm wieder startet. Docker startet es von selbst,
  im Add-on macht das **Watchdog**.
- GPIO: Was die Ausgänge nach dem Ende des Programms machen, bestimmt die Hardware.
- CH340-Boards brauchen in Docker `--device-cgroup-rule 'c 188:* rmw'`. Die Gerätedatei legt das Programm selbst an, auch
  wenn das Board später oder unter anderem Namen kommt. GPIO braucht `--device /dev/gpiochip0`
  (Raspberry Pi 5 mit älterem Kernel: `gpiochip4`).
- Docker braucht für USB `-v /dev/bus/usb:/dev/bus/usb --device-cgroup-rule 'c 189:* rmw'`.

## Geprüft
- `tests/triggers/run.sh`: simuliertes FT245 am virtuellen USB-Controller des Kernels, Server mit denselben
  Rechten wie in `docker/docker-compose.yml`. Pins je Kanal, 400 Schaltvorgänge, dreimal abziehen, Neustart.
- Dasselbe mit einem simulierten HID-Board, das unter seiner alten ID angelegt wird.
- Absturz (SIGKILL): Beim nächsten Start gehen die Relais aus.
- Modbus und LCUS nur in Unit-Tests gegen simulierte Boards an einem Pseudo-Terminal, GPIO nur gegen simulierte
  Leitungen. Der Kernel hier hat weder den CH340-Treiber noch GPIO.
- `tests/audio/recovery.sh`: ein Relais ohne Verzögerung folgt der Wiedergabe in allen Ausfalltests.
- `tests/contract/contract.py`: 125 von 125 Aufrufen wie die Baseline.
- Echtes FT245R-Board am Raspberry Pi (arm64, Docker): vom Nutzer am 2026-12-24 bestätigt, Wiedergabe ohne
  bemerktes Stocken. Umstecken des DACs während der Wiedergabe ist noch nicht zurückgemeldet.
- **Offen:** HID, Modbus, LCUS und GPIO an echter Hardware.
- **Offen:** ob auf dem Host der serielle Kernel-Treiber `ftdi_sio` geladen war und das Board abgeben musste.
