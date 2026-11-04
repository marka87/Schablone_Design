//! SMT Stencil Design & Verification Engine (native Rust-Portierung der Web-Engine `stencil_engine.py`).
//!
//! Arbeitsweise strikt non-destruktiv: `original_apertures` bleibt unverändert (Kundenlage),
//! alle Modifikationen landen als `custom_slices` auf den Arbeits-Aperturen (Zwischenspeicher).

pub mod analysis;
pub mod copper_paste;
pub mod dfm;
pub mod edit;
pub mod export;
pub mod geometry;
pub mod gerber;
pub mod import;
pub mod ipc_profiles;
pub mod odb;
pub mod packages;
pub mod pcbi;
pub mod project;
pub mod report;
pub mod rules;
pub mod rulesets;
pub mod tombstone;
pub mod types;
pub mod zone_plan;

use geometry::circle_pts;
use rules::{elongated_narrow_width, generate_rule_aperture_geometry, resolve_pin_rule, shape_true_opening, take_existing_rounded, frame_to_pkg, PadCtx};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use types::*;

pub struct StencilEngine {
    pub base_thickness: f64,
    pub ipc_min_ar: f64,
    pub ipc_min_aspect: f64,
    pub ipc_mode: String,
    /// Aktive IPC-Klasse (1–3), 0 = Nano/benutzerdefiniert
    pub ipc_class: u8,
    /// Klassenprofile (je Kunde anpassbar, in der Kundenbibliothek gespeichert)
    pub ipc_profiles: BTreeMap<u8, ipc_profiles::IpcProfile>,
    /// Warnband unterhalb der IPC-Grenzwerte (Anteil, z. B. 0.10)
    pub ipc_warn_margin: f64,
    /// 5-Ball-Regel: Mindestanzahl Körner über die kleinste Öffnungsbreite
    pub balls_rect: f64,
    pub balls_round: f64,
    pub squeegee_dir: String,
    pub squeegee_clearance: f64,
    pub transverse_clearance: f64,

    pub current_side: String,
    pub dataset_name: String,
    pub original_apertures: Vec<ApertureItem>,
    pub apertures: Vec<ApertureItem>,
    pub pads: Vec<PadBox>,
    /// Kupferpads der Außenlage der aktiven Seite (ODB++)
    pub copper_pads: Vec<PadBox>,
    /// Große Kupferflächen und Leiterbahnen [x1, y1, x2, y2, Breite] der Außenlage (Grabstein-Prüfung)
    pub copper_pours: Vec<Vec<Pt>>,
    pub copper_traces: Vec<[f64; 5]>,
    pub tombstone: tombstone::TombstoneConfig,
    pub components: Vec<ComponentItem>,
    pub packages: BTreeMap<String, PackageTemplate>,
    pub package_aliases: BTreeMap<String, String>,
    /// `<Settings>`-Block der zuletzt importierten PCB-I-Kundenbibliothek
    pub pcbi_settings_xml: Option<String>,
    pub current_customer: String,
    pub zones: Vec<StencilZone>,
    pub profile_paths: Vec<[Pt; 2]>,
    pub fiducials: Vec<(f64, f64, f64)>,
    pub layers: Vec<BoardLayer>,
    pub bounds: [f64; 4],

    pub paste_type: String,
    pub min_bridge_width: f64,
    pub bridge_violations: Vec<BridgeViolation>,
    /// ODB++ Toeprints (RefDes, [(Pin, x, y)]) der aktiven Seite für die Pin-Zuordnung
    pub odb_toeprints: Vec<(String, Vec<(i64, f64, f64)>)>,
    /// Bohrungen (x, y, Durchmesser) aus den Bohrlagen
    pub drills: Vec<(f64, f64, f64)>,

    /// Quelle des geladenen Datensatzes (für Projektdateien)
    pub source_paths: Vec<String>,
    pub source_side: String,
    /// Pfad der geöffneten Projektdatei
    pub project_path: Option<PathBuf>,
    /// Ungespeicherte Änderungen vorhanden
    pub dirty: bool,
    pub history: project::History,
    /// Arbeitsstand der nicht aktiven Seite(n)
    pub sides: BTreeMap<String, SideData>,
    /// Gruppenregeln (SMD / THT / Other / Fiducial / Library) – Ziel von "Inherit"
    pub group_rules: BTreeMap<String, PackageRule>,
    /// Bauteilregeln je RefDes (höchste Priorität)
    pub component_rules: BTreeMap<String, PackageRule>,
    /// Bearbeitungsstand je Package im Job: "auto" (automatisch erzeugt) oder "done" (bearbeitet)
    pub package_review: BTreeMap<String, String>,

    pub data_root: PathBuf,
}

pub const NO_DATASET: &str = "No dataset loaded";

/// Seitenspezifischer Arbeitsstand (für die jeweils nicht aktive Seite TOP/BOT).
#[derive(Debug, Clone, Default)]
pub struct SideData {
    pub apertures: Vec<ApertureItem>,
    pub original_apertures: Vec<ApertureItem>,
    pub zones: Vec<StencilZone>,
    pub pads: Vec<PadBox>,
    pub copper_pads: Vec<PadBox>,
    pub copper_pours: Vec<Vec<Pt>>,
    pub copper_traces: Vec<[f64; 5]>,
    pub odb_toeprints: Vec<(String, Vec<(i64, f64, f64)>)>,
    pub bridge_violations: Vec<BridgeViolation>,
    pub base_thickness: f64,
}

/// Ermittelt das Datenverzeichnis (enthält `Libraries/` und `Export/`).
/// Reihenfolge: Umgebungsvariable `STENCILCRAFT_HOME`, erstes Elternverzeichnis der EXE mit
/// `Libraries/`-Ordner, sonst das EXE-Verzeichnis.
pub fn resolve_data_root() -> PathBuf {
    if let Ok(home) = std::env::var("STENCILCRAFT_HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home);
        }
    }
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    for dir in exe_dir.ancestors().take(8) {
        if dir.join("Libraries").is_dir() {
            return dir.to_path_buf();
        }
    }
    exe_dir
}

/// Kleinste Bohrung, die als THT-Anschluss gilt (kleiner: Via im Pad)
pub const THT_MIN_DRILL: f64 = 0.35;

fn sanitize_file_name(name: &str) -> String {
    name.trim()
        .chars()
        .map(|c| if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c })
        .collect()
}

impl StencilEngine {
    pub fn new(base_thickness: f64, data_root: PathBuf) -> Self {
        let mut e = StencilEngine {
            base_thickness,
            ipc_min_ar: 0.66,
            ipc_min_aspect: 1.50,
            ipc_mode: "class2".into(),
            ipc_class: 2,
            ipc_profiles: ipc_profiles::default_profiles(),
            ipc_warn_margin: 0.10,
            balls_rect: 5.0,
            balls_round: 5.0,
            squeegee_dir: "Y".into(),
            squeegee_clearance: 1.2,
            transverse_clearance: 0.8,
            current_side: "top".into(),
            dataset_name: NO_DATASET.into(),
            original_apertures: Vec::new(),
            apertures: Vec::new(),
            pads: Vec::new(),
            copper_pads: Vec::new(),
            copper_pours: Vec::new(),
            copper_traces: Vec::new(),
            tombstone: tombstone::TombstoneConfig::default(),
            components: Vec::new(),
            packages: BTreeMap::new(),
            package_aliases: BTreeMap::new(),
            pcbi_settings_xml: None,
            current_customer: "Standard".into(),
            zones: Vec::new(),
            profile_paths: Vec::new(),
            fiducials: Vec::new(),
            layers: Vec::new(),
            bounds: [0.0; 4],
            paste_type: "type4".into(),
            min_bridge_width: 0.10,
            bridge_violations: Vec::new(),
            odb_toeprints: Vec::new(),
            drills: Vec::new(),
            source_paths: Vec::new(),
            source_side: "top".into(),
            project_path: None,
            dirty: false,
            history: project::History::default(),
            sides: BTreeMap::new(),
            group_rules: rulesets::default_group_rules(),
            component_rules: BTreeMap::new(),
            package_review: BTreeMap::new(),
            data_root,
        };
        e.init_standard_packages();
        e
    }

    pub fn libraries_dir(&self) -> PathBuf {
        self.data_root.join("Libraries")
    }

    pub fn export_dir(&self) -> PathBuf {
        self.data_root.join("Export")
    }

    // -------------------------------------------------------------
    // TOP / BOT
    // -------------------------------------------------------------
    /// Nimmt den Arbeitsstand der aktiven Seite heraus (Felder bleiben leer zurück).
    pub fn take_side_data(&mut self) -> SideData {
        SideData {
            apertures: std::mem::take(&mut self.apertures),
            original_apertures: std::mem::take(&mut self.original_apertures),
            zones: std::mem::take(&mut self.zones),
            pads: std::mem::take(&mut self.pads),
            copper_pads: std::mem::take(&mut self.copper_pads),
            copper_pours: std::mem::take(&mut self.copper_pours),
            copper_traces: std::mem::take(&mut self.copper_traces),
            odb_toeprints: std::mem::take(&mut self.odb_toeprints),
            bridge_violations: std::mem::take(&mut self.bridge_violations),
            base_thickness: self.base_thickness,
        }
    }

