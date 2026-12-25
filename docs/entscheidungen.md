# Entscheidungen

## 2026-12-25: Weboberfläche (Befunde aus der HIG-Prüfung)

- **Die Ansicht steht in der Adresse** (`#99999901`, `#settings`, `#bulk`). Grund: Zurück-Taste und Neu laden funktionieren ohne eigenen Zustandsspeicher, das Gerät liefert weiter nur eine Seite aus.
- **Schlüssel entfernen fragt in einem eigenen Dialog** mit Folge und „Abbrechen“; die Bestätigung gilt erst nach gut einer halben Sekunde. Grund: Ein Doppelklick darf nicht durchlaufen, und der Schlüssel ist danach nicht wiederherstellbar.
- **Browser-Tests laufen gegen die echte API aus `core/`** (kleiner Testserver nur im Testbau) mit erfundenen Zählern, nicht gegen nachgebaute Antworten. Grund: kein Gerät nötig, und API und Seite können nicht unbemerkt auseinanderlaufen.
- **Kein neues Speicherformat und keine neue Schnittstelle.** Grund: Vorhandene Geräte behalten ihre Einstellungen.
