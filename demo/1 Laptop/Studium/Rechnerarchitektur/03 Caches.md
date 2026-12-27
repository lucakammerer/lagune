---
tags: [era, vorlesung, speicher]
---
# Caches

Reading: [[Caches in a Nutshell.pdf]], highlights in [[Caches in a Nutshell highlights]].

- Zeitliche Lokalität :: kürzlich genutzte Daten werden bald wieder genutzt ^g-8j3itf
- Räumliche Lokalität :: Daten in der Nähe genutzter Daten werden bald genutzt ^g-8dnvbd
- Adressaufteilung bei einem Cache >>> ^g-4fzssy
  - Tag
  - Index
  - Offset
- Anzahl Offset-Bits bei 64 Byte Blöcken >> $6$ ^g-tsc11p
- Direkt abgebildeter Cache ;; jeder Block hat genau einen möglichen Platz ^g-qxnm4l
- Vollassoziativer Cache ;; jeder Block kann überall liegen ^g-zaoiho
- Die drei Arten von Cache-Misses >>1. ^g-3oitl8
  - Compulsory Miss
  - Capacity Miss
  - Conflict Miss
- Write-Back <> Änderungen werden erst beim Verdrängen in den Speicher geschrieben ^g-e166mc
- Write-Through <> Jeder Schreibzugriff geht sofort auch in den Speicher ^g-i9411r
- Durchschnittliche Zugriffszeit (AMAT) >> $t_{hit} + p_{miss} \cdot t_{penalty}$ ^g-u1hwnb
- LRU steht für {{Least Recently Used}}. ^g-kmfhxg

![[cache-hierarchy.svg]]

| Stufe | Typische Größe | Latenz |
| --- | --- | --- |
| L1 | 32 KiB | 4 Takte |
| L2 | 1 MiB | 12 Takte |
| L3 | 32 MiB | 40 Takte |