    /// Führt `f` auf der abgelegten anderen Seite aus (falls geladen) und legt sie wieder ab.
    pub fn on_other_side<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> Option<R> {
        let other = if self.current_side == "bot" { "top" } else { "bot" };
        let data = self.sides.remove(other)?;
        let cur = self.take_side_data();
        self.put_side_data(data);
        // Auch bei einem Fehler in `f` beide Seiten zurücklegen, sonst wären TOP/BOT vertauscht
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self)));
        let back = self.take_side_data();
        self.put_side_data(cur);
        self.sides.insert(other.to_string(), back);
        Some(r.unwrap_or_else(|p| std::panic::resume_unwind(p)))
    }

    fn put_side_data(&mut self, d: SideData) {
        self.apertures = d.apertures;
        self.original_apertures = d.original_apertures;
        self.zones = d.zones;
        self.pads = d.pads;
        self.copper_pads = d.copper_pads;
        self.copper_pours = d.copper_pours;
        self.copper_traces = d.copper_traces;
        self.odb_toeprints = d.odb_toeprints;
        self.bridge_violations = d.bridge_violations;
        if d.base_thickness > 0.0 {
            self.base_thickness = d.base_thickness;
        }
    }

    /// Wechselt die aktive Seite ("top" / "bot"). Liefert false, wenn bereits aktiv.
    pub fn switch_side(&mut self, side: &str) -> bool {
        let side = if side.starts_with('b') { "bot" } else { "top" };
        if self.current_side == side {
            return false;
        }
        let current = self.take_side_data();
        let old = std::mem::replace(&mut self.current_side, side.to_string());
        self.sides.insert(old, current);
        let next = self.sides.remove(side).unwrap_or_else(|| SideData { base_thickness: self.base_thickness, ..Default::default() });
        self.put_side_data(next);
        self.apply_side_visibility();
        self.annotate_packages();
        true
    }

    /// Lagen der aktiven Seite einblenden, die der anderen Seite ausblenden.
    pub fn apply_side_visibility(&mut self) {
        let side = self.current_side.clone();
        for l in self.layers.iter_mut() {
            let s = l.side.to_lowercase();
            if s != "top" && s != "bot" {
                continue;
            }
            let own = s == side;
            match l.layer_type.as_str() {
                "paste" | "mask" | "copper" | "component" => l.visible = own && !l.name.to_lowercase().contains("copy"),
                "paste_orig" | "silk" | "other" if !own => l.visible = false,
                _ => {}
            }
        }
    }

    /// Seiten mit Pastendaten (aktive + gespeicherte).
    pub fn sides_json(&self) -> Value {
        let mut list = Vec::new();
        for s in ["top", "bot"] {
            let (n, loaded, available) = if s == self.current_side {
                (self.apertures.len(), !self.apertures.is_empty(), true)
            } else {
                self.sides.get(s).map_or((0, false, false), |d| (d.apertures.len(), !d.apertures.is_empty(), true))
            };
            // available: Seite hat Daten (Bauteile/Kupfer), auch wenn die Kundenpaste fehlt
            list.push(json!({"side": s, "apertures": n, "loaded": loaded, "available": available, "active": s == self.current_side}));
        }
        json!({"active": self.current_side, "sides": list})
    }

    pub fn set_paste_type(&mut self, ptype: &str) -> String {
        let clean = ptype.trim().to_lowercase();
        self.paste_type = if clean.contains('3') {
            "type3"
        } else if clean.contains('5') {
            "type5"
        } else {
            "type4"
        }
        .into();
        self.paste_type.clone()
    }

    pub fn set_min_bridge_width(&mut self, width: f64) -> f64 {
        self.min_bridge_width = width.max(0.04);
        self.min_bridge_width
    }

    pub fn set_ipc_mode(&mut self, mode: &str, custom_ar: f64, custom_aspect: f64) {
        // Klassenprofile ("class1".."class3"); "standard" entspricht Klasse 2
        let class = match mode {
            "standard" | "class2" => Some(2),
            "class1" => Some(1),
            "class3" => Some(3),
            _ => None,
        };
        if let Some(c) = class {
            self.set_ipc_class(c);
            return;
        }
        self.ipc_class = 0;
        self.ipc_mode = mode.into();
        match mode {
            "standard" => {
                self.ipc_min_ar = 0.66;
                self.ipc_min_aspect = 1.50;
            }
            "nano" => {
                self.ipc_min_ar = 0.55;
                self.ipc_min_aspect = 1.30;
            }
            "custom" => {
                self.ipc_min_ar = custom_ar;
                self.ipc_min_aspect = custom_aspect;
            }
            _ => {}
        }
    }

    // -------------------------------------------------------------
    // Lagen-Manager
    // -------------------------------------------------------------
    pub fn layers_summary(&self) -> Vec<Value> {
        self.layers
            .iter()
            .map(|l| {
                let mut v = l.summary();
                // Schablonenlage wie PCB-I "top_stencil": eigene Lage, Kundenpaste und Zonen bleiben unberührt
                if let Some(s) = l.id.strip_prefix("stencil_mod_") {
                    let (aps, t) = if s == self.current_side {
                        (&self.apertures, self.base_thickness)
                    } else {
                        match self.sides.get(s) {
                            Some(d) => (&d.apertures, d.base_thickness),
                            None => return v,
                        }
                    };
                    let generated = aps.iter().any(|a| a.custom_slices.is_some());
                    let count: usize = if generated { aps.iter().map(|a| a.custom_slices.as_ref().map_or(1, Vec::len)).sum() } else { 0 };
                    v["name"] = json!(format!("{s}_stencil"));
                    v["count"] = json!(count);
                    v["info"] = json!(if generated { format!("{:.0} µm", t * 1000.0) } else { "not generated yet".into() });
                }
                v
            })
            .collect()
    }

    pub fn layer_mut(&mut self, id: &str) -> Option<&mut BoardLayer> {
        self.layers.iter_mut().find(|l| l.id == id)
    }

    /// Fügt eine Lage hinzu oder ersetzt eine gleichnamige (wie Python-Dict-Zuweisung).
    pub fn upsert_layer(&mut self, layer: BoardLayer) {
        if let Some(existing) = self.layers.iter_mut().find(|l| l.id == layer.id) {
            *existing = layer;
        } else {
            self.layers.push(layer);
        }
    }

    pub fn update_layer_settings(&mut self, id: &str, visible: Option<bool>, color: Option<String>, opacity: Option<f64>, layer_type: Option<String>) {
        if let Some(l) = self.layer_mut(id) {
            if let Some(v) = visible {
                l.visible = v;
            }
            if let Some(c) = color.filter(|c| !c.is_empty()) {
                l.color = c;
            }
            if let Some(o) = opacity {
                l.opacity = o.clamp(0.0, 1.0);
            }
            if let Some(t) = layer_type.filter(|t| !t.is_empty()) {
                l.layer_type = t;
            }
        }
    }

    pub fn remove_layer(&mut self, id: &str) {
        self.layers.retain(|l| l.id != id);
    }

    pub fn close_dataset(&mut self) {
        self.apertures.clear();
        self.original_apertures.clear();
        self.zones.clear();
        self.pads.clear();
        self.components.clear();
        self.profile_paths.clear();
        self.fiducials.clear();
        self.layers.clear();
        self.packages.clear();
        self.package_aliases.clear();
        self.bridge_violations.clear();
        self.odb_toeprints.clear();
        self.drills.clear();
        self.copper_pads.clear();
        self.copper_pours.clear();
        self.copper_traces.clear();
        self.source_paths.clear();
        self.project_path = None;
        self.dirty = false;
        self.history.clear();
        self.sides.clear();
        self.component_rules.clear();
        self.package_review.clear();
        self.bounds = [0.0; 4];
        self.dataset_name = NO_DATASET.into();
        self.init_standard_packages();
    }

    /// Findet zu jeder Pasten-Apertur das korrespondierende Kupfer-Pad (max. 0.5 mm Mittenversatz).
    pub fn correlate_apertures_with_pads(&mut self) {
        if self.pads.is_empty() || self.apertures.is_empty() {
            return;
        }
        let pads = &self.pads;
        for ap in self.apertures.iter_mut() {
            let mut best: Option<&PadBox> = None;
            let mut min_dist = 0.5;
            for p in pads {
                let d = (ap.cx - (p.x0 + p.x1) / 2.0).hypot(ap.cy - (p.y0 + p.y1) / 2.0);
                if d < min_dist {
                    min_dist = d;
                    best = Some(p);
                }
            }
            if let Some(p) = best {
                ap.pad_ref = Some(p.clone());
            }
        }
    }

    /// Ordnet jeder Pasten-Apertur das Kupferpad der Außenlage zu (Zentrum innerhalb des Kupferpads).
    pub fn correlate_apertures_with_copper(&mut self, copper: &[PadBox]) {
        use rstar::{primitives::GeomWithData, RTree};
        let tree = RTree::bulk_load(copper.iter().enumerate().map(|(i, p)| GeomWithData::new([(p.x0 + p.x1) / 2.0, (p.y0 + p.y1) / 2.0], i)).collect());
        for ap in self.apertures.iter_mut() {
            // Kupferpad, das den Pastenmittelpunkt enthält und in Größe und Form am besten zur Paste passt –
            // nicht das größte: ein runder Via-Restring neben einem schmalen Pad ist oft größer als das Pad selbst
            let round = ap.shape_type == "circle";
            let score = |p: &PadBox| (p.w - ap.width).abs() + (p.h - ap.height).abs() + if p.round != round { 0.2 } else { 0.0 };
            let hit = tree
                .nearest_neighbor_iter(&[ap.cx, ap.cy])
                .take(8)
                .map(|n| &copper[n.data])
                .filter(|p| ap.cx >= p.x0 - 1e-6 && ap.cx <= p.x1 + 1e-6 && ap.cy >= p.y0 - 1e-6 && ap.cy <= p.y1 + 1e-6)
                // Kupfer gehört zu genau diesem Pad (nicht eine große Massefläche unter mehreren Pastenpads)
                .filter(|p| p.w >= 0.8 * ap.width && p.h >= 0.8 * ap.height && p.w <= 1.6 * ap.width + 0.3 && p.h <= 1.6 * ap.height + 0.3)
                .min_by(|a, b| score(a).total_cmp(&score(b)));
            ap.copper_ref = hit.cloned();
        }
    }

    pub fn get_effective_thickness(&self, cx: f64, cy: f64) -> (f64, Option<&StencilZone>) {
        for z in &self.zones {
            if z.step && z.contains_point(cx, cy) {
                return (z.thickness, Some(z));
            }
        }
        (self.base_thickness, None)
    }

    fn rebuild_bounds_from_apertures(&mut self) {
        if self.apertures.is_empty() {
            return;
        }
        let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        for a in &self.apertures {
            b[0] = b[0].min(a.bbox[0]);
            b[1] = b[1].min(a.bbox[1]);
            b[2] = b[2].max(a.bbox[2]);
            b[3] = b[3].max(a.bbox[3]);
        }
        self.bounds = [b[0] - 5.0, b[1] - 5.0, b[2] + 5.0, b[3] + 5.0];
    }

    // -------------------------------------------------------------
    // Apertur-Werkzeuge (Board View Schnellaktionen)
    // -------------------------------------------------------------
    fn target_ids(&self, target_id: i64, all_identical: bool) -> Vec<usize> {
        if target_id < 0 || target_id as usize >= self.apertures.len() {
            return Vec::new();
        }
        let t = &self.apertures[target_id as usize];
        if all_identical {
            let grp = t.package_group.clone();
            self.apertures.iter().filter(|a| a.package_group == grp).map(|a| a.id).collect()
        } else {
            vec![t.id]
        }
    }

    pub fn apply_thermal_slicing(&mut self, target_id: i64, grid_x: i64, grid_y: i64, web: f64, edge: f64, all_identical: bool) -> usize {
        let (gx, gy) = (grid_x.max(1) as usize, grid_y.max(1) as usize);
        let mut count = 0;
        for id in self.target_ids(target_id, all_identical) {
            let ap = &mut self.apertures[id];
            let total_w = ap.width - 2.0 * edge;
            let total_h = ap.height - 2.0 * edge;
            if total_w <= 0.0 || total_h <= 0.0 {
                continue;
            }
            let sub_w = (total_w - (gx as f64 - 1.0) * web) / gx as f64;
            let sub_h = (total_h - (gy as f64 - 1.0) * web) / gy as f64;
            if sub_w <= 0.0 || sub_h <= 0.0 {
                continue;
            }
            let sx = ap.cx - total_w / 2.0 + sub_w / 2.0;
            let sy = ap.cy - total_h / 2.0 + sub_h / 2.0;
            let mut slices = Vec::with_capacity(gx * gy);
            for ix in 0..gx {
                for iy in 0..gy {
                    slices.push(Slice::rect(
                        r4(sx + ix as f64 * (sub_w + web)),
                        r4(sy + iy as f64 * (sub_h + web)),
                        r4(sub_w),
                        r4(sub_h),
                    ));
                }
            }
            ap.custom_slices = Some(slices);
            // Handarbeit: "Alles generieren" und Regeländerungen überschreiben sie nicht
            ap.is_manually_overridden = true;
            count += 1;
        }
        count
    }

    pub fn apply_reduction(&mut self, target_id: i64, percent: f64, all_identical: bool) -> usize {
        // Verkleinert die aktuelle Öffnung (Haus, Polygon, Stege bleiben erhalten)
        let ids: Vec<i64> = self.target_ids(target_id, all_identical).into_iter().map(|i| i as i64).collect();
        self.reduce_openings(&ids, percent.min(90.0))
    }

    pub fn reset_aperture_modification(&mut self, target_id: i64, all_identical: bool) {
        for id in self.target_ids(target_id, all_identical) {
            let orig = self.original_apertures.get(id).cloned();
            let ap = &mut self.apertures[id];
            // Ergänzte Kupfer-Öffnung: "Original" heißt hier keine Paste
            ap.custom_slices = if ap.from_copper { Some(Vec::new()) } else { None };
            ap.is_manually_overridden = false;
            if let Some(o) = orig {
                ap.width = o.width;
                ap.height = o.height;
                ap.shape_type = o.shape_type;
                ap.points = o.points;
                ap.area = o.area;
                ap.perimeter = o.perimeter;
            }
        }
    }

    pub fn apply_elongated_narrowing(&mut self, target_id: i64, width_red: f64, length_use: f64, corner_r: f64, all_identical: bool) -> usize {
        let ids = self.target_ids(target_id, all_identical);
        let pitches = self.aperture_pitches(&ids);
        let min_bridge = self.min_bridge_width;
        for &id in &ids {
            let pitch = pitches.get(&id).copied();
            let ap = &mut self.apertures[id];
            let (w, h) = (ap.width, ap.height);
            let (nw, nh) = if w <= h {
                (elongated_narrow_width(w, width_red, pitch, min_bridge, 1.0), h * (length_use / 100.0))
            } else {
                (w * (length_use / 100.0), elongated_narrow_width(h, width_red, pitch, min_bridge, 1.0))
            };
            let r = corner_r.min(nw / 3.0).min(nh / 3.0).max(0.0);
            let pts = geometry::rounded_rect_pts(ap.cx, ap.cy, nw, nh, r);
            ap.custom_slices = Some(vec![Slice {
                cx: r4(ap.cx),
                cy: r4(ap.cy),
                w: r4(nw),
                h: r4(nh),
                radius: Some(r4(r)),
                pts: Some(round_pts(&pts)),
                shape: Some("polygon".into()),
                kind: Some("elongated".into()),
                ..Default::default()
            }]);
            ap.is_manually_overridden = true;
        }
        ids.len()
    }

    pub fn override_single_pad(&mut self, ap_id: i64, data: &Map<String, Value>) -> bool {
        if ap_id < 0 || ap_id as usize >= self.apertures.len() {
            return false;
        }
        let ap = &mut self.apertures[ap_id as usize];
        ap.is_manually_overridden = true;
        if let Some(sl) = data.get("slices") {
            if let Ok(slices) = serde_json::from_value::<Vec<Slice>>(sl.clone()) {
                ap.custom_slices = Some(slices);
            }
        } else if let (Some(w), Some(h)) = (data.get("w").and_then(val_f64), data.get("h").and_then(val_f64)) {
            let mut s = Slice::rect(ap.cx, ap.cy, r4(w), r4(h));
            s.shape = Some("rectangle".into());
            s.manual = Some(true);
            ap.custom_slices = Some(vec![s]);
        }
        true
    }

    /// Pitch (Mittenabstand quer zur Padlänge) jeder Apertur innerhalb ihres Bauteils.
    pub fn aperture_pitches(&self, ids: &[usize]) -> std::collections::HashMap<usize, f64> {
        let mut by_comp: std::collections::HashMap<&str, Vec<usize>> = std::collections::HashMap::new();
        for ap in &self.apertures {
            if !ap.component_id.is_empty() {
                by_comp.entry(ap.component_id.as_str()).or_default().push(ap.id);
            }
        }
        let mut out = std::collections::HashMap::new();
        for &id in ids {
            let ap = &self.apertures[id];
            let Some(group) = by_comp.get(ap.component_id.as_str()) else { continue };
            let pads: Vec<(f64, f64, f64, f64)> = group.iter().map(|&j| {
                let a = &self.apertures[j];
                (a.cx, a.cy, a.width, a.height)
            }).collect();
            let me = group.iter().position(|&j| j == id).unwrap_or(0);
            if let Some(p) = neighbor_pitch(&pads, me) {
                out.insert(id, p);
            }
        }
        out
    }

    /// Regelgeometrie einer Apertur gemäß ihrem Package (inkl. Pin-Override) neu berechnen.
    fn regenerate_from_package(&self, ap: &ApertureItem, pkg: &PackageTemplate, pitch: Option<f64>) -> Option<Vec<Slice>> {
        let (base_rule, _) = self.effective_rule(ap);
        let (rule, pw, ph) = match pkg.pad_overrides.get(&ap.pin_number) {
            Some(ov) => {
                let (mut ow, mut oh) = (ov.get("w").and_then(val_f64), ov.get("h").and_then(val_f64));
                // Override-Maße gelten im Package-Rahmen; liegt die Instanz um 90° gedreht auf der
                // Platine (Template-Pad B×H = Board-Pad H×B), werden sie getauscht.
                if let Some(tp) = pkg.pads_relative.iter().find(|p| p.pin == ap.pin_number) {
                    if is_rotated_instance(tp.w, tp.h, ap.width, ap.height) {
                        std::mem::swap(&mut ow, &mut oh);
                    }
                }
                (resolve_pin_rule(&base_rule, ov), ow.unwrap_or(ap.width), oh.unwrap_or(ap.height))
            }
            None => (base_rule, ap.width, ap.height),
        };
        let comp = self.components.iter().find(|c| c.refdes == ap.component_id && !ap.component_id.is_empty());
        // Kupfer nur, wenn die Pin-Anpassung keine eigene Größe vorgibt
        let sized = pkg.pad_overrides.get(&ap.pin_number).is_some_and(|o| o.contains_key("w") || o.contains_key("h"));
        let ctx = PadCtx {
            copper: ap.copper_ref.as_ref().filter(|_| !sized).map(|p| (p.w, p.h, p.round)),
            rel: comp.map(|c| (ap.cx - c.cx, ap.cy - c.cy)),
            rot: comp.map_or(0.0, |c| c.rotation),
            mirror: comp.is_some_and(|c| c.side.eq_ignore_ascii_case("BOT")),
            mask: ap.pad_ref.as_ref().map(|p| (p.w, p.h)),
            round: ap.shape_type == "circle",
            pitch,
            min_bridge: self.min_bridge_width,
            pin_count: pkg.pads_relative.len().max(pkg.pin_count),
            thickness: self.get_effective_thickness(ap.cx, ap.cy).0,
            drill: self.drill_at(ap.cx, ap.cy, ap.width, ap.height),
            ..PadCtx::new(pw, ph, ap.cx, ap.cy, &ap.facing_dir)
        };
        let shaped = if !sized && ap.shape_type == "polygon" { shape_true_opening(&ap.points, &rule) } else { None };
        let r = shaped.or_else(|| generate_rule_aperture_geometry(&ctx, &rule)).or_else(|| take_existing_rounded(&rule, ap.shape_type == "rectangle" && !ap.from_copper, ap.cx, ap.cy, pw, ph));
        // Ergänzte Kupfer-Öffnung ohne erzeugende Regel ("Take Existing"): keine Paste, außer bewusst übernommen (Zugentlastung)
        if r.is_none() && ap.from_copper && !ap.is_manually_overridden { Some(Vec::new()) } else { r }
    }

    pub fn reset_single_pad(&mut self, ap_id: i64) -> bool {
        if ap_id < 0 || ap_id as usize >= self.apertures.len() {
            return false;
        }
        let id = ap_id as usize;
        self.apertures[id].is_manually_overridden = false;
        let target = self.resolve_alias(&self.apertures[id].package_name);
        let pitch = self.aperture_pitches(&[id]).get(&id).copied();
        let slices = match self.packages.get(&target) {
            Some(pkg) => self.regenerate_from_package(&self.apertures[id], pkg, pitch),
            None => None,
        };
        self.apertures[id].custom_slices = slices;
        true
    }

    pub fn apply_pip_aperture(&mut self, ap_id: i64, pip: &Map<String, Value>) -> bool {
        if ap_id < 0 || ap_id as usize >= self.apertures.len() {
            return false;
        }
        let web = (self.min_bridge_width * 2.0).max(0.15);
        let ap = &mut self.apertures[ap_id as usize];
        let (cx, cy) = (ap.cx, ap.cy);
        let shape = pip.get("shape").and_then(|v| v.as_str()).unwrap_or("rectangle");
        let get = |k: &str, d: f64| pip.get(k).and_then(val_f64).unwrap_or(d);

        match shape {
            "donut" => {
                let d_out = get("d_outer", ap.width * 2.0);
                let d_in = get("d_inner", ap.width * 0.8).min(d_out * 0.95);
                // Ringöffnung in 4 Segmente mit Haltestegen: ein geschlossener Ring würde
                // die innere Schablonen-Insel beim Laserschneiden herausfallen lassen.
                ap.custom_slices = Some(donut_segments(cx, cy, d_in, d_out, web));
            }
            "cross" => {
                let core = get("core_size", 1.2);
                let arm_w = get("arm_width", 0.8);
                let arm_l = get("arm_length", 0.6);
                let total = core + 2.0 * arm_l;
                let (hc, ha, th) = (core / 2.0, arm_w / 2.0, core / 2.0 + arm_l);
                let pts = vec![
                    (cx - ha, cy + th), (cx + ha, cy + th), (cx + ha, cy + hc), (cx + th, cy + hc),
                    (cx + th, cy - hc), (cx + ha, cy - hc), (cx + ha, cy - th), (cx - ha, cy - th),
                    (cx - ha, cy - hc), (cx - th, cy - hc), (cx - th, cy + hc), (cx - ha, cy + hc),
                ];
                ap.custom_slices = Some(vec![Slice {
                    cx,
                    cy,
                    w: r4(total),
                    h: r4(total),
                    pts: Some(round_pts(&pts)),
                    shape: Some("polygon".into()),
                    kind: Some("pip_cross".into()),
                    manual: Some(true),
                    ..Default::default()
                }]);
            }
            _ => {
                let w = get("w", ap.width * 1.5);
                let h = get("h", ap.height * 1.5);
                ap.custom_slices = Some(vec![Slice {
                    cx,
                    cy,
                    w: r4(w),
                    h: r4(h),
                    shape: Some("rectangle".into()),
                    kind: Some("pip_rectangle".into()),
                    manual: Some(true),
                    ..Default::default()
                }]);
            }
        }
        ap.is_manually_overridden = true;
        true
    }

    // -------------------------------------------------------------
    // Stufenzonen
    // -------------------------------------------------------------
    fn next_zone_id(&self) -> usize {
        self.zones
            .iter()
            .filter_map(|z| z.id.strip_prefix("zone_").and_then(|n| n.parse::<usize>().ok()))
            .max()
            .unwrap_or(0)
            + 1
    }

    fn auto_zone_name(n: usize, thickness: f64, is_step_down: bool) -> String {
        format!("Zone {} ({} {}µm)", n, if is_step_down { "Step-Down" } else { "Step-Up" }, (thickness * 1000.0).round() as i64)
    }

    pub fn add_zone(&mut self, x0: f64, y0: f64, x1: f64, y1: f64, thickness: f64, name: &str) -> StencilZone {
        self.add_zone_ext(x0, y0, x1, y1, thickness, name, true)
    }

    /// Zone anlegen; `step = false` → reine Regelzone ohne Dickenänderung.
    #[allow(clippy::too_many_arguments)]
    pub fn add_zone_ext(&mut self, x0: f64, y0: f64, x1: f64, y1: f64, thickness: f64, name: &str, step: bool) -> StencilZone {
        let n = self.next_zone_id();
        let thickness = if step { thickness } else { self.base_thickness };
        let is_step_down = thickness < self.base_thickness;
        let name = if !name.trim().is_empty() {
            name.to_string()
        } else if step {
            Self::auto_zone_name(n, thickness, is_step_down)
        } else {
            format!("Rule Zone {n}")
        };
        let z = StencilZone {
            id: format!("zone_{n}"),
            name,
            x0: x0.min(x1),
            y0: y0.min(y1),
            x1: x0.max(x1),
            y1: y0.max(y1),
            thickness,
            is_step_down,
            step,
            rule: None,
        };
        self.zones.push(z.clone());
        z
    }

    pub fn update_zone(&mut self, id: &str, thickness: f64, name: Option<String>) {
        let base = self.base_thickness;
        if let Some(z) = self.zones.iter_mut().find(|z| z.id == id) {
            let n: usize = z.id.trim_start_matches("zone_").parse().unwrap_or(0);
            // Automatisch vergebene Namen mitführen, damit "Step-Down/Up" und Dicke stimmen
            let was_auto = z.name == Self::auto_zone_name(n, z.thickness, z.is_step_down);
            z.thickness = thickness;
            z.is_step_down = thickness < base;
            if let Some(name) = name.filter(|n| !n.is_empty()) {
                z.name = name;
            } else if was_auto {
                z.name = Self::auto_zone_name(n, thickness, z.is_step_down);
            }
        }
    }

    pub fn delete_zone(&mut self, id: &str) {
        self.zones.retain(|z| z.id != id);
    }

    // -------------------------------------------------------------
    // Package-Regeln (Stencil Generator)
    // -------------------------------------------------------------
    pub fn resolve_alias(&self, name: &str) -> String {
        self.package_aliases.get(name).cloned().unwrap_or_else(|| name.to_string())
    }

    pub fn apply_package_rule(&mut self, pkg_name: &str, rule: &Map<String, Value>) -> usize {
        let target = self.resolve_alias(pkg_name);
        self.packages
            .entry(target.clone())
            .or_insert_with(|| PackageTemplate::new(&target, 2, 1.0, 1.0, 1.0))
            .rule
            .apply_map(rule);
        self.regenerate_package_both(&target, None)
    }

    /// Package-Regeln gelten für TOP und BOT: beide Seiten gleich erzeugen.
    fn regenerate_package_both(&mut self, target: &str, only_pin: Option<i64>) -> usize {
        let other = self.on_other_side(|e| e.regenerate_package_apertures(target, only_pin)).unwrap_or(0);
        self.regenerate_package_apertures(target, only_pin) + other
    }

    /// Berechnet alle (nicht manuell übersteuerten) Aperturen eines Packages neu.
    /// `only_pin` beschränkt die Neuberechnung auf einen Pin (inklusive manueller Pads, wie im Original).
    fn regenerate_package_apertures(&mut self, target: &str, only_pin: Option<i64>) -> usize {
        let Some(pkg) = self.packages.get(target) else { return 0 };
        let aliases = &self.package_aliases;
        let ids: Vec<usize> = self
            .apertures
            .iter()
            .filter(|ap| aliases.get(&ap.package_name).map(String::as_str).unwrap_or(&ap.package_name) == target)
            .filter(|ap| match only_pin {
                Some(pin) => ap.pin_number == pin,
                None => !ap.is_manually_overridden,
            })
            .map(|ap| ap.id)
            .collect();
        let pitches = self.aperture_pitches(&ids);
        let mut updates = Vec::with_capacity(ids.len());
        for &id in &ids {
            updates.push((id, self.regenerate_from_package(&self.apertures[id], pkg, pitches.get(&id).copied())));
        }
        let n = updates.len();
        for (id, slices) in updates {
            self.apertures[id].custom_slices = slices;
        }
        self.clip_overlapping_pads(&ids);
        self.apply_freehand(&ids);
        n
    }

    /// Freihand der Packages auf die Platine: ausgeblendete Pads ohne Paste, Skizzen an das passende Pad jeder Instanz.
    pub(crate) fn apply_freehand(&mut self, ids: &[usize]) {
        use std::collections::HashMap;
        let mut by_comp: HashMap<String, (String, Vec<usize>)> = HashMap::new();
        for &id in ids {
            let a = &self.apertures[id];
            let pkg = self.resolve_alias(&a.package_name);
            if a.component_id.is_empty() || !self.packages.get(&pkg).is_some_and(|p| !p.ignored_pads.is_empty() || !p.freehand.is_empty()) {
                continue;
            }
            by_comp.entry(a.component_id.clone()).or_insert_with(|| (pkg, Vec::new())).1.push(id);
        }
        let mut tpl_cache: HashMap<String, Vec<(f64, f64, i64, String)>> = HashMap::new();
        let mut set: Vec<(usize, Vec<Slice>)> = Vec::new();
        let mut add: Vec<(usize, Slice)> = Vec::new();
        for (refdes, (pkg_name, mine)) in &by_comp {
            let Some(c) = self.components.iter().find(|c| &c.refdes == refdes) else { continue };
            let pkg = &self.packages[pkg_name];
            let mirror = c.side.eq_ignore_ascii_case("BOT");
            let tpl_full = tpl_cache.entry(pkg_name.clone()).or_insert_with(|| self.template_pins(pkg_name)).clone();
            let tpl: Vec<(f64, f64)> = tpl_full.iter().map(|p| (p.0, p.1)).collect();
            let off = offset_between(&tpl, &self.instance_pads(c, mirror));
            // alle Öffnungen der Instanz mit Kupfermitte im Vorlagen-Rahmen
            let inst: Vec<(usize, (f64, f64))> = self
                .apertures
                .iter()
                .filter(|a| &a.component_id == refdes)
                .map(|a| {
                    let (x, y) = a.copper_ref.as_ref().map_or((a.cx, a.cy), |k| ((k.x0 + k.x1) / 2.0, (k.y0 + k.y1) / 2.0));
                    let q = frame_to_pkg((x - c.cx, y - c.cy), c.rotation, mirror);
                    (a.id, (q.0 - off.0, q.1 - off.1))
                })
                .collect();
            let qs: Vec<(f64, f64, f64, f64)> = inst.iter().map(|&(_, q)| (q.0, q.1, 0.0, 0.0)).collect();
            // je ausgeblendetem Pad nur das nächste der Instanz (0,15 mm fängt Rundung der Kupfermitte; Fingerpads liegen enger)
            for &p in &pkg.ignored_pads {
                let Some(k) = nearest_pad(&qs, p).filter(|&k| (qs[k].0 - p.0).hypot(qs[k].1 - p.1) <= 0.15) else { continue };
                let id = inst[k].0;
                if mine.contains(&id) && !self.apertures[id].is_manually_overridden {
                    set.push((id, Vec::new()));
                }
            }
            let tpl_boxes: Vec<(f64, f64, f64, f64)> = tpl.iter().map(|&(x, y)| (x, y, 0.0, 0.0)).collect();
            for s in &pkg.freehand {
                let Some(t) = nearest_pad(&tpl_boxes, geometry::centroid(s)) else { continue };
                let Some(k) = nearest_pad(&qs, tpl[t]) else { continue };
                let id = inst[k].0;
                if !mine.contains(&id) || self.apertures[id].is_manually_overridden {
                    continue; // nicht neu berechnet: Skizze ist dort schon vorhanden
                }
                let to_board = |p: &Pt| {
                    let b = rules::pkg_to_frame((p.0 + off.0, p.1 + off.1), c.rotation, mirror);
                    (c.cx + b.0, c.cy + b.1)
                };
                for g in self.freehand_geometry(pkg, s, Some(tpl_full[t].2), &tpl_full[t].3) {
                    let pkg_pts = g.pts.clone().unwrap_or_else(|| vec![(g.cx - g.w / 2.0, g.cy - g.h / 2.0), (g.cx + g.w / 2.0, g.cy - g.h / 2.0), (g.cx + g.w / 2.0, g.cy + g.h / 2.0), (g.cx - g.w / 2.0, g.cy + g.h / 2.0)]);
                    let pts: Vec<Pt> = pkg_pts.iter().map(to_board).collect();
                    add.push((id, freehand_slice(&pts, Some(self.apertures[id].pin_number))));
                }
            }
        }
        for (id, s) in set {
            self.apertures[id].custom_slices = Some(s);
        }
        for (id, s) in add {
            // Pad ohne Regelgeometrie (None = Kundenpaste): Kundenform behalten, Skizze dazu
            let base = edit::effective_slices(&self.apertures[id]);
            self.apertures[id].custom_slices.get_or_insert(base).push(s);
        }
    }

    /// Paste von Pads, die teilweise auf einem größeren Pad desselben Bauteils liegen, außerhalb davon abschneiden.
    pub(crate) fn clip_overlapping_pads(&mut self, ids: &[usize]) {
        let mut by_comp: std::collections::HashMap<&str, Vec<(f64, f64, f64, f64)>> = std::collections::HashMap::new();
        for a in self.apertures.iter().filter(|a| !a.component_id.is_empty()) {
            by_comp.entry(a.component_id.as_str()).or_default().push((a.cx, a.cy, a.width, a.height));
        }
        let mut updates = Vec::new();
        for &id in ids {
            let ap = &self.apertures[id];
            let (Some(sl), Some(others)) = (ap.custom_slices.as_ref(), by_comp.get(ap.component_id.as_str())) else { continue };
            if ap.is_manually_overridden {
                continue;
            }
            let mut s = sl.clone();
            rules::clip_to_bigger_pads(&mut s, (ap.cx, ap.cy, ap.width, ap.height), others, self.min_bridge_width);
            updates.push((id, s));
        }
        for (id, s) in updates {
            self.apertures[id].custom_slices = Some(s);
        }
    }

    pub fn override_package_pin(&mut self, pkg_name: &str, pin: i64, data: Map<String, Value>) -> bool {
        let target = self.resolve_alias(pkg_name);
        let Some(pkg) = self.packages.get_mut(&target) else { return false };
        pkg.pad_overrides.insert(pin, data);
        self.regenerate_package_both(&target, Some(pin));
        true
    }

    /// Übersteuerung für alle Pins eines Packages. Breite/Höhe werden nur auf Pins übertragen, deren
    /// Kupfergröße dem Referenzpin `match_pin` entspricht (gleichartige Pads); ohne Referenz auf alle.
    pub fn override_package_pins_bulk(&mut self, pkg_name: &str, data: &Map<String, Value>, w: Option<f64>, h: Option<f64>, match_pin: Option<i64>, only: Option<&[i64]>) -> usize {
        let target = self.resolve_alias(pkg_name);
        let Some(pkg) = self.packages.get_mut(&target) else { return 0 };
        let reference = match_pin.and_then(|mp| pkg.pads_relative.iter().find(|p| p.pin == mp)).map(|p| (p.w, p.h));
        // Nur die übergebenen Pins (Mausauswahl / gleiche Pads), sonst alle
        let pins: Vec<(i64, f64, f64)> = pkg.pads_relative.iter().filter(|p| only.map_or(true, |o| o.contains(&p.pin))).map(|p| (p.pin, p.w, p.h)).collect();
        let mut clean = data.clone();
        clean.remove("w");
        clean.remove("h");
        for (pin, pw, ph) in &pins {
            let entry = pkg.pad_overrides.entry(*pin).or_default();
            for (k, v) in &clean {
                entry.insert(k.clone(), v.clone());
            }
            let same = reference.map_or(true, |(rw, rh)| (rw - pw).abs() < 0.01 && (rh - ph).abs() < 0.01);
            if same {
                if let Some(w) = w {
                    entry.insert("w".into(), json!(w));
                }
                if let Some(h) = h {
                    entry.insert("h".into(), json!(h));
                }
            }
        }
        self.regenerate_package_both(&target, None);
        pins.len()
    }

    /// Pin-Anpassungen für die angegebenen Pins entfernen.
    pub fn reset_package_pins(&mut self, pkg_name: &str, pins: &[i64]) -> usize {
        let target = self.resolve_alias(pkg_name);
        let Some(pkg) = self.packages.get_mut(&target) else { return 0 };
        let n = pins.iter().filter(|p| pkg.pad_overrides.remove(p).is_some()).count();
        self.regenerate_package_both(&target, None);
        n
    }

    pub fn reset_package_pins_all(&mut self, pkg_name: &str) -> bool {
        let target = self.resolve_alias(pkg_name);
        let Some(pkg) = self.packages.get_mut(&target) else { return false };
        pkg.pad_overrides.clear();
        self.regenerate_package_both(&target, None);
        true
    }

    pub fn reset_package_pin(&mut self, pkg_name: &str, pin: i64) -> bool {
        let target = self.resolve_alias(pkg_name);
        let Some(pkg) = self.packages.get_mut(&target) else { return false };
        pkg.pad_overrides.remove(&pin);
        self.regenerate_package_both(&target, Some(pin));
        true
    }

    pub fn rename_package(&mut self, old: &str, new: &str) -> bool {
        let new = new.trim();
        if new.is_empty() || old == new {
            return false;
        }
        let real_old = self.resolve_alias(old);
        if let Some(mut pkg) = self.packages.remove(&real_old) {
            pkg.name = new.to_string();
            // Vorhandenes Package gleichen Namens (z. B. aus der Bibliothek) behalten, nur zuordnen
            self.packages.entry(new.to_string()).or_insert(pkg);
        }
        self.package_aliases.insert(old.to_string(), new.to_string());
        self.package_aliases.insert(real_old.clone(), new.to_string());
        // Aliase, die auf den alten Namen zeigten, umlenken (sonst Zyklen/Leichen)
        for v in self.package_aliases.values_mut() {
            if *v == real_old {
                *v = new.to_string();
            }
        }
        self.package_aliases.remove(new);
        for ap in self.apertures.iter_mut() {
            if ap.package_name == old || ap.package_name == real_old {
                ap.package_name = new.to_string();
            }
        }
        for c in self.components.iter_mut() {
            if c.package == old || c.package == real_old {
                c.package = new.to_string();
            }
        }
        true
    }

    /// Platinenumgebung der ersten Instanz eines Packages (aktive Seite) im Package-Rahmen:
    /// Kupfer und Schablonenöffnungen der Nachbarn im Umkreis `radius` (mm) – für die Vorschau wie PCB-I.
    pub fn package_context(&self, pkg_name: &str, radius: f64, refdes: Option<&str>) -> Value {
        let target = self.resolve_alias(pkg_name);
        let side = &self.current_side;
        let picked = match refdes {
            Some(r) => self.components.iter().find(|c| c.side.eq_ignore_ascii_case(side) && c.refdes == r),
            None => self.first_instance(&target, side),
        };
        let Some(c) = picked else {
            return json!({"refdes": null, "items": []});
        };
        let mirror = c.side.eq_ignore_ascii_case("BOT");
        // Ursprung der Vorlage kann vom Bauteilursprung abweichen (z. B. Ein-Pad-Packages): Umgebung mitverschieben
        let (ox, oy) = self.instance_offset(&target, c, mirror);
        let tf = |x: f64, y: f64| {
            let p = frame_to_pkg((x - c.cx, y - c.cy), c.rotation, mirror);
            [r4(p.0 - ox), r4(p.1 - oy)]
        };
        let rect = |cx: f64, cy: f64, w: f64, h: f64| vec![(cx - w / 2.0, cy - h / 2.0), (cx + w / 2.0, cy - h / 2.0), (cx + w / 2.0, cy + h / 2.0), (cx - w / 2.0, cy + h / 2.0)];
        let mut items = Vec::new();
        for a in &self.apertures {
            if (a.cx - c.cx).hypot(a.cy - c.cy) > radius + a.width.max(a.height) {
                continue;
            }
            let own = a.component_id == c.refdes;
            let copper = a.copper_ref.as_ref().map(|k| {
                let pts = if k.round { circle_pts((k.x0 + k.x1) / 2.0, (k.y0 + k.y1) / 2.0, (k.x1 - k.x0) / 2.0, 24) } else { vec![(k.x0, k.y0), (k.x1, k.y0), (k.x1, k.y1), (k.x0, k.y1)] };
                pts.iter().map(|p| tf(p.0, p.1)).collect::<Vec<_>>()
            });
            // Kundenpaste (Original der Öffnung); aus Kupfer ergänzte Öffnungen haben keine
            let orig: Vec<[f64; 2]> = if a.shape_type == "circle" {
                circle_pts(a.cx, a.cy, a.width / 2.0, 24).iter().map(|p| tf(p.0, p.1)).collect()
            } else if a.points.len() >= 3 {
                a.points.iter().map(|p| tf(p.0, p.1)).collect()
            } else {
                rect(a.cx, a.cy, a.width, a.height).iter().map(|p| tf(p.0, p.1)).collect()
            };
            let stencil: Vec<Vec<[f64; 2]>> = match &a.custom_slices {
                Some(v) => v.iter().map(|s| s.pts.clone().unwrap_or_else(|| rect(s.cx, s.cy, s.w, s.h)).iter().map(|p| tf(p.0, p.1)).collect()).collect(),
                None => vec![orig.clone()],
            };
            let customer = (!a.from_copper).then_some(orig);
            items.push(json!({"own": own, "copper": copper, "stencil": stencil, "customer": customer}));
        }
        json!({"refdes": c.refdes, "rot": c.rotation, "mirror": mirror, "offset": [r3(ox), r3(oy)], "items": items})
    }

    /// Instanz, aus der die Vorschau Maske, Bohrung und Kupfer nimmt: Bauteil der ersten Öffnung des Packages
    /// (wie annotate_packages), sonst das erste Bauteil des Packages auf dieser Seite.
    fn first_instance(&self, pkg: &str, side: &str) -> Option<&ComponentItem> {
        let on_side = |c: &&ComponentItem| c.side.eq_ignore_ascii_case(side);
        self.apertures
            .iter()
            .find(|a| !a.component_id.is_empty() && self.resolve_alias(&a.package_name) == pkg)
            .and_then(|a| self.components.iter().filter(on_side).find(|c| c.refdes == a.component_id))
            .or_else(|| self.components.iter().filter(on_side).find(|c| self.resolve_alias(&c.package) == pkg))
    }

    /// Kupferpad-Mitten einer Instanz im Package-Rahmen (ohne Versatzkorrektur).
    fn instance_pads(&self, c: &ComponentItem, mirror: bool) -> Vec<(f64, f64)> {
        self.apertures
            .iter()
            .filter(|a| a.component_id == c.refdes)
            .map(|a| {
                let (x, y) = a.copper_ref.as_ref().map_or((a.cx, a.cy), |k| ((k.x0 + k.x1) / 2.0, (k.y0 + k.y1) / 2.0));
                frame_to_pkg((x - c.cx, y - c.cy), c.rotation, mirror)
            })
            .collect()
    }

    /// Pads, wie der Editor sie zeichnet (Vorschau, Kupfermitten).
    fn template_pads(&self, pkg: &str) -> Vec<(f64, f64)> {
        self.template_pins(pkg).into_iter().map(|p| (p.0, p.1)).collect()
    }

    /// Vorschau-Pads mit Pin und Richtung: (cx, cy, pin, facing).
    fn template_pins(&self, pkg: &str) -> Vec<(f64, f64, i64, String)> {
        let v = self.get_package_preview_data(pkg);
        v["pads"]
            .as_array()
            .map(|a| a.iter().filter_map(|p| Some((p["cx"].as_f64()?, p["cy"].as_f64()?, p["pin"].as_i64().unwrap_or(0), p["facing"].as_str().unwrap_or("center").to_string()))).collect())
            .unwrap_or_default()
    }

    /// Öffnungen einer Skizze im Package-Rahmen nach der Regel des Pins, an dem sie hängt:
    /// Rechteck wie ein Pad (Eckenradius, Undersize, Teilung …), Vieleck mit Undersize (nur konvex) und Eckenradius.
    /// Liefert die Regel nichts (z. B. Ignore), bleibt die Skizze wie gezeichnet.
    pub(crate) fn freehand_geometry(&self, pkg: &PackageTemplate, s: &[Pt], pin: Option<i64>, facing: &str) -> Vec<Slice> {
        let (base, _) = self.package_effective_rule(pkg);
        let rule = match pin.and_then(|p| pkg.pad_overrides.get(&p)) {
            Some(ov) => resolve_pin_rule(&base, ov),
            None => base,
        };
        let (x0, y0, x1, y1) = geometry::bounds(s);
        let on = |v: f64, a: f64, b: f64| (v - a).abs() < 1e-6 || (v - b).abs() < 1e-6;
        let is_rect = s.len() == 4 && s.iter().all(|p| on(p.0, x0, x1) && on(p.1, y0, y1));
        let tag = |mut g: Vec<Slice>| {
            for x in g.iter_mut() {
                (x.kind, x.pin) = (Some("freehand".into()), pin);
            }
            g
        };
        if is_rect {
            let ctx = PadCtx { min_bridge: self.min_bridge_width, thickness: self.base_thickness, pin_count: pkg.pads_relative.len(), ..PadCtx::new(x1 - x0, y1 - y0, (x0 + x1) / 2.0, (y0 + y1) / 2.0, facing) };
            if let Some(g) = generate_rule_aperture_geometry(&ctx, &rule).or_else(|| take_existing_rounded(&rule, true, ctx.cx, ctx.cy, ctx.w, ctx.h)).filter(|g| !g.is_empty()) {
                return tag(g);
            }
        }
        let mut pts = s.to_vec();
        let us = rule.undersize_w.max(rule.undersize_h);
        if !is_rect && us > 0.0 && geometry::convex_hull(&pts).len() == pts.len() {
            let inset = geometry::inset_convex(&pts, us);
            if inset.len() >= 3 {
                pts = inset;
            }
        }
        if rule.corner_radius > 0.0 {
            pts = geometry::fillet_polygon(&pts, rule.corner_radius, 6);
        }
        vec![freehand_slice(&pts, pin)]
    }

    /// Versatz Instanz − Vorlage im Package-Rahmen: gleiche Padzahl → Schwerpunkte, sonst Median der nächsten Paare.
    fn instance_offset(&self, pkg: &str, c: &ComponentItem, mirror: bool) -> (f64, f64) {
        offset_between(&self.template_pads(pkg), &self.instance_pads(c, mirror))
    }

    /// Selbstprüfung Vorschau ↔ Platine (aktive Seite): je Package die größte Abweichung (mm) zwischen den
    /// Vorschau-Pads und den Pads der ersten Instanz, zurückgerechnet in den Package-Rahmen.
    /// Liefert nur Namen und Zahlen – keine Koordinaten, Netze oder Bauteildaten.
    pub fn preview_check(&self, side: &str) -> Vec<Value> {
        let mut out = Vec::new();
        for name in self.packages.keys() {
            let Some(c) = self.first_instance(name, side) else { continue };
            let mirror = c.side.eq_ignore_ascii_case("BOT");
            let own = self.instance_pads(c, mirror);
            let pads = self.template_pads(name);
            if own.is_empty() || pads.is_empty() {
                continue;
            }
            let (ox, oy) = offset_between(&pads, &own);
            let dev = pads.iter().map(|p| own.iter().map(|o| (p.0 + ox - o.0).hypot(p.1 + oy - o.1)).fold(f64::INFINITY, f64::min)).fold(0.0, f64::max);
            out.push(json!({"package": name, "side": side, "deviation_mm": r3(dev), "origin_offset_mm": r3(ox.hypot(oy)), "pads": pads.len(), "board_pads": own.len()}));
        }
        out
    }

    pub fn get_package_preview_data(&self, pkg_name: &str) -> Value {
        self.package_preview_with(pkg_name, None)
    }

    /// Vorschau eines Packages; `rule_override` ersetzt die Package-Regel (z. B. Bauteilregel).
    pub fn package_preview_with(&self, pkg_name: &str, rule_override: Option<(&PackageRule, String)>) -> Value {
        let target = self.resolve_alias(pkg_name);
        let fallback;
        let pkg = match self.packages.get(&target) {
            Some(p) => p,
            None => {
                let mut p = PackageTemplate::new(&target, 2, 1.702, 1.20, 1.30);
                p.pads_relative = vec![PadRel::new(1, -0.851, 0.0, 1.20, 1.30, "right"), PadRel::new(2, 0.851, 0.0, 1.20, 1.30, "left")];
                fallback = p;
                &fallback
            }
        };
        let (eff, source) = match &rule_override {
            Some((r, src)) => ((*r).clone(), src.clone()),
            None => self.package_effective_rule(pkg),
        };
        // Anzeige nach dem echten Kupferpad der Platine (Größe und Lage), sonst nach der Bibliotheks-Pin-Geometrie
        let pads: Vec<PadRel> = pkg
            .pads_relative
            .iter()
            .map(|p| {
                let mut v = p.clone();
                if let (Some((w, h, round)), Some((x, y))) = (p.copper, p.copper_c) {
                    (v.cx, v.cy, v.w, v.h) = (x, y, w, h);
                    v.shape = if round { "circle" } else { "rect" }.into();
                }
                v
            })
            .collect();
        let rel: Vec<(f64, f64, f64, f64)> = pads.iter().map(|p| (p.cx, p.cy, p.w, p.h)).collect();
        let mut paste = Vec::new();
        for (i, p) in pads.iter().enumerate() {
            if pkg.is_ignored(p.cx, p.cy, 0.01) {
                continue;
            }
            let (rule, pw, ph) = match pkg.pad_overrides.get(&p.pin) {
                Some(ov) => (resolve_pin_rule(&eff, ov), ov.get("w").and_then(val_f64).unwrap_or(p.w), ov.get("h").and_then(val_f64).unwrap_or(p.h)),
                None => (eff.clone(), p.w, p.h),
            };
            let sized = pkg.pad_overrides.get(&p.pin).is_some_and(|o| o.contains_key("w") || o.contains_key("h"));
            let ctx = PadCtx {
                rel: Some((p.cx, p.cy)),
                copper: p.copper.filter(|_| !sized),
                round: p.is_round(),
                pitch: neighbor_pitch(&rel, i),
                min_bridge: self.min_bridge_width,
                pin_count: pkg.pads_relative.len(),
                mask: p.mask_w.zip(p.mask_h),
                drill: p.drill,
                thickness: self.base_thickness,
                ..PadCtx::new(pw, ph, p.cx, p.cy, &p.facing)
            };
            if let Some(mut g) = generate_rule_aperture_geometry(&ctx, &rule).or_else(|| take_existing_rounded(&rule, !p.is_round(), p.cx, p.cy, pw, ph)) {
                for s in g.iter_mut() {
                    s.pin = Some(p.pin);
                }
                rules::clip_to_bigger_pads(&mut g, rel[i], &rel, self.min_bridge_width);
                paste.extend(g);
            }
        }
        for s in &pkg.freehand {
            let near = nearest_pad(&rel, geometry::centroid(s)).map(|i| &pads[i]);
            paste.extend(self.freehand_geometry(pkg, s, near.map(|p| p.pin), near.map_or("center", |p| p.facing.as_str())));
        }
        json!({
            "freehand": pkg.freehand_json(),
            "name": pkg.name,
            "pin_count": pkg.pin_count,
            "pitch": pkg.pitch,
            "pad_width": pkg.pad_width,
            "pad_height": pkg.pad_height,
            "category": pkg.category,
            "group": pkg.group,
            "component_count": pkg.component_count,
            "outline": pkg.outline,
            "pads": pads,
            "paste": paste,
            "rule": pkg.rule.to_json(),
            "effective_rule": eff.to_json(),
            "rule_source": source,
            "base_thickness": self.base_thickness,
            "pad_overrides": pkg.overrides_json(),
            "missing_paste_pins": self.missing_paste_pins_of(&target),
        })
    }

    // -------------------------------------------------------------
    // Kunden-Bibliotheken (JSON-kompatibel zur Web-App)
    // -------------------------------------------------------------
    pub fn list_customer_libraries(&self) -> Vec<String> {
        let dir = self.libraries_dir();
        let _ = std::fs::create_dir_all(&dir);
        let mut libs: Vec<String> = std::fs::read_dir(&dir)
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| {
                        let p = e.path();
                        let is_json = p.extension().and_then(|x| x.to_str()).map(|x| x.eq_ignore_ascii_case("json")).unwrap_or(false);
                        if is_json { p.file_stem().and_then(|s| s.to_str()).map(String::from) } else { None }
                    })
                    .collect()
            })
            .unwrap_or_default();
        libs.sort();
        if libs.is_empty() {
            libs.push("Standard".into());
        }
        libs
    }

    pub fn load_customer_library(&mut self, customer: &str) -> bool {
        match self.read_library(customer, None) {
            Ok((data, name)) => {
                self.apply_library(&data, &name);
                true
            }
            Err(m) => {
                eprintln!("{m}");
                false
            }
        }
    }

    /// Bibliothek lesen: nach Kundenname aus dem Bibliotheksordner oder aus einer Datei (vom PC).
    /// Liefert Inhalt und Kundenname (aus der Datei, sonst Dateiname).
    pub fn read_library(&self, customer: &str, path: Option<&Path>) -> Result<(Value, String), String> {
        let file = path.map(Path::to_path_buf).unwrap_or_else(|| self.libraries_dir().join(format!("{}.json", sanitize_file_name(customer))));
        let text = std::fs::read_to_string(&file).map_err(|e| format!("Library not readable ({}): {e}", file.display()))?;
        let data: Value = serde_json::from_str(&text).map_err(|_| format!("Library {} is not valid JSON", file.display()))?;
        let fallback = path.and_then(|p| p.file_stem()).and_then(|s| s.to_str()).unwrap_or(customer);
        let name = data.get("customer").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).unwrap_or(fallback).to_string();
        Ok((data, name))
    }

    /// Was sich beim Laden der Bibliothek ändern würde (Package- und Gruppenregeln, Pin-Regeln) – zum Abwägen
    /// gegen eigene Bearbeitungen. `key` ist der Package-Name bzw. "group:<Gruppe>".
    pub fn library_diff(&self, data: &Value, new_customer: &str) -> Vec<Value> {
        let switching = !self.current_customer.is_empty() && self.current_customer != new_customer;
        let lib_pkgs = data.get("packages").and_then(Value::as_object);
        let lib_pins = data.get("pin_overrides").and_then(Value::as_object);
        let lookup = |m: Option<&Map<String, Value>>, name: &str| m.and_then(|m| m.iter().find(|(k, _)| self.resolve_alias(k) == name).map(|(_, v)| v.clone()));
        let pins_text = |ov: &BTreeMap<i64, Map<String, Value>>| if ov.is_empty() { String::new() } else { format!(" · {} pin rule(s)", ov.len()) };
        let mut out = Vec::new();
        for (name, pkg) in &self.packages {
            if pkg.group == "Library" {
                continue;
            }
            let mut rule = if switching { PackageRule::with("inherit", "Inherit") } else { pkg.rule.clone() };
            let mut pins = if switching { BTreeMap::new() } else { pkg.pad_overrides.clone() };
            if let Some(Value::Object(r)) = lookup(lib_pkgs, name) {
                rule.apply_map(&r);
            }
            if let Some(Value::Object(ov)) = lookup(lib_pins, name) {
                pins = ov.iter().filter_map(|(k, v)| Some((k.parse::<i64>().ok()?, v.as_object()?.clone()))).collect();
            }
            let mut fh = if switching { PackageTemplate::new(name, 0, 0.0, 0.0, 0.0) } else { pkg.clone() };
            if let Some(v) = lookup(data.get("freehand").and_then(Value::as_object), name) {
                fh.set_freehand(&v);
            }
            let fh_changed = fh.freehand_json() != pkg.freehand_json();
            if rule.to_json() != pkg.rule.to_json() || pins != pkg.pad_overrides || fh_changed {
                let txt = |r: &PackageRule, ov: &BTreeMap<i64, Map<String, Value>>, f: &PackageTemplate| {
                    let base = if r.rule_type == "inherit" { "Inherit (group rule)".to_string() } else { report::rule_summary(r) };
                    let free = if f.ignored_pads.is_empty() && f.freehand.is_empty() { String::new() } else { format!(" · Freehand ({} off, {} sketch(es))", f.ignored_pads.len(), f.freehand.len()) };
                    format!("{base}{}{free}", pins_text(ov))
                };
                out.push(json!({"key": name, "label": name, "current": txt(&pkg.rule, &pkg.pad_overrides, pkg), "library": txt(&rule, &pins, &fh)}));
            }
        }
        let defaults = rulesets::default_group_rules();
        let lib_groups = data.get("groups").and_then(Value::as_object);
        for (g, cur) in &self.group_rules {
            let mut next = if switching { defaults.get(g).cloned().unwrap_or_else(|| cur.clone()) } else { cur.clone() };
            if let Some(Value::Object(r)) = lib_groups.and_then(|m| m.get(g)) {
                next.apply_map(r);
            }
            if next.to_json() != cur.to_json() {
                out.push(json!({"key": format!("group:{g}"), "label": format!("Group {}", rulesets::group_label(g)), "current": report::rule_summary(cur), "library": report::rule_summary(&next)}));
            }
        }
        out
    }

    /// Bibliothek anwenden; Einträge in `keep` (Package-Name bzw. "group:<Gruppe>") behalten den jetzigen Stand.
    pub fn apply_library_keep(&mut self, data: &Value, customer: &str, keep: &[String]) {
        let saved_pkgs: Vec<(String, PackageRule, BTreeMap<i64, Map<String, Value>>, Value)> =
            keep.iter().filter_map(|k| self.packages.get(k).map(|p| (k.clone(), p.rule.clone(), p.pad_overrides.clone(), p.freehand_json()))).collect();
        let saved_groups: Vec<(String, PackageRule)> =
            keep.iter().filter_map(|k| k.strip_prefix("group:")).filter_map(|g| self.group_rules.get(g).map(|r| (g.to_string(), r.clone()))).collect();
        self.apply_library(data, customer);
        for (k, r, ov, fh) in saved_pkgs {
            if let Some(p) = self.packages.get_mut(&k) {
                (p.rule, p.pad_overrides) = (r, ov);
                p.set_freehand(&fh);
            }
        }
        for (g, r) in saved_groups {
            self.group_rules.insert(g, r);
        }
    }

    pub fn apply_library(&mut self, data: &Value, customer: &str) {
        let new_customer = data.get("customer").and_then(|v| v.as_str()).unwrap_or(customer).to_string();
        // Kundenwechsel: Regeln, Aliase und PCB-I-Einstellungen des vorigen Kunden verwerfen,
        // sonst landen sie beim nächsten Speichern in der Bibliothek des neuen Kunden
        if !self.current_customer.is_empty() && self.current_customer != new_customer {
            for p in self.packages.values_mut().filter(|p| p.group != "Library") {
                p.rule = PackageRule::with("inherit", "Inherit");
                p.pad_overrides.clear();
                (p.ignored_pads, p.freehand) = (Vec::new(), Vec::new());
            }
            self.package_aliases.clear();
            self.group_rules = rulesets::default_group_rules();
            self.pcbi_settings_xml = None;
        }
        self.current_customer = new_customer;
        if let Some(pkgs) = data.get("packages").and_then(|v| v.as_object()) {
            for (name, rule) in pkgs {
                if let (Some(pkg), Some(r)) = (self.packages.get_mut(&self.package_aliases.get(name).cloned().unwrap_or_else(|| name.clone())), rule.as_object()) {
                    pkg.rule.apply_map(r);
                }
            }
        }
        if let Some(pins) = data.get("pin_overrides").and_then(|v| v.as_object()) {
            for (name, ov) in pins {
                let real = self.resolve_alias(name);
                let (Some(pkg), Some(ov)) = (self.packages.get_mut(&real), ov.as_object()) else { continue };
                pkg.pad_overrides.clear();
                for (pin, m) in ov {
                    if let (Ok(pin), Some(m)) = (pin.parse::<i64>(), m.as_object()) {
                        pkg.pad_overrides.insert(pin, m.clone());
                    }
                }
            }
        }
        if let Some(fh) = data.get("freehand").and_then(|v| v.as_object()) {
            for (name, v) in fh {
                let real = self.resolve_alias(name);
                if let Some(pkg) = self.packages.get_mut(&real) {
                    pkg.set_freehand(v);
                }
            }
        }
        if let Some(ipc) = data.get("ipc") {
            self.load_ipc_from_library(ipc);
        }
        if let Some(t) = data.get("tombstone").and_then(|v| v.as_object()) {
            self.tombstone.apply_map(t);
        }
        if let Some(s) = data.get("pcbi_settings").and_then(|v| v.as_str()) {
            self.pcbi_settings_xml = Some(s.to_string());
        }
        if let Some(groups) = data.get("groups").and_then(|v| v.as_object()) {
            for (g, rule) in groups {
                if let Some(r) = rule.as_object() {
                    let mut gr = self.group_rule(g);
                    gr.apply_map(r);
                    self.group_rules.insert(g.clone(), gr);
                }
            }
        }
        if let Some(al) = data.get("aliases").and_then(|v| v.as_object()) {
            for (k, v) in al {
                if let Some(s) = v.as_str() {
                    self.package_aliases.insert(k.clone(), s.to_string());
                }
            }
        }
    }

    pub fn save_customer_library(&mut self, customer: &str) -> Result<String, String> {
        let dir = self.libraries_dir();
        std::fs::create_dir_all(&dir).map_err(|e| format!("Cannot create library folder: {e}"))?;
        let name = sanitize_file_name(customer);
        if name.is_empty() {
            return Err("Customer name must not be empty".into());
        }
        let file = dir.join(format!("{name}.json"));
        // Vorhandene Einträge behalten: die Bibliothek enthält auch Packages anderer Jobs dieses Kunden
        // Unlesbare Bibliothek nicht überschreiben, sonst gingen die Regeln aller anderen Jobs verloren
        let old: Value = match std::fs::read_to_string(&file) {
            Ok(t) => serde_json::from_str(t.trim_start_matches('\u{feff}'))
                .map_err(|e| format!("Library {} is corrupt and will not be overwritten ({e}). Please check the file.", file.display()))?,
            Err(_) => Value::Null,
        };
        let obj = |k: &str| old.get(k).and_then(|v| v.as_object()).cloned().unwrap_or_default();
        let mut packages = obj("packages");
        let mut pins = obj("pin_overrides");
        let mut aliases = obj("aliases");
        let mut freehand = obj("freehand");
        // "Other" nur, wenn bearbeitet (sonst gingen Regeln z. B. von TPSM365R6 beim Speichern verloren)
        let edited = |p: &PackageTemplate| p.rule.rule_type != "inherit" || !p.pad_overrides.is_empty() || !p.ignored_pads.is_empty() || !p.freehand.is_empty();
        for (n, p) in self.packages.iter().filter(|(_, p)| p.category != "Other" || edited(p)) {
            packages.insert(n.clone(), p.rule.to_json());
            if p.pad_overrides.is_empty() {
                pins.remove(n);
            } else {
                pins.insert(n.clone(), p.overrides_json());
            }
            if p.ignored_pads.is_empty() && p.freehand.is_empty() {
                freehand.remove(n);
            } else {
                freehand.insert(n.clone(), p.freehand_json());
            }
        }
        for (k, v) in &self.package_aliases {
            aliases.insert(k.clone(), json!(v));
        }
        let mut payload = json!({
            "customer": customer,
            "version": "1.2",
            "packages": packages,
            "pin_overrides": pins,
            "freehand": freehand,
            "groups": self.group_rules,
            "aliases": aliases,
        });
        payload["ipc"] = self.ipc_library_json();
        payload["tombstone"] = json!(self.tombstone);
        if let Some(s) = &self.pcbi_settings_xml {
            payload["pcbi_settings"] = json!(s);
        } else if let Some(s) = old.get("pcbi_settings") {
            payload["pcbi_settings"] = s.clone();
        }
        let text = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
        project::write_atomic(&file, &text)?;
        self.current_customer = customer.to_string();
        Ok(file.to_string_lossy().to_string())
    }

    // -------------------------------------------------------------
    // Gerber-Export
    // -------------------------------------------------------------
    pub fn export_modified_gerber(&self, path: &Path) -> Result<(), String> {
        let content = gerber::write_stencil(&self.apertures, &format!("Schablone {}", self.current_side.to_uppercase()));
        write_file(path, &content)
    }

    pub fn export_zones_gerber(&self, path: &Path) -> Result<(), String> {
        let content = gerber::write_zones(&self.zones, self.base_thickness);
        write_file(path, &content)
    }
}

