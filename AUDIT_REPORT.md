# Audit StencilCraft – 04.11.2026

Untersuchter Stand: `c8c3e2d` (main). „Große Änderung“ = `4ac5188` (Freihand, englische Oberfläche, Show-Schalter ↔ Lagenliste),
letzter funktionierender Stand laut Nutzer = `711ec6d`. Kein Code geändert. Kundendaten nur lokal ausgewertet, hier nur Zahlen.

## 1. Zusammenfassung

1. **kritisch – Editor zeigt keine Pads (nachgestellt, Ursache belegt).** Nach jedem Seitenwechsel gleichen die Show-Schalter
   (Copper/Paste/Component/Mask) die Lagen der **alten** Seite ab. Im Generator wechselt schon das Anklicken eines Packages
   still die Seite → Schalter aus → leere Zeichenfläche. Eingeführt durch `4ac5188` (Abgleich), ausgelöst durch alten Ablauf in `switchSide`.
2. **hoch – Freihand-Änderungen machen das Projekt nicht „ungespeichert“ und sind nicht rückgängig zu machen** (Code-Befund).
   Neu in `4ac5188`.
3. **mittel – Abweichungen zu PCB-I bei Öffnungsgrößen** (rigidflex-Datensatz): TOP 94 % der Öffnungen an gleicher Stelle,
   aber 904 BGA-Öffnungen 0,25 mm mit +24 % Fläche, BOT fehlen 50 große Öffnungen (1,95 / 4,75 mm).
   **Bestand schon vor `4ac5188`:** alter und neuer Stand erzeugen Öffnung für Öffnung dieselbe Schablone.
4. **mittel – Kundenpaste geht verloren, wenn eine Skizze an ein Pad ohne Regelgeometrie gehängt wird** (bekannter `shortcut:` im Code).
5. **niedrig – unterschiedliche Toleranzen für ausgeblendete Pads** (Platine 0,15 mm, Editor 0,01 mm).

## 2. Befunde

### B1 kritisch – Show-Schalter folgen der falschen Seite (Editor leer)
- **Datei:** `static/app.js:1948` `syncPreviewFromLayers()` (aufgerufen in `renderLayerTable()`, `:1993`),
  `static/app.js:6454` `switchSide()`, `static/app.js:6447` `state.side = d.active` (in `refreshSides()`),
  `static/app.js:4520` `selectPackage()` (stiller Seitenwechsel). Gleiches in `stencilcraft-desktop/ui/app.js`.
- **Ablauf:** `switchSide(neu)` → `loadLayers()` → `renderLayerTable()` → `syncPreviewFromLayers()` liest `state.side` = **alte** Seite
  → deren Lagen sind nach dem Wechsel ausgeblendet → Copper/Paste/Component werden abgehakt. Erst danach setzt `refreshSides()`
  `state.side` auf die neue Seite, ohne erneuten Abgleich.
- **Beweis (Dev-Server, Generator-Fenster `?view=package`, Datensatz CWB3):**
  - Package nur auf BOT gewählt → Seite `bot`, Schalter an; danach Package auf TOP → Seite `top`, **alle drei Schalter aus**,
    obwohl TOP_LAYER, top_stencil, COMP_+_TOP laut Server sichtbar sind.
  - Danach `syncPreviewFromLayers()` von Hand aufgerufen → alle drei Schalter wieder an. Damit ist die Reihenfolge die Ursache.
  - Das Rust-Backend filtert `pads` in der Vorschau nicht (`engine/mod.rs` Feld `"pads"` ungefiltert), Daten sind da.
- **Seit wann:** Abgleich `syncPreviewFromLayers` neu in `4ac5188`; stiller Seitenwechsel in `selectPackage` seit `4a2d2a2`;
  Reihenfolge `loadLayers` vor `refreshSides` in `switchSide` schon seit `0026310`. Erst die Kombination macht den Fehler.
- **Mein Fix von heute `c8c3e2d`** (Schalter folgen dem TOP/BOT-Schalter) war richtig für seinen Fall, behebt B1 aber nicht.
- **Lösungsvorschlag:** in `switchSide` die neue Seite setzen, bevor die Lagen neu gezeichnet werden (`state.side = side` direkt
  nach erfolgreichem `POST /api/side`), oder `syncPreviewFromLayers()` nach `refreshSides()` erneut aufrufen. Grundsätzlicher:
  Editor-Schalter nicht von der Lagenliste abhängig machen, wenn die Seite wechselt (Nutzerentscheidung, s. 5.).
