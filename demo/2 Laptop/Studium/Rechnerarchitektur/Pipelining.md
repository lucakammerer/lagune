# Pipelining

Fünf Stufen: Befehl holen, dekodieren, ausführen, Speicherzugriff, zurückschreiben.

n Befehle brauchen in einer Pipeline mit k Stufen k + n − 1 Takte, wenn nichts dazwischenkommt.
Ohne Pipeline wären es k · n. Für 5 Stufen und 100 Befehle also 104 statt 500.

## Konflikte

- Struktur: Zwei Befehle brauchen im selben Takt dasselbe Bauteil.
- Daten: Ein Befehl braucht ein Ergebnis, das noch nicht fertig ist.
- Steuerung: Nach einem Sprung ist noch offen, welcher Befehl als nächster kommt.

Forwarding löst viele Datenkonflikte. Folgt auf ein Laden sofort die Benutzung, bleibt trotzdem
ein Wartetakt.