fn write_file(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Could not create target directory: {e}"))?;
    }
    std::fs::write(path, content).map_err(|e| format!("Error writing {}: {e}", path.display()))
}

/// Liegt eine Pad-Instanz gegenüber dem Template um 90° gedreht? (Vergleich der Ausrichtung,
/// unabhängig von Undersize/Paste-Reduktion)
pub fn is_rotated_instance(tw: f64, th: f64, aw: f64, ah: f64) -> bool {
    let t_square = (tw - th).abs() <= 0.05 * tw.max(th);
    let a_square = (aw - ah).abs() <= 0.05 * aw.max(ah);
    !t_square && !a_square && (tw > th) != (aw > ah)
}

/// Bohrung, deren Mitte im Rechteck w × h um (x, y) liegt (nächste zur Mitte); Durchmesser.
pub fn drill_in_box(drills: &[(f64, f64, f64)], x: f64, y: f64, w: f64, h: f64) -> Option<f64> {
    drill_in_box_at(drills, x, y, w, h).map(|d| d.2)
}

/// Wie `drill_in_box`, liefert zusätzlich die Lage der Bohrung (x, y, Durchmesser).
pub fn drill_in_box_at(drills: &[(f64, f64, f64)], x: f64, y: f64, w: f64, h: f64) -> Option<(f64, f64, f64)> {
    let (hw, hh) = (w / 2.0 + 1e-3, h / 2.0 + 1e-3);
    drills
        .iter()
        .filter(|d| (d.0 - x).abs() <= hw && (d.1 - y).abs() <= hh)
        .min_by(|a, b| (a.0 - x).hypot(a.1 - y).total_cmp(&(b.0 - x).hypot(b.1 - y)))
        .copied()
}