- **Regressionstest:** Browser-Test fehlt im Projekt (kein JS-Testlauf). Vorschlag: kleine Prüfung im Dev-Server-Skript
  (Package BOT → Package TOP → Schalter müssen an sein).

### B2 hoch – Freihand ohne Undo und ohne „ungespeichert“
- **Datei:** `core/src/engine/project.rs:~590–660` `edit_label()` kennt `POST /api/package/{n}/freehand` nicht → `None`;
  `api.rs:280` zeichnet dann keinen Undo-Schritt auf. `dirty = true` wird nur in `record_undo` gesetzt (`project.rs:261`).
  Route `api.rs:738` setzt selbst kein `dirty`.
- **Folge (aus dem Code abgeleitet, nicht im Fenster geprüft):** Pads ausblenden / Skizzen ändern → kein Strg+Z, und
  das Projekt gilt als gespeichert; Schließen ohne Rückfrage kann die Änderungen verlieren (Autosave alle 60 s mildert das).
- **Neu in `4ac5188`.** **Fix:** Label `("POST", ["api","package",n,"freehand"]) => format!("Freehand {n}")` + Test.

### B3 mittel – Abweichungen zu PCB-I (rigidflex)
- **Referenz:** `example/Generate Stencil Pads/47_top_stencil.ger`, `48_bot_stencil.ger`.
  **Hinweis:** gehört **nicht** zu CWB3 (Platine dort ca. 54 × 60 mm, Referenz ca. 77 × 41 mm), sondern zu
  `designodb_rigidflex.tgz` (Ausdehnung und Anzahl passen: TOP 2238 bei uns gegenüber 2246).
- **Vergleich** (Skript s. 6., absolute Koordinaten, Zuordnung über Mittelpunkt, Toleranz max(0,05 mm, halbe Öffnungsbreite)):

  | | Referenz | StencilCraft | gleiche Stelle | nur Ref. | nur wir | Fläche gesamt |
  |---|---|---|---|---|---|---|
  | TOP | 2246 | 2238 | 2101 | 145 | 137 | 397,4 / 510,1 mm² |
  | BOT | 170 | 145 | 109 | 61 | 36 | 667,6 / 27,4 mm² |

- **TOP nach Größe (Referenz-Öffnung → unsere Flächenabweichung, Median):** 0,25 × 0,25 mm n=904 **+24 %**;
  0,23 × 0,28 n=666 −0,3 %; 0,85 × 0,85 n=111 0 %; 0,39 × 0,51 n=146 **−14 %**; 0,35 × 0,25 n=14 **−30 %**.
  Nur Referenz: v. a. 0,28 × 0,28 (70), 0,25 × 0,25 (55). Nur wir: 0,75 × 0,75 (46), 0,85 × 5,0 (13).
- **BOT:** Referenz hat 25 × 1,95 mm und 25 × 4,75 mm große Öffnungen, die bei uns fehlen; wir haben 30 × 0,15 × 0,8 mm,
  die in der Referenz fehlen. Unsere BOT-Datei enthält Öffnungen bei x ≈ −79 mm (Referenz min. x 5,2) – Ursache offen (Flex-Bereich?).
- **Vermutete Ursachen (unbelegt):** andere Regel/Form für kleine BGA-Öffnungen (rund ↔ eckig), andere Regeln je Package;
  die PCB-I-Einstellungen beim Referenz-Export sind nicht bekannt (Regelbaum-XMLs in `example/` gehören evtl. dazu).
- **Zusammenhang mit `4ac5188`: keiner.** `711ec6d` in eigenem Arbeitsordner gebaut, beide Stände mit leerem Benutzerordner
  (Standardbibliothek) gestartet, Generate + Export: rigidflex TOP 2238/2238 und BOT 145/145 Öffnungen identisch (0 % Flächenabweichung),
  CWB3 TOP 730/730 und BOT 451/451 identisch. Die Schablonen-Geometrie hat sich durch die große Änderung nicht verändert.

### B4 mittel – Kundenpaste geht bei Skizze an Pad ohne Regelgeometrie verloren
- `core/src/engine/mod.rs:965`, im Code als `shortcut:` dokumentiert. Neu in `4ac5188`. Fix: Original als Slice übernehmen.

### B5 niedrig – Toleranzen ausgeblendeter Pads
- Platine `mod.rs:937` `is_ignored(.., 0.15)`, Editor `mod.rs:1273` `is_ignored(.., 0.01)`. Bei Fingerpads (Mitten < 0,15 mm)
  kann auf der Platine ein Nachbarpad mit ausgeblendet werden. Nicht nachgestellt. Neu in `4ac5188`.

