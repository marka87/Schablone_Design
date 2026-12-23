# SMT StencilCraft

## Zweck
Desktop-Anwendung zum Erzeugen und Prüfen von SMT-Lötpastenschablonen. Die native Anwendung liegt in `stencilcraft-desktop/` (Tauri/Rust); UI-Quellen liegen in `static/` und `templates/` und werden beim Bauen nach `stencilcraft-desktop/ui/` kopiert.

## Kernregel: non-destruktiv
Alle Regeln, Berechnungen und manuellen Änderungen gelten nur für den Schablonen-Arbeitslayer (`self.apertures` bzw. TOP/BOT-Zwischenspeicher). Original-Kundenlagen (`self.original_apertures`) bleiben unverändert. Exporte gehören nach `Export/` oder in den vom Nutzer gewählten Exportordner.

## Arbeitsstil
Bei jeder Aufgabe den Skill `ponytail` verwenden (Stufe full): kleinste Änderung, die die Aufgabe ganz löst.

## Bauen und Starten
- Desktop bauen: `build_desktop.bat` im Projektstamm.
- Desktop starten: `start_desktop.bat`.
- UI-Quellen ausschließlich in `static/` und `templates/` ändern; `build_desktop.bat` synchronisiert sie in `stencilcraft-desktop/ui/`.

## Tests
- Engine-Tests: im Ordner `stencilcraft-desktop/src-tauri/` `cargo test -p stencil_core`.
- UI-Syntax prüfen: im Projektstamm `node --check static/app.js`.