/// Liegt das Rechteck (Mitte x, y, Breite, Höhe; Package-Rahmen) ganz im Pad `p` (Kupfer, sonst Bibliotheksmaß)?
fn pad_contains(p: &PadRel, (x, y, w, h): (f64, f64, f64, f64)) -> bool {
    let (px, py) = p.copper_c.unwrap_or((p.cx, p.cy));
    let (pw, ph) = p.copper.map_or((p.w, p.h), |c| (c.0, c.1));
    (x - px).abs() + w / 2.0 <= pw / 2.0 + 0.01 && (y - py).abs() + h / 2.0 <= ph / 2.0 + 0.01
}

/// Versatz b − a zweier Padlisten: gleiche Anzahl → Schwerpunktdifferenz, sonst Median der nächsten Paare (a → b).
/// Index des Pads (cx, cy, w, h), dessen Mitte `p` am nächsten liegt.
fn nearest_pad(pads: &[(f64, f64, f64, f64)], p: Pt) -> Option<usize> {
    (0..pads.len()).min_by(|&a, &b| (pads[a].0 - p.0).hypot(pads[a].1 - p.1).total_cmp(&(pads[b].0 - p.0).hypot(pads[b].1 - p.1)))
}

/// Skizzierte Öffnung als Polygon-Slice.
fn freehand_slice(pts: &[Pt], pin: Option<i64>) -> Slice {
    let (x0, y0, x1, y1) = geometry::bounds(pts);
    Slice { cx: r4((x0 + x1) / 2.0), cy: r4((y0 + y1) / 2.0), w: r4(x1 - x0), h: r4(y1 - y0), shape: Some("polygon".into()), kind: Some("freehand".into()), pts: Some(round_pts(pts)), pin, ..Default::default() }
}