### B6 niedrig – Verhaltensänderungen ohne Fehler
- Bearbeitete „Other“-Packages landen jetzt in der Kundenbibliothek (`mod.rs:1532`), vorher nie.
- CSV-Kopfzeile der Analyse jetzt englisch (`analysis.rs:107`) – externe Auswertungen per Spaltenname müssen angepasst werden.
- `report.rs` (Kundenbericht) noch deutsch – bewusst offen laut Übergabe.

### Geprüft ohne Befund
- Abwärtskompatibilität: neue Felder `ignored_pads`/`freehand` mit `#[serde(default)]` → alte Projekte/Bibliotheken laden.
- Keine Text-Vergleiche auf alte deutsche Meldungen in `static/app.js`; `rulesets.rs:172` konsistent mit `:87` umgestellt.
- Keine umbenannten Routen/öffentlichen Funktionen; einziger Aufrufer der neuen Route ist `saveFreehand`.
- Einheiten, Drehung/Spiegelung bestehender Felder unverändert (`frame_to_pkg`/`pkg_to_frame` wie vorher).
- `stencilcraft-desktop/ui/app.js` und `style.css` identisch mit `static/`; `ui/index.html` unterscheidet sich nur in den
  vom Build-Skript ersetzten Pfaden.

## 3. Bezug zur großen Änderung

| Befund | durch `4ac5188` | vorher schon |
|---|---|---|
| B1 Editor leer | ja (Abgleich neu) | Teile: stiller Seitenwechsel `4a2d2a2`, Reihenfolge `switchSide` `0026310` |
| B2 Freihand Undo/dirty | ja | – |
| B3 PCB-I-Abweichungen | nein (Export alt = neu, belegt) | ja |
| B4, B5 | ja | – |

## 4. Fehlende Tests
- Kein Test für die Oberfläche überhaupt (kein JS-Testlauf, kein Linter). B1 wäre mit einem Ablauf-Test
  „Seite wechseln → Schalter-Zustand“ aufgefallen.
- `project.rs`: kein Test, dass jede ändernde Route ein Undo-Label hat (B2). Vorschlag: Liste aller POST-Routen aus `api.rs`
  gegen `edit_label` prüfen.
- Kein Vergleichstest gegen PCB-I-Referenz (B3). Das Skript unten kann als Grundlage dienen.

## 5. Empfohlene Reihenfolge
1. B1 (Editor leer) – ein bis zwei Zeilen in `switchSide`, dazu Entscheidung: sollen Editor-Schalter überhaupt der Lagenliste folgen?
2. B2 (Undo/dirty für Freihand) – eine Zeile + Rust-Test.
3. B4, B5.
4. B3 – erst klären, mit welchen PCB-I-Einstellungen die Referenz erzeugt wurde; dann je Größenklasse untersuchen.

## 6. Werkzeuge und Läufe
- Tests: `cargo test -p stencil_core --release` → 67 bestanden (Lauf beim Build von `c8c3e2d`, 14:3x Uhr).
- `node --check static/app.js` → Syntax ok. Clippy ist nicht installiert, JS-Linter nicht vorhanden.
- Vergleichsskript (außerhalb des Repos): `C:\Users\anma\AppData\Local\Temp\claude\b2cc5050ae1f59a2\c8a26e29-ac7d-49a5-a9c0-2b7c8eb56530\scratchpad\cmp_gerber.py`
  Aufruf: `python -I cmp_gerber.py REF.ger UNSER.gbr --noshift`. Selbsttest Referenz gegen sich selbst: 2246/2246, 0 % Abweichung.
- Randfälle (leere/ungültige/sehr große Eingaben) **nicht** geprüft – nicht Teil dieses Fehlerbilds, Zeit auf B1–B3 gelegt.

## 7. Umsetzung (04.11.2026, nach Freigabe „alles beheben“)

| Befund | Commit | Regressionstest | Nachweis |
|---|---|---|---|
| B1 Editor leer | `bcb5921` | kein JS-Testlauf im Projekt; im Dev-Server geprüft | Generator-Fenster: Packages TOP/BOT abwechselnd gewählt → Schalter bleiben an; Lage TOP_LAYER in Lagenliste aus/an → Copper-Schalter folgt |
| B2 Freihand Undo/dirty | `8b752c8` | `freehand_ignores_pad_and_adds_sketch_on_board_and_library` (Undo/Redo + dirty) | Test grün |
| B4 Kundenpaste bei Skizze | `8b752c8` | gleicher Test (Take Existing + Skizze) | Gegenprobe: ohne Fix rot, mit Fix grün |
| B5 nur nächstes Pad ausblenden | `8b752c8` | `freehand_hides_only_nearest_of_close_pads` | Gegenprobe: altes Verhalten rot |
| B3 (Teil) abgerundete Quadrate | `e0994aa` | `rotated_pad_keeps_its_shape` erweitert (BGA-Quadrat, gedrehtes Pad) | rigidflex vs. PCB-I: TOP > 10 % Abweichung 1091 → 25, BOT 28 → 0; CWB3 Öffnung für Öffnung unverändert |

