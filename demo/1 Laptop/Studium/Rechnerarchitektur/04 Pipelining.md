---
tags: [era, vorlesung]
---
# Pipelining

- Die fünf Stufen der klassischen RISC-Pipeline >>1. ^g-lcc97z
  - IF, Instruction Fetch
  - ID, Instruction Decode
  - EX, Execute
  - MEM, Memory Access
  - WB, Write Back
- Strukturhazard ;; zwei Befehle brauchen gleichzeitig dieselbe Ressource
- Datenhazard ;; ein Befehl braucht ein Ergebnis, das noch nicht geschrieben ist ^g-ipphcz
- Kontrollhazard ;; das Sprungziel ist noch nicht bekannt ^g-7ds1g0
- Forwarding >> Ergebnis wird direkt aus einer späteren Stufe an die EX-Stufe weitergeleitet ^g-dde917
- Load-Use-Hazard >> Auch mit Forwarding ist ein Stall von einem Takt nötig ^g-dpuqlm
- Speedup einer idealen Pipeline mit $k$ Stufen >> $k$ ^g-3rukzo
- Branch Prediction reduziert {{Kontrollhazards}}. ^g-2kpqwb