pub fn offset_between(a: &[(f64, f64)], b: &[(f64, f64)]) -> (f64, f64) {
    if a.is_empty() || b.is_empty() {
        return (0.0, 0.0);
    }
    let mean = |v: &[(f64, f64)]| (v.iter().map(|p| p.0).sum::<f64>() / v.len() as f64, v.iter().map(|p| p.1).sum::<f64>() / v.len() as f64);
    if a.len() == b.len() {
        let (ma, mb) = (mean(a), mean(b));
        return (mb.0 - ma.0, mb.1 - ma.1);
    }
    // Paare von der kleineren Liste aus suchen (fehlende Paste an einer Instanz verfälscht sonst den Versatz)
    if b.len() < a.len() {
        let (x, y) = offset_between(b, a);
        return (-x, -y);
    }
    let mut dx = Vec::new();
    let mut dy = Vec::new();
    for p in a {
        let q = b.iter().min_by(|x, y| (x.0 - p.0).hypot(x.1 - p.1).total_cmp(&(y.0 - p.0).hypot(y.1 - p.1))).unwrap();
        dx.push(q.0 - p.0);
        dy.push(q.1 - p.1);
    }
    let med = |v: &mut Vec<f64>| { v.sort_by(f64::total_cmp); v[v.len() / 2] };
    (med(&mut dx), med(&mut dy))
}