**B1 Lösung:** Show-Schalter gleichen sich nur noch bei Nutzer-Umschaltung in der Lagenliste (einzelne Lage, Gruppe, TOP/BOT-Schalter) ab,
nicht beim Neuladen der Lagenliste. `switchSide` setzt die neue Seite vor dem Neuladen.

**B3 Ursache des größten Teils (belegt):** BGA-Kundenpaste ist ein abgerundetes Quadrat 0,30 mm (r ≈ 0,07, 20 Punkte, Füllgrad 94,9 %).
`shape_true_opening` hielt alles unter 95 % für Sonderformen und versetzte nur die Kontur → die Package-Group-Regel (BGA rund) griff
auf der Platine nicht, im Editor schon (Editor und Platine rechneten verschieden). Erkennung jetzt über gerade Kanten an allen vier Seiten.
Ein erster Versuch (Kreis-Erkennung) wurde verworfen: half den BGAs nicht und machte aus 4 großen runden Pads je einen Kreis statt Feldern.

**B3 Rest (nicht behoben, braucht PCB-I-Einstellungen des Referenz-Exports):**
- 145 TOP- / 61 BOT-Öffnungen der Referenz liegen dort, wo der Datensatz **keine Kundenpaste** hat; PCB-I erzeugt sie aus dem Kupfer.
  Mit „Add missing paste apertures“ (beide Seiten) findet StencilCraft TOP 2234/2246 und BOT 149/170 wieder.
  Offen: ob das bei uns automatisch passieren soll (heute nur Angebot, wenn eine Seite gar keine Paste hat).
- Große Pads: wir teilen in 0,75-mm-Felder (Package Group „Array“), PCB-I öffnet BOT-Pads 1,95 / 4,75 mm ganz; an 4 runden
  3-mm-Pads (TOP) hat PCB-I gar keine Paste. Hängt an der Regel/den Feldgrößen, die beim Referenz-Export eingestellt waren.
- Keiner der vier Regelbäume in `example/` erzeugt die Referenz (sie gehören zur CWB3-Kundenbibliothek).

## 8. Pin-Nummern Platine ≠ Editor (Übergabe-Kandidat 1) – behoben `9b6f486`

- **Ursache (belegt):** `odb.rs` `parse_eda` nahm den Pin-**Namen** als Nummer der Vorlage; Toeprints (`TOP <Index>`),
  `import.rs:381` (`p.pins.get(n - 1)`) und PCB-I-Pinregeln (`PinIndex`) zählen nach **Position**. CWB3 hat doppelte/springende
  Namen: TPSM365R6 fünfmal „4“ und „5“, VISHAY zweimal „1“, Analog_MSE16 1, 3, 5 …, CAPAE 1, 1, 2, 2.
- **Folge:** Pin-Anpassungen landeten auf falschen Pads; bei doppelten Namen teilten sich mehrere Pads eine Anpassung.
- **Fix:** Vorlagen-Pin = Position. Test `eda_and_components` erweitert (Namen 1, 4, 4, EP → 1, 2, 3, 4).
- **Nachweis** (Öffnung → Package-Rahmen → Vorlagen-Pad an der Stelle, temporäres Prüfprogramm, wieder gelöscht):
  CWB3 falsch 126 → 1, LK998487 0, rigidflex 5 von 1837 (vollständige Bauteile).
- **Rest (offen, klein):** CWB3 1 Öffnung (BBM), rigidflex 5 (K0201_HD, MCIUHF2_HD) – Ursache nicht gefunden;
  „Toeprint innerhalb der Öffnung bevorzugen“ geprüft und verworfen (keine Änderung).
- **Hinweis:** Editor zeigt jetzt Positionen 1…n; die Pin-Beschriftung auf der Platine zeigt weiter die ODB-Namen.
  Gespeicherte Pin-Anpassungen betroffener Packages (unregelmäßige Namen) beziehen sich auf die alte, falsche Nummer.