impl StencilEngine {
    /// Ergänzt Package-Templates um Lötstopp-Freistellung und Bohrung je Pin (aus der ersten Instanz
    /// auf der Platine) und ordnet sie den Gruppen SMD / THT / Other / Fiducial / Library zu.
    pub fn annotate_packages(&mut self) {
        // Erste Board-Instanz je (Package, Pin): Pasten-Apertur (Position, Lage)
        let mut first: std::collections::HashMap<(String, i64), (f64, f64, bool)> = std::collections::HashMap::new();
        let mut instances: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        // Eine Ansicht für TOP und BOT: Packages der anderen Seite zählen ebenfalls als "auf der Platine"
        for ap in self.sides.values().flat_map(|d| d.apertures.iter()) {
            let pkg = self.package_aliases.get(&ap.package_name).cloned().unwrap_or_else(|| ap.package_name.clone());
            *instances.entry(pkg).or_default() += 1;
        }
        // Alle Pads je (Package, Pin) der ersten Instanz: Kupfer (Größe im Package-Rahmen), Kupfermitte relativ, Lage auf der Platine.
        // Ein Pin kann mehrere Pads haben (z. B. Elko-Kreuzpad): dann bekommt jedes Vorlagen-Pad sein eigenes.
        type PinPad = (Option<(f64, f64, bool)>, Option<(f64, f64)>, (f64, f64, bool), (f64, f64));
        let mut pin_pads: std::collections::HashMap<String, Vec<(i64, PinPad)>> = std::collections::HashMap::new();
        let mut first_comp: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let comp_frame: std::collections::HashMap<&str, (f64, f64, f64, bool)> =
            self.components.iter().map(|c| (c.refdes.as_str(), (c.cx, c.cy, c.rotation, c.side.eq_ignore_ascii_case("BOT")))).collect();
        let comp_rot: std::collections::HashMap<&str, f64> = self.components.iter().map(|c| (c.refdes.as_str(), c.rotation)).collect();
        let quarter = |rot: f64| ((rot.rem_euclid(180.0)) - 90.0).abs() < 1.0;
        for ap in &self.apertures {
            let pkg = self.package_aliases.get(&ap.package_name).cloned().unwrap_or_else(|| ap.package_name.clone());
            *instances.entry(pkg.clone()).or_default() += 1;
            let rotated = match comp_rot.get(ap.component_id.as_str()) {
                Some(r) => quarter(*r),
                None => self.packages.get(&pkg).and_then(|t| t.pads_relative.iter().find(|p| p.pin == ap.pin_number)).map_or(false, |tp| is_rotated_instance(tp.w, tp.h, ap.width, ap.height)),
            };
            if *first_comp.entry(pkg.clone()).or_insert_with(|| ap.component_id.clone()) == ap.component_id {
                let cu = ap.copper_ref.as_ref().map(|c| if rotated { (c.h, c.w, c.round) } else { (c.w, c.h, c.round) });
                // Kupfermitte zurück in den Package-Rahmen (Drehung/Spiegelung des Bauteils aufheben)
                let cen = ap.copper_ref.as_ref().and_then(|c| {
                    let &(ccx, ccy, rot, mirror) = comp_frame.get(ap.component_id.as_str())?;
                    let rel = frame_to_pkg(((c.x0 + c.x1) / 2.0 - ccx, (c.y0 + c.y1) / 2.0 - ccy), rot, mirror);
                    Some((r3(rel.0), r3(rel.1)))
                });
                let paste = if rotated { (ap.height, ap.width) } else { (ap.width, ap.height) };
                pin_pads.entry(pkg.clone()).or_default().push((ap.pin_number, (cu, cen, (ap.cx, ap.cy, rotated), paste)));
            }
            first.entry((pkg, ap.pin_number)).or_insert((ap.cx, ap.cy, rotated));
        }
        // Bauteile ohne Paste (THT-Stecker): Pinpositionen aus den ODB++ Toeprints
        let comp_pkg: std::collections::HashMap<&str, (&str, f64)> = self.components.iter().map(|c| (c.refdes.as_str(), (c.package.as_str(), c.rotation))).collect();
        for (refdes, pins) in &self.odb_toeprints {
            if let Some(&(pkg, rot)) = comp_pkg.get(refdes.as_str()) {
                for &(pin, x, y) in pins {
                    first.entry((pkg.to_string(), pin)).or_insert((x, y, quarter(rot)));
                }
            }
        }
        let nearest_mask = |x: f64, y: f64| -> Option<&PadBox> {
            self.pads
                .iter()
                .map(|m| (m, ((m.x0 + m.x1) / 2.0 - x).hypot((m.y0 + m.y1) / 2.0 - y)))
                .filter(|(_, d)| *d < 0.5)
                .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
                .map(|(m, _)| m)
        };
        // Je Vorlagen-Pad (Index): Kupfer, Kupfermitte, Maske, Bohrung
        type PadUpd = (usize, Option<(f64, f64, bool)>, Option<(f64, f64)>, Option<(f64, f64, bool)>, Option<(f64, (f64, f64))>);
        let mut updates: Vec<(String, Vec<PadUpd>, Vec<PadRel>)> = Vec::new();
        for (name, pkg) in &self.packages {
            let mut per_pin = Vec::new();
            let cands: &[(i64, PinPad)] = pin_pads.get(name).map_or(&[], |v| v.as_slice());
            let mut taken = vec![false; cands.len()];
            for (i, p) in pkg.pads_relative.iter().enumerate() {
                // Nächstes freies Pad derselben Instanz: zuerst gleicher Pin, sonst irgendein Pin (Pinnummern von
                // Paste und EDA können abweichen, z. B. Elko 1,2,3,4 gegenüber 1,1,2,2)
                let dist = |k: usize| cands[k].1 .1.map_or(f64::INFINITY, |(x, y)| (x - p.cx).hypot(y - p.cy));
                let best = |same_pin: bool| {
                    (0..cands.len()).filter(|&k| !taken[k] && (!same_pin || cands[k].0 == p.pin)).min_by(|&a, &b| dist(a).total_cmp(&dist(b)))
                };
                let pick = best(true).filter(|&k| dist(k) < 0.5).or_else(|| best(false).filter(|&k| dist(k).is_finite())).or_else(|| best(true));
                if let Some(k) = pick {
                    taken[k] = true;
                }
                let chosen = pick.map(|k| cands[k].1);
                let pos = chosen.map(|c| c.2).or_else(|| first.get(&(name.clone(), p.pin)).copied());
                let Some((x, y, rotated)) = pos else { continue };
                let mask = nearest_mask(x, y).map(|m| if rotated { (m.h, m.w, m.round) } else { (m.w, m.h, m.round) });
                // Nur Bohrungen im Pad (gedrehte Instanz: Breite/Höhe getauscht), keine Vias daneben
                let (bw, bh) = if rotated { (p.h, p.w) } else { (p.w, p.h) };
                // Lage der Bohrung zur Padmitte, zurück in den Package-Rahmen (Drehung/Spiegelung der ersten Instanz)
                let frame = first_comp.get(name).and_then(|r| comp_frame.get(r.as_str()));
                let drill = drill_in_box_at(&self.drills, x, y, bw, bh).map(|(dx, dy, d)| {
                    let off = frame.map_or((dx - x, dy - y), |&(_, _, rot, mirror)| frame_to_pkg((dx - x, dy - y), rot, mirror));
                    (d, (r3(off.0), r3(off.1)))
                });
                per_pin.push((i, chosen.and_then(|c| c.0), chosen.and_then(|c| c.1), mask, drill));
            }
            // Übrige Pastenelemente eines vorhandenen Pins als eigenes Pad aufnehmen, wenn sie über die schon
            // zugeordneten Elemente dieses Pins hinausragen (Fenster innerhalb eines Thermal-Pads bleiben außen vor)
            let frame = first_comp.get(name).and_then(|r| comp_frame.get(r.as_str()));
            let rel = |c: &PinPad| {
                c.1.unwrap_or_else(|| {
                    let (x, y, _) = c.2;
                    frame.map_or((x, y), |&(ccx, ccy, rot, mirror)| frame_to_pkg((x - ccx, y - ccy), rot, mirror))
                })
            };
            let inside = |a: &PinPad, b: &PinPad| {
                let ((ax, ay), (bx, by)) = (rel(a), rel(b));
                (ax - bx).abs() + a.3 .0 / 2.0 <= b.3 .0 / 2.0 + 0.01 && (ay - by).abs() + a.3 .1 / 2.0 <= b.3 .1 / 2.0 + 0.01
            };
            let mut extra = Vec::new();
            for k in (0..cands.len()).filter(|&k| !taken[k]) {
                let (pin, c) = (cands[k].0, &cands[k].1);
                let Some(tp) = pkg.pads_relative.iter().find(|p| p.pin == pin) else { continue };
                let same: Vec<&PinPad> = (0..cands.len()).filter(|&j| taken[j] && cands[j].0 == pin).map(|j| &cands[j].1).collect();
                if same.is_empty() || same.iter().any(|b| inside(c, b)) {
                    continue;
                }
                let (cx, cy) = rel(c);
                // Liegt das Element im Pad der Vorlage (z. B. Pastenfenster auf einer runden Massefläche), ist es kein eigenes Pad
                if pad_contains(tp, (cx, cy, c.3 .0, c.3 .1)) {
                    continue;
                }
                let mut np = PadRel::new(pin, r3(cx), r3(cy), r3(c.3 .0), r3(c.3 .1), &tp.facing);
                (np.copper, np.copper_c) = (Some((r3(c.3 .0), r3(c.3 .1), false)), Some((r3(cx), r3(cy))));
                extra.push(np);
            }
            updates.push((name.clone(), per_pin, extra));
        }
        for (name, per_pin, extra) in updates {
            let has_instances = instances.get(&name).copied().unwrap_or(0) > 0;
            let Some(pkg) = self.packages.get_mut(&name) else { continue };
            pkg.pads_relative.extend(extra);
            let mut drilled = 0usize;
            let pin_total = per_pin.len().max(1);
            for (i, copper, copper_c, mask, drill) in per_pin {
                if let Some(p) = pkg.pads_relative.get_mut(i) {
                    if let Some((w, h, round)) = copper {
                        p.copper = Some((r3(w), r3(h), round));
                    }
                    p.copper_c = copper_c;
                    if let Some((w, h, round)) = mask {
                        p.mask_w = Some(r3(w));
                        p.mask_h = Some(r3(h));
                        p.mask_round = Some(round);
                    }
                    // Immer neu setzen: eine früher (z. B. mit altem Fangradius) gespeicherte Bohrung darf nicht stehen bleiben
                    p.drill = drill.map(|d| r3(d.0));
                    p.drill_off = drill.map(|d| d.1);
                    // Via-in-Pad (kleine Bohrung) ist kein Bauteilanschluss
                    if drill.is_some_and(|d| d.0 >= THT_MIN_DRILL) {
                        drilled += 1;
                    }
                }
            }
            // Früher fälschlich aufgenommene Zusatz-Pads entfernen: ein Pad, das ganz in einem früheren Pad desselben Pins liegt
            let all = std::mem::take(&mut pkg.pads_relative);
            for p in all {
                let r = p.copper_c.map_or((p.cx, p.cy), |c| c);
                let (w, h) = p.copper.map_or((p.w, p.h), |c| (c.0, c.1));
                if !pkg.pads_relative.iter().any(|q| q.pin == p.pin && pad_contains(q, (r.0, r.1, w, h))) {
                    pkg.pads_relative.push(p);
                }
            }
            let lname = name.to_lowercase();
            pkg.group = if lname.contains("fiducial") || lname.starts_with("fid") || lname.starts_with("gfid") {
                "Fiducial"
            } else if drilled * 2 >= pin_total && drilled > 0 {
                "THT"
            } else if !has_instances && pkg.component_count == 0 {
                "Library"
            } else if !has_instances || (pkg.category == "Other" && pkg.pads_relative.len() <= 1) {
                "Other"
            } else {
                "SMD"
            }
            .into();
        }
    }
}

/// Mittenabstand des nächsten seitlich benachbarten Pads (quer zur Padlänge).
/// `pads` = (cx, cy, w, h); Nachbarn müssen sich entlang der Padlänge überlappen.
pub fn neighbor_pitch(pads: &[(f64, f64, f64, f64)], i: usize) -> Option<f64> {
    let (cx, cy, w, h) = *pads.get(i)?;
    let narrow_is_x = w <= h;
    let long = w.max(h);
    let mut best: Option<f64> = None;
    for (j, &(ox, oy, ow, oh)) in pads.iter().enumerate() {
        if j == i {
            continue;
        }
        let (d_narrow, d_long) = if narrow_is_x { ((ox - cx).abs(), (oy - cy).abs()) } else { ((oy - cy).abs(), (ox - cx).abs()) };
        let other_long = ow.max(oh);
        if d_narrow > 0.01 && d_long < (long + other_long) / 4.0 && best.map_or(true, |b| d_narrow < b) {
            best = Some(d_narrow);
        }
    }
    best
}

/// Segmentierte PiP-Ringöffnung (4 Kreisringsegmente mit radialen Haltestegen der Breite `web`).
pub fn donut_segments(cx: f64, cy: f64, d_in: f64, d_out: f64, web: f64) -> Vec<Slice> {
    donut_segments_n(cx, cy, d_in, d_out, web, 4, 0.0)
}

/// Ring in `seg` Segmente (1…16) mit Stegen, um `rot_deg` gedreht (Donut Creation: Count Bridges, Rotation).
pub fn donut_segments_n(cx: f64, cy: f64, d_in: f64, d_out: f64, web: f64, seg: usize, rot_deg: f64) -> Vec<Slice> {
    let (ri, ro) = (d_in / 2.0, d_out / 2.0);
    if ro - ri < 0.02 {
        let pts = circle_pts(cx, cy, ro, 48);
        return vec![Slice { cx, cy, w: r4(d_out), h: r4(d_out), pts: Some(round_pts(&pts)), shape: Some("polygon".into()), kind: Some("pip_donut".into()), manual: Some(true), ..Default::default() }];
    }
    let seg = seg.clamp(1, 16);
    let quarter = std::f64::consts::TAU / seg as f64;
    let mut out = Vec::with_capacity(seg);
    for k in 0..seg {
        // Steg parallel: halber Winkel des Spalts je Radius
        let ga_o = (web / 2.0 / ro).min(quarter / 3.0);
        let ga_i = (web / 2.0 / ri.max(1e-3)).min(quarter / 3.0);
        let base = std::f64::consts::FRAC_PI_4 + rot_deg.to_radians() + k as f64 * quarter;
        let (o0, o1) = (base + ga_o, base + quarter - ga_o);
        let (i0, i1) = (base + ga_i, base + quarter - ga_i);
        let n = 12;
        let mut pts = Vec::with_capacity(2 * n + 2);
        for j in 0..=n {
            let a = o0 + (o1 - o0) * j as f64 / n as f64;
            pts.push((cx + ro * a.cos(), cy + ro * a.sin()));
        }
        if i1 > i0 {
            for j in (0..=n).rev() {
                let a = i0 + (i1 - i0) * j as f64 / n as f64;
                pts.push((cx + ri * a.cos(), cy + ri * a.sin()));
            }
        }
        let (x0, y0, x1, y1) = geometry::bounds(&pts);
        let (pcx, pcy) = geometry::centroid(&pts);
        out.push(Slice {
            cx: r4(pcx),
            cy: r4(pcy),
            w: r4(x1 - x0),
            h: r4(y1 - y0),
            area: Some(r5(geometry::polygon_area(&pts))),
            pts: Some(round_pts(&pts)),
            shape: Some("polygon".into()),
            kind: Some("pip_donut".into()),
            manual: Some(true),
            d_inner: Some(r4(d_in)),
            d_outer: Some(r4(d_out)),
            ..Default::default()
        });
    }
    out
}

#[cfg(test)]
mod side_tests {
    use super::*;

    #[test]
    fn extra_paste_only_when_outside_template_pad() {
        // Runde 4-mm-Massefläche: Pastenfenster 1,744 mm in der Ecke liegt im Pad → kein eigenes Pad
        let big = PadRel::new(1, 0.0, 0.0, 4.0, 4.0, "center");
        assert!(pad_contains(&big, (1.022, 1.022, 1.744, 1.744)));
        // Molex-Haltepad 1,26 × 1,30 mit zweitem Element 1,25 × 1,80 → ragt hinaus → eigenes Pad
        let mut mp = PadRel::new(3, 2.875, 0.81, 1.0, 1.0, "center");
        (mp.copper, mp.copper_c) = (Some((1.26, 1.3, false)), Some((2.875, 0.81)));
        assert!(!pad_contains(&mp, (2.875, 0.81, 1.25, 1.8)));
    }

    #[test]
    fn package_rule_generates_both_sides() {
        let mut e = StencilEngine::new(0.12, std::env::temp_dir().join("sc_side_test"));
        let ap = |id| {
            let mut a = ApertureItem::new(id, "rectangle", 1.0, 1.0, 0.6, 0.3);
            a.package_name = "P".into();
            a
        };
        e.apertures = vec![ap(0)];
        e.switch_side("bot");
        e.apertures = vec![ap(0)];
        let rule: Map<String, Value> = serde_json::from_str(r#"{"rule_type":"simple_rect","corner_radius":0.075}"#).unwrap();
        assert_eq!(e.apply_package_rule("P", &rule), 2);
        assert!(e.apertures[0].custom_slices.is_some());
        assert!(e.sides["top"].apertures[0].custom_slices.is_some());
        assert_eq!(e.current_side, "bot");
    }
}
