//! Device extraction driven by a foundry LVS deck (the Calibre rule text read by [`crate::lvs_deck`]).
//!
//! The stages, each one function, called in order by [`extract`]:
//! 1. [`read_layout`] — the top cell flattened; every drawn shape and every top-level text read under the
//!    deck's `LAYER` / `LAYER MAP` statements.
//! 2. [`Eval`] — derived layers evaluated on demand from their `name = expression` definitions.
//! 3. [`connectivity`] — `CONNECT` / `SCONNECT` nets over the polygons of the layers they name, net names
//!    from `TEXT LAYER ... ATTACH`, ports from `PORT LAYER TEXT` (top-level labels, `PORT DEPTH 0`).
//! 4. [`recognise`] — every `DEVICE` statement in deck order: each seed polygon, its pins from the pin layers
//!    in the statement's order, its auxiliary shapes, its properties from the property block.
//! 5. [`netlist`] — the devices as a netlist (`LVS FILTER ... OPEN` devices left out).
//!
//! Layer operations run in the forms of [`FORMS`]. Any other form leaves the layer NOT EVALUATED with the form
//! named, and every device statement or connection that needs it is reported as not run, never extracted from
//! something else. One rule closes the gap without guessing: an operation whose layer operands are all empty
//! is empty (no layer operation makes shapes out of nothing; `EXTENT` has no operand and is evaluated).
//!
//! Semantics (each a stated reading of the operation, pinned by a unit test):
//! - `A INTERACT B [== n]`: polygons of A that share area or an edge with a polygon of B (a common corner is
//!   not enough), with the count of such B polygons in the constraint when one is written.
//! - `A INSIDE B`: polygons of A wholly covered by B. `A OUTSIDE B`: polygons of A sharing no area with B.
//! - `A ENCLOSE B`: polygons of A that wholly cover some polygon of B.
//! - `A TOUCH B`: polygons of A that share an edge with B and no area with it.
//! - `A WITH TEXT "s"`: polygons of A on or around a top-level text `s` read by the deck's layer maps.
//! - `BULK` (the built-in substrate layer, not drawn): the bounding box of the top cell, like `EXTENT`.
//! - `SIZE A BY d INSIDE OF B`: A grown within B in steps of one database unit (the growth cannot cross a gap
//!   in B). `EXTENTS A`: the bounding box of each polygon. `EXTENT`: the bounding box of the top cell.
//! - `HOLES A` (also written `A HOLES`): the holes of A's polygons. `DONUT A`: polygons of A with a hole.
//! - `AREA A cmp n [cmp n]`: polygons of A whose area in square microns meets the constraints.
//! - `NET A names` / `A NOT NET names`: polygons of A on a net whose name matches (`?` any run of characters),
//!   evaluated after connectivity.
//! - `CONNECT a b`: polygons that share area or an edge join. `CONNECT a b BY c`: an a polygon and a b polygon
//!   join where one c polygon shares area with both.
//! - `SCONNECT upper lower [BY c]`: a lower polygon takes the net of the upper polygon(s) reaching it and
//!   never joins two upper nets; reached from two upper nets it takes the one with the most contacts and the
//!   conflict is reported (the deck's `LVS SOFTCHK`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

use vyges_layout::gds::{Element, Library};
use vyges_layout::geom::Rect;
use vyges_loom::deck::Tok;

use crate::lvs_deck::{toks_text, DeviceStmt, LvsDeck};
use crate::region::{self, Tiles};
use crate::spice::{Device, Netlist};

/// The layer-operation forms evaluated (`L` a layer operand, `n` a number, `s` a string).
pub const FORMS: &[&str] = &[
    "L AND L",
    "L OR L",
    "L NOT L",
    "L XOR L",
    "OR L L ...",
    "AND L L",
    "COPY L",
    "L INTERACT L [== n]",
    "L NOT INTERACT L",
    "L INSIDE L",
    "L NOT INSIDE L",
    "L OUTSIDE L",
    "L NOT OUTSIDE L",
    "L ENCLOSE L",
    "L NOT ENCLOSE L",
    "L TOUCH L",
    "L NOT TOUCH L",
    "L WITH TEXT s",
    "SIZE L BY n",
    "SIZE L BY n INSIDE OF L",
    "EXTENTS L",
    "EXTENT",
    "HOLES L / L HOLES",
    "DONUT L",
    "AREA L cmp n [cmp n]",
    "NET L names",
    "L NOT NET names",
];

/// The layout as the deck reads it.
pub struct Layout {
    /// Metres per database unit.
    pub db_unit: f64,
    /// Database units per micron.
    pub per_um: f64,
    /// Drawn shapes per (layer, datatype), as tiles.
    pub shapes: HashMap<(i32, i32), Vec<Rect>>,
    /// Top-level texts: (layer, texttype, x, y, string).
    pub texts: Vec<(i32, i32, i32, i32, String)>,
    /// Bounding box of every shape of the top cell (flattened).
    pub extent: Option<Rect>,
    pub top: String,
}

fn path_rects(width: i32, pts: &[(i32, i32)]) -> Vec<Rect> {
    let h = width / 2;
    pts.windows(2)
        .filter_map(|w| {
            let ((x0, y0), (x1, y1)) = (w[0], w[1]);
            if x0 == x1 {
                Some(Rect { x0: x0 - h, y0: y0.min(y1), x1: x0 + h, y1: y0.max(y1) })
            } else if y0 == y1 {
                Some(Rect { x0: x0.min(x1), y0: y0 - h, x1: x0.max(x1), y1: y0 + h })
            } else {
                None
            }
        })
        .collect()
}

/// Stage 1: flatten the top cell and collect shapes per drawn layer, and the top cell's texts.
pub fn read_layout(lib: &Library, top: Option<&str>) -> Result<Layout, String> {
    let base = match top {
        Some(t) => lib.cells.iter().find(|c| c.name == t).ok_or_else(|| format!("cell {t:?} not found"))?,
        None => {
            // the one cell no other cell places
            let placed: BTreeSet<&str> = lib
                .cells
                .iter()
                .flat_map(|c| c.elements.iter())
                .filter_map(|e| match e {
                    Element::Sref { sname, .. } | Element::Aref { sname, .. } => Some(sname.as_str()),
                    _ => None,
                })
                .collect();
            let tops: Vec<_> = lib.cells.iter().filter(|c| !placed.contains(c.name.as_str())).collect();
            match tops.as_slice() {
                [one] => *one,
                _ => {
                    let names: Vec<&str> = tops.iter().map(|c| c.name.as_str()).collect();
                    return Err(format!("{} top cells ({}): pass --top to choose one", names.len(), names.join(", ")));
                }
            }
        }
    };
    let flat = vyges_layout::flatten::flatten(lib, &base.name)?;
    let mut shapes: HashMap<(i32, i32), Vec<Rect>> = HashMap::new();
    for el in &flat.elements {
        match el {
            Element::Boundary { layer, datatype, pts } | Element::Box { layer, boxtype: datatype, pts } => {
                shapes.entry((*layer as i32, *datatype as i32)).or_default().extend(vyges_layout::connect::tile(pts));
            }
            Element::Path { layer, datatype, width, pts } => {
                shapes.entry((*layer as i32, *datatype as i32)).or_default().extend(path_rects(*width, pts));
            }
            _ => {}
        }
    }
    let texts = base
        .elements
        .iter()
        .filter_map(|el| match el {
            Element::Text { layer, texttype, x, y, string } => Some((*layer as i32, *texttype as i32, *x, *y, string.clone())),
            _ => None,
        })
        .collect();
    let extent = region::bbox(&shapes.values().flatten().copied().collect::<Vec<_>>());
    Ok(Layout { db_unit: lib.db_unit, per_um: 1e-6 / lib.db_unit, shapes, texts, extent, top: base.name.clone() })
}

/// What a layer evaluated to, or why it was not.
type LayerResult = Result<Rc<Tiles>, String>;

/// Nets over the polygons of the connected layers.
#[derive(Debug, Default)]
pub struct Conn {
    /// Per connected layer: its polygons and each polygon's net.
    pub layers: HashMap<String, (Vec<Tiles>, Vec<usize>)>,
    pub names: Vec<Option<String>>,
    pub ports: Vec<String>,
    pub nnets: usize,
    /// Connections and labels not run or not placed, and soft-connect conflicts.
    pub problems: Vec<String>,
}

impl Conn {
    pub fn net_name(&self, n: usize) -> String {
        self.names.get(n).cloned().flatten().unwrap_or_else(|| format!("n{n}"))
    }

    /// The net of the polygon of connected layer `l` that `p` touches (the first, in polygon order).
    fn net_at(&self, l: &str, p: &[Rect]) -> Option<usize> {
        let (polys, nets) = self.layers.get(l)?;
        polys.iter().position(|q| region::touches(q, p)).map(|k| nets[k])
    }
}

/// Stage 2: derived layers, evaluated on demand and kept.
pub struct Eval<'a> {
    pub deck: &'a LvsDeck,
    pub lay: &'a Layout,
    defs: HashMap<&'a str, &'a [Tok]>,
    cache: HashMap<String, LayerResult>,
    pub conn: Option<Rc<Conn>>,
    /// Per net, after recognition: the path facts `PATHCHK` selects on.
    pub paths: Option<Rc<Paths>>,
    /// Names a rule check defines for itself (`name = expression` inside the check).
    locals: BTreeSet<String>,
    local_defs: HashMap<String, Vec<Tok>>,
    /// The nets the last `PATHCHK` evaluated selected.
    pub last_pathchk: Option<BTreeSet<usize>>,
    stack: Vec<String>,
}

/// What `PATHCHK` reads per net: a path to a power net, to a ground net, to a labelled net, through the
/// source-drain of MOS devices and the terminals of resistors; and whether any device pin is on the net.
#[derive(Debug, Clone, Default)]
pub struct Paths {
    pub power: Vec<bool>,
    pub ground: Vec<bool>,
    pub labeled: Vec<bool>,
    pub on_device: Vec<bool>,
}

fn up(t: Option<&Tok>) -> String {
    match t {
        Some(Tok::Word(w)) => w.to_ascii_uppercase(),
        _ => String::new(),
    }
}

/// `?` matches any run of characters (Calibre name patterns); otherwise an exact, case-sensitive match.
pub fn name_matches(pattern: &str, name: &str) -> bool {
    fn go(p: &[u8], n: &[u8]) -> bool {
        match p.split_first() {
            None => n.is_empty(),
            Some((b'?', rest)) => (0..=n.len()).any(|k| go(rest, &n[k..])),
            Some((c, rest)) => n.first() == Some(c) && go(rest, &n[1..]),
        }
    }
    go(pattern.as_bytes(), name.as_bytes())
}

const BINARY: &[&[&str]] = &[
    &["NOT", "INTERACT"],
    &["NOT", "INSIDE"],
    &["NOT", "OUTSIDE"],
    &["NOT", "ENCLOSE"],
    &["NOT", "TOUCH"],
    &["NOT", "NET"],
    &["WITH", "TEXT"],
    &["AND"],
    &["OR"],
    &["NOT"],
    &["XOR"],
    &["INTERACT"],
    &["INSIDE"],
    &["OUTSIDE"],
    &["ENCLOSE"],
    &["TOUCH"],
    &["HOLES"],
];

const PREFIX: &[&str] = &["OR", "AND", "COPY", "SIZE", "EXTENTS", "EXTENT", "HOLES", "DONUT", "AREA", "NET", "PATHCHK"];

impl<'a> Eval<'a> {
    pub fn new(deck: &'a LvsDeck, lay: &'a Layout) -> Eval<'a> {
        let defs = deck.defs.iter().map(|(n, t, _)| (n.as_str(), t.as_slice())).collect();
        Eval { deck, lay, defs, cache: HashMap::new(), conn: None, paths: None, locals: BTreeSet::new(), local_defs: HashMap::new(), last_pathchk: None, stack: Vec::new() }
    }

    fn is_layer(&self, w: &str) -> bool {
        self.defs.contains_key(w) || self.deck.layers.contains_key(w) || w == "BULK" || self.locals.contains(w)
    }

    /// Evaluate a layer expression (a rule check's statement).
    pub fn eval_toks(&mut self, t: &[Tok]) -> Result<Tiles, String> {
        let mut i = 0;
        let v = self.expr(t, &mut i)?;
        if i < t.len() {
            return Err(format!("form not evaluated: `{}`", toks_text(&t[i..])));
        }
        Ok(v)
    }

    /// Define a name for the current rule check only.
    pub fn set_local(&mut self, name: &str, def: &[Tok], v: Result<Tiles, String>) {
        self.locals.insert(name.to_string());
        self.local_defs.insert(name.to_string(), def.to_vec());
        self.cache.insert(name.to_string(), v.map(Rc::new));
    }

    /// Forget the current rule check's own names.
    pub fn clear_locals(&mut self) {
        self.local_defs.clear();
        for n in std::mem::take(&mut self.locals) {
            self.cache.remove(&n);
        }
    }

    /// The connected layer whose nets a layer expression carries: its first (leftmost) layer operand, followed
    /// through definitions until a layer in the connectivity is reached.
    fn net_source(&self, t: &[Tok], depth: usize) -> Option<String> {
        let conn = self.conn.as_ref()?;
        let w = t.iter().find_map(|x| match x {
            Tok::Word(w) if self.is_layer(w) => Some(w.as_str()),
            _ => None,
        })?;
        if conn.layers.contains_key(w) {
            return Some(w.to_string());
        }
        match self.local_defs.get(w).map(|v| v.as_slice()).or_else(|| self.defs.get(w).copied()) {
            Some(d) if depth < 64 => self.net_source(d, depth + 1),
            _ => None,
        }
    }

    /// A drawn layer: the shapes of every (layer, datatype) its layer numbers read.
    fn drawn(&self, name: &str) -> Tiles {
        let mut v = Vec::new();
        for n in &self.deck.layers[name] {
            match self.deck.map_shapes.get(n) {
                Some(pairs) => {
                    for p in pairs {
                        if let Some(s) = self.lay.shapes.get(p) {
                            v.extend_from_slice(s);
                        }
                    }
                }
                // no LAYER MAP for the number: it reads that GDS layer, every datatype
                None => {
                    for ((l, _), s) in &self.lay.shapes {
                        if *l as u32 == *n {
                            v.extend_from_slice(s);
                        }
                    }
                }
            }
        }
        region::merge(&v)
    }

    /// The deck's texts at the top level, with the deck layer each is read as.
    pub fn texts(&self) -> Vec<(String, i32, i32, String)> {
        let mut out = Vec::new();
        for (name, nums) in &self.deck.layers {
            for n in nums {
                let pairs: Vec<(i32, i32)> = match self.deck.map_texts.get(n) {
                    Some(p) => p.clone(),
                    None if !self.deck.map_shapes.contains_key(n) => {
                        self.lay.texts.iter().filter(|t| t.0 as u32 == *n).map(|t| (t.0, t.1)).collect()
                    }
                    None => Vec::new(),
                };
                for (l, t, x, y, s) in &self.lay.texts {
                    if pairs.contains(&(*l, *t)) {
                        out.push((name.clone(), *x, *y, s.clone()));
                    }
                }
            }
        }
        out
    }

    /// A layer by name: drawn, derived, or a NOT EVALUATED reason.
    pub fn layer(&mut self, name: &str) -> LayerResult {
        if let Some(r) = self.cache.get(name) {
            return r.clone();
        }
        if self.stack.iter().any(|s| s == name) {
            return Err(format!("layer {name} is defined in terms of itself"));
        }
        let r = if let Some(toks) = self.defs.get(name).copied() {
            self.stack.push(name.to_string());
            let mut i = 0;
            let r = self.expr(toks, &mut i).and_then(|v| {
                if i < toks.len() {
                    Err(format!("form not evaluated: `{}` (from `{}`)", toks_text(&toks[i..]), toks_text(toks)))
                } else {
                    Ok(v)
                }
            });
            self.stack.pop();
            r.map(Rc::new).map_err(|e| if e.starts_with(name) { e } else { format!("{name}: {e}") })
        } else if self.deck.layers.contains_key(name) {
            Ok(Rc::new(self.drawn(name)))
        } else if name == "BULK" {
            Ok(Rc::new(self.lay.extent.into_iter().collect()))
        } else {
            Err(format!("layer {name} is not defined by the deck"))
        };
        // NET layers depend on connectivity: not kept before it exists
        if self.conn.is_some() || !matches!(&r, Err(e) if e.contains("before connectivity")) {
            self.cache.insert(name.to_string(), r.clone());
        }
        r
    }

    fn expr(&mut self, t: &[Tok], i: &mut usize) -> Result<Tiles, String> {
        let start = *i;
        let mut acc = self.operand(t, i)?;
        loop {
            if *i >= t.len() || t[*i] == Tok::Close {
                return Ok(acc);
            }
            let Some(phrase) = BINARY.iter().find(|p| p.iter().enumerate().all(|(k, w)| up(t.get(*i + k)) == *w)) else {
                return Err(format!("form not evaluated: `{}`", toks_text(&t[*i..])));
            };
            *i += phrase.len();
            let op = phrase.join(" ");
            acc = match op.as_str() {
                "HOLES" => holes(&acc),
                "WITH TEXT" => {
                    let s = match t.get(*i) {
                        Some(Tok::Str(s)) => s.clone(),
                        Some(Tok::Word(w)) => w.clone(),
                        _ => return Err("WITH TEXT without a string".into()),
                    };
                    *i += 1;
                    let texts = self.texts();
                    region::polygons(&acc).into_iter().filter(|p| texts.iter().any(|(_, x, y, n)| n == &s && region::holds_point(p, *x, *y))).flatten().collect()
                }
                "NOT NET" => {
                    let names = self.net_names(t, i);
                    let src = self.net_source(&t[start..], 0);
                    self.net_select(&acc, src.as_deref(), &names, false)?
                }
                _ => {
                    let b = self.operand(t, i)?;
                    let constraint = constraint(t, i);
                    binary(&op, &acc, &b, &constraint)?
                }
            };
        }
    }

    /// Names after `NET L`: quoted names, a VARIABLE holding names, or LVS_POWER_NAME / LVS_GROUND_NAME.
    fn net_names(&self, t: &[Tok], i: &mut usize) -> Vec<String> {
        let mut out = Vec::new();
        while let Some(tok) = t.get(*i) {
            match tok {
                Tok::Str(s) => out.push(s.clone()),
                Tok::Word(w) if w.eq_ignore_ascii_case("LVS_POWER_NAME") => out.extend(self.deck.power_names.iter().cloned()),
                Tok::Word(w) if w.eq_ignore_ascii_case("LVS_GROUND_NAME") => out.extend(self.deck.ground_names.iter().cloned()),
                Tok::Word(w) => match self.deck.variables.get(w) {
                    Some(crate::lvs_deck::VarValue::Names(n)) => out.extend(n.iter().cloned()),
                    _ => break,
                },
                _ => break,
            }
            *i += 1;
        }
        out
    }

    /// Polygons of `a` on (or, `on == false`, not on) a net whose name matches one of `names`.
    /// A derived layer carries the nets of its source layer (see [`Eval::net_source`]): each polygon takes the
    /// net of the source-layer polygon it lies on.
    fn net_select(&self, a: &[Rect], src: Option<&str>, names: &[String], on: bool) -> Result<Tiles, String> {
        let Some(conn) = &self.conn else {
            return Err("NET selects by net name: not evaluated before connectivity".into());
        };
        let Some((polys, nets)) = src.and_then(|l| conn.layers.get(l)) else {
            return Err("NET on a layer that carries no connectivity".into());
        };
        let mut out = Vec::new();
        for p in region::polygons(a) {
            let net = polys.iter().position(|q| region::overlaps(q, &p)).map(|k| nets[k]);
            let hit = net.and_then(|n| conn.names[n].as_ref()).is_some_and(|nm| names.iter().any(|pat| name_matches(pat, nm)));
            if hit == on {
                out.extend(p);
            }
        }
        Ok(out)
    }

    fn operand(&mut self, t: &[Tok], i: &mut usize) -> Result<Tiles, String> {
        match t.get(*i) {
            Some(Tok::Open) => {
                *i += 1;
                let v = self.expr(t, i)?;
                if t.get(*i) != Some(&Tok::Close) {
                    return Err(format!("form not evaluated: `{}`", toks_text(&t[(*i).min(t.len())..])));
                }
                *i += 1;
                Ok(v)
            }
            Some(Tok::Word(w)) if !self.is_layer(w) && PREFIX.contains(&w.to_ascii_uppercase().as_str()) => {
                let op = w.to_ascii_uppercase();
                *i += 1;
                self.prefix(&op, t, i)
            }
            Some(Tok::Word(w)) if self.is_layer(w) => {
                *i += 1;
                let w = w.clone();
                self.layer(&w).map(|r| (*r).clone())
            }
            Some(Tok::Word(w)) => Err(format!("form not evaluated: `{}` (`{w}` is not a layer or an operation evaluated here)", toks_text(&t[*i..]))),
            _ => Err(format!("form not evaluated: `{}`", toks_text(&t[(*i).min(t.len())..]))),
        }
    }

    fn number(&self, t: &[Tok], i: &mut usize) -> Option<f64> {
        let neg = matches!(t.get(*i), Some(Tok::Sym(s)) if s == "-");
        if neg {
            *i += 1;
        }
        let v = match t.get(*i) {
            Some(Tok::Num(v)) => Some(*v),
            Some(Tok::Word(w)) => self.deck.num(w),
            _ => None,
        }?;
        *i += 1;
        Some(if neg { -v } else { v })
    }

    /// `PATHCHK [!]POWER|GROUND|LABELED [&& ...] [NOFLOAT]`: the nets meeting every term, as the union of their
    /// polygons on every connected layer; the selected nets are kept in `last_pathchk` (results count nodes). `NOFLOAT` leaves
    /// out nets no device pin is on. `||`, `PORTS ALSO` and a trailing layer are refused by name.
    pub fn pathchk(&mut self, t: &[Tok], i: &mut usize) -> Result<Tiles, String> {
        let (Some(conn), Some(paths)) = (self.conn.clone(), self.paths.clone()) else {
            return Err("PATHCHK: not evaluated before device recognition".into());
        };
        let mut terms: Vec<(bool, String)> = Vec::new();
        let mut nofloat = false;
        loop {
            let neg = matches!(t.get(*i), Some(Tok::Sym(s)) if s == "!");
            if neg {
                *i += 1;
            }
            match up(t.get(*i)).as_str() {
                w @ ("POWER" | "GROUND" | "LABELED") => terms.push((neg, w.to_string())),
                _ => return Err(format!("form not evaluated: PATHCHK `{}`", toks_text(&t[(*i).min(t.len())..]))),
            }
            *i += 1;
            match t.get(*i) {
                Some(Tok::Sym(s)) if s == "&&" => *i += 1,
                Some(Tok::Word(w)) if w.eq_ignore_ascii_case("NOFLOAT") => {
                    nofloat = true;
                    *i += 1;
                    break;
                }
                _ => break,
            }
        }
        if *i < t.len() && t[*i] != Tok::Close {
            return Err(format!("form not evaluated: PATHCHK ... `{}`", toks_text(&t[*i..])));
        }
        let pick = |n: usize| {
            (!nofloat || paths.on_device[n])
                && terms.iter().all(|(neg, w)| {
                    let v = match w.as_str() {
                        "POWER" => paths.power[n],
                        "GROUND" => paths.ground[n],
                        _ => paths.labeled[n],
                    };
                    v != *neg
                })
        };
        let mut out = Vec::new();
        let mut layers: Vec<&String> = conn.layers.keys().collect();
        layers.sort();
        for l in layers {
            let (polys, nets) = &conn.layers[l];
            for (p, n) in polys.iter().zip(nets) {
                if pick(*n) {
                    out.extend_from_slice(p);
                }
            }
        }
        self.last_pathchk = Some((0..conn.nnets).filter(|n| pick(*n)).collect());
        Ok(region::merge(&out))
    }

    fn prefix(&mut self, op: &str, t: &[Tok], i: &mut usize) -> Result<Tiles, String> {
        match op {
            "OR" | "AND" => {
                let mut parts = Vec::new();
                while matches!(t.get(*i), Some(Tok::Open)) || matches!(t.get(*i), Some(Tok::Word(w)) if self.is_layer(w)) {
                    parts.push(self.operand(t, i)?);
                }
                if parts.len() < 2 {
                    return Err(format!("form not evaluated: prefix {op} with {} operand(s)", parts.len()));
                }
                let mut acc = parts[0].clone();
                for p in &parts[1..] {
                    acc = if op == "OR" { region::or(&acc, p) } else { region::and(&acc, p) };
                }
                Ok(acc)
            }
            "COPY" => self.operand(t, i),
            "EXTENT" => Ok(self.lay.extent.into_iter().collect()),
            "EXTENTS" => {
                let a = self.operand(t, i)?;
                Ok(region::merge(&region::polygons(&a).iter().filter_map(|p| region::bbox(p)).collect::<Vec<_>>()))
            }
            "HOLES" => {
                let a = self.operand(t, i)?;
                if up(t.get(*i)) == "INNER" {
                    return Err("form not evaluated: HOLES L INNER".into());
                }
                Ok(holes(&a))
            }
            "DONUT" => {
                let a = self.operand(t, i)?;
                Ok(region::polygons(&a).into_iter().filter(|p| !region::holes(p).is_empty()).flatten().collect())
            }
            "SIZE" => {
                let a = self.operand(t, i)?;
                if up(t.get(*i)) != "BY" {
                    return Err("form not evaluated: SIZE L without BY".into());
                }
                *i += 1;
                let d = self.number(t, i).ok_or("form not evaluated: SIZE L BY with no number")?;
                let dd = (d * self.lay.per_um).round() as i32;
                match (up(t.get(*i)).as_str(), up(t.get(*i + 1)).as_str()) {
                    ("INSIDE", "OF") => {
                        *i += 2;
                        let within = self.operand(t, i)?;
                        if !up(t.get(*i)).is_empty() && t.get(*i) != Some(&Tok::Close) {
                            return Err(format!("form not evaluated: SIZE L BY n INSIDE OF L {}", toks_text(&t[*i..])));
                        }
                        if dd < 0 {
                            return Err("form not evaluated: SIZE L BY negative INSIDE OF L".into());
                        }
                        let mut g = region::and(&a, &within);
                        for _ in 0..dd {
                            g = region::and(&region::sized(&g, 1), &within);
                        }
                        Ok(g)
                    }
                    ("", _) => Ok(region::sized(&a, dd)),
                    (w, _) => Err(format!("form not evaluated: SIZE L BY n {w}")),
                }
            }
            "AREA" => {
                let a = self.operand(t, i)?;
                let c = constraint(t, i);
                if c.is_empty() {
                    return Err("form not evaluated: AREA L without a constraint".into());
                }
                let um2 = self.lay.per_um * self.lay.per_um;
                Ok(region::polygons(&a).into_iter().filter(|p| meets(&c, region::area(p) as f64 / um2)).flatten().collect())
            }
            "NET" => {
                let src = self.net_source(&t[*i..], 0);
                let a = self.operand(t, i)?;
                let names = self.net_names(t, i);
                self.net_select(&a, src.as_deref(), &names, true)
            }
            "PATHCHK" => self.pathchk(t, i),
            _ => Err(format!("form not evaluated: {op}")),
        }
    }
}

/// A constraint `cmp n [cmp n]` after an operation.
fn constraint(t: &[Tok], i: &mut usize) -> Vec<(String, f64)> {
    let mut out = Vec::new();
    while let (Some(Tok::Sym(c)), Some(Tok::Num(v))) = (t.get(*i), t.get(*i + 1)) {
        if !["==", "!=", "<", "<=", ">", ">="].contains(&c.as_str()) {
            break;
        }
        out.push((c.clone(), *v));
        *i += 2;
    }
    out
}

fn meets(c: &[(String, f64)], v: f64) -> bool {
    let eps = 1e-9 * v.abs().max(1.0);
    c.iter().all(|(op, n)| match op.as_str() {
        "==" => (v - n).abs() <= eps,
        "!=" => (v - n).abs() > eps,
        "<" => v < n - eps,
        "<=" => v <= n + eps,
        ">" => v > n + eps,
        _ => v >= n - eps,
    })
}

fn holes(a: &[Rect]) -> Tiles {
    region::merge(&region::polygons(a).iter().flat_map(|p| region::holes(p).into_iter().flatten()).collect::<Vec<_>>())
}

/// The binary layer operations.
fn binary(op: &str, a: &[Rect], b: &[Rect], c: &[(String, f64)]) -> Result<Tiles, String> {
    if !c.is_empty() && op != "INTERACT" && op != "NOT INTERACT" {
        return Err(format!("form not evaluated: L {op} L with a count constraint"));
    }
    let select = |keep: &dyn Fn(&Tiles, &[Tiles]) -> bool| -> Tiles {
        let bp = region::polygons(b);
        region::polygons(a).into_iter().filter(|p| keep(p, &bp)).flatten().collect()
    };
    Ok(match op {
        "AND" => region::and(a, b),
        "OR" => region::or(a, b),
        "NOT" => region::not(a, b),
        "XOR" => region::xor(a, b),
        "INTERACT" | "NOT INTERACT" => {
            let want = op == "INTERACT";
            select(&|p, bp| {
                let n = bp.iter().filter(|q| region::touches(p, q)).count();
                let hit = if c.is_empty() { n > 0 } else { n > 0 && meets(c, n as f64) };
                hit == want
            })
        }
        "INSIDE" => select(&|p, _| region::covered_by(p, b)),
        "NOT INSIDE" => select(&|p, _| !region::covered_by(p, b)),
        "OUTSIDE" => select(&|p, _| !region::overlaps(p, b)),
        "NOT OUTSIDE" => select(&|p, _| region::overlaps(p, b)),
        "ENCLOSE" => select(&|p, bp| bp.iter().any(|q| region::covered_by(q, p))),
        "NOT ENCLOSE" => select(&|p, bp| !bp.iter().any(|q| region::covered_by(q, p))),
        "TOUCH" => select(&|p, _| region::touches(p, b) && !region::overlaps(p, b)),
        "NOT TOUCH" => select(&|p, _| !(region::touches(p, b) && !region::overlaps(p, b))),
        _ => return Err(format!("form not evaluated: L {op} L")),
    })
}

struct Uf(Vec<usize>);
impl Uf {
    fn find(&mut self, x: usize) -> usize {
        let mut r = x;
        while self.0[r] != r {
            r = self.0[r];
        }
        self.0[x] = r;
        r
    }
    fn union(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            self.0[a.max(b)] = a.min(b);
        }
    }
}

/// Stage 3: nets of the connected layers, names from attached texts, ports from port text layers.
pub fn connectivity(ev: &mut Eval) -> Conn {
    let deck = ev.deck;
    let mut conn = Conn::default();
    // the layers the connectivity names, in statement order
    let mut names: Vec<String> = Vec::new();
    let add = |n: &str, names: &mut Vec<String>| {
        if !names.iter().any(|x| x == n) {
            names.push(n.to_string());
        }
    };
    for c in &deck.connects {
        add(&c.a, &mut names);
        add(&c.b, &mut names);
    }
    for (_, l) in &deck.attach {
        add(l, &mut names);
    }
    let mut node_base: HashMap<String, usize> = HashMap::new();
    let mut polys_of: HashMap<String, Vec<Tiles>> = HashMap::new();
    let mut n = 0usize;
    for l in &names {
        match ev.layer(l) {
            Ok(t) => {
                let p = region::polygons(&t);
                node_base.insert(l.clone(), n);
                n += p.len();
                polys_of.insert(l.clone(), p);
            }
            Err(e) => conn.problems.push(format!("connectivity layer NOT EVALUATED: {e}")),
        }
    }
    let mut uf = Uf((0..n).collect());
    let node = |l: &str, k: usize| node_base[l] + k;
    // hard connections
    for c in deck.connects.iter().filter(|c| !c.soft) {
        let (Some(pa), Some(pb)) = (polys_of.get(&c.a), polys_of.get(&c.b)) else {
            conn.problems.push(format!("{}:{} CONNECT {} {} not run (a layer not evaluated)", c.at.0, c.at.1, c.a, c.b));
            continue;
        };
        match &c.by {
            None => {
                for (i, p) in pa.iter().enumerate() {
                    for (j, q) in pb.iter().enumerate() {
                        if region::touches(p, q) {
                            uf.union(node(&c.a, i), node(&c.b, j));
                        }
                    }
                }
            }
            Some(by) => {
                let cut = match ev.layer(by) {
                    Ok(t) => region::polygons(&t),
                    Err(e) => {
                        conn.problems.push(format!("{}:{} CONNECT {} {} BY {by} not run: {e}", c.at.0, c.at.1, c.a, c.b));
                        continue;
                    }
                };
                for v in &cut {
                    let ia: Vec<usize> = pa.iter().enumerate().filter(|(_, p)| region::overlaps(p, v)).map(|(i, _)| i).collect();
                    let ib: Vec<usize> = pb.iter().enumerate().filter(|(_, q)| region::overlaps(q, v)).map(|(j, _)| j).collect();
                    if let (Some(&i0), false) = (ia.first(), ib.is_empty()) {
                        for &i in &ia {
                            uf.union(node(&c.a, i0), node(&c.a, i));
                        }
                        for &j in &ib {
                            uf.union(node(&c.a, i0), node(&c.b, j));
                        }
                    }
                }
            }
        }
    }
    // soft connections: each lower polygon takes the upper net with the most contacts
    let hard_layers: BTreeSet<&str> = deck.connects.iter().filter(|c| !c.soft).flat_map(|c| [c.a.as_str(), c.b.as_str()]).collect();
    let mut soft: BTreeMap<(String, usize), BTreeMap<usize, usize>> = BTreeMap::new();
    for c in deck.connects.iter().filter(|c| c.soft) {
        let (Some(pu), Some(pl)) = (polys_of.get(&c.a), polys_of.get(&c.b)) else {
            conn.problems.push(format!("{}:{} SCONNECT {} {} not run (a layer not evaluated)", c.at.0, c.at.1, c.a, c.b));
            continue;
        };
        if hard_layers.contains(c.b.as_str()) {
            conn.problems.push(format!("{}:{} SCONNECT lower layer {} is also hard-connected: soft connection not run", c.at.0, c.at.1, c.b));
            continue;
        }
        let cut = match &c.by {
            Some(by) => match ev.layer(by) {
                Ok(t) => Some(region::polygons(&t)),
                Err(e) => {
                    conn.problems.push(format!("{}:{} SCONNECT {} {} BY {by} not run: {e}", c.at.0, c.at.1, c.a, c.b));
                    continue;
                }
            },
            None => None,
        };
        for (j, q) in pl.iter().enumerate() {
            for (i, p) in pu.iter().enumerate() {
                let contacts = match &cut {
                    None => usize::from(region::touches(p, q)),
                    Some(v) => v.iter().filter(|v| region::overlaps(v, p) && region::overlaps(v, q)).count(),
                };
                if contacts > 0 {
                    let root = uf.find(node(&c.a, i));
                    *soft.entry((c.b.clone(), j)).or_default().entry(root).or_default() += contacts;
                }
            }
        }
    }
    for ((l, j), by_net) in &soft {
        let best = by_net.iter().max_by_key(|(net, count)| (**count, std::cmp::Reverse(**net))).map(|(n, _)| *n);
        if by_net.len() > 1 {
            conn.problems.push(format!("SOFTCHK: {l} polygon {j} is reached from {} upper nets; it takes the one with the most contacts", by_net.len()));
        }
        if let Some(b) = best {
            uf.union(b, node(l, *j));
        }
    }
    // dense net numbers in node order
    let mut net_of_root: HashMap<usize, usize> = HashMap::new();
    let mut net = vec![0usize; n];
    for (k, slot) in net.iter_mut().enumerate() {
        let r = uf.find(k);
        let next = net_of_root.len();
        *slot = *net_of_root.entry(r).or_insert(next);
    }
    conn.nnets = net_of_root.len();
    conn.names = vec![None; conn.nnets];
    for l in &names {
        if let Some(p) = polys_of.remove(l) {
            let b = node_base[l];
            let nets = (0..p.len()).map(|k| net[b + k]).collect();
            conn.layers.insert(l.clone(), (p, nets));
        }
    }
    // labels: TEXT LAYER t ATTACH t layer, top-level texts only (TEXT DEPTH 0)
    let texts = ev.texts();
    let mut labels: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
    for (tl, al) in &deck.attach {
        for (layer, x, y, s) in texts.iter().filter(|t| &t.0 == tl) {
            let at = conn.layers.get(al).and_then(|(polys, nets)| polys.iter().position(|p| region::holds_point(p, *x, *y)).map(|k| nets[k]));
            match at {
                Some(nt) => {
                    labels.entry(nt).or_default().insert(s.clone());
                    if deck.port_text.iter().any(|p| p == layer) && !conn.ports.contains(s) {
                        conn.ports.push(s.clone());
                    }
                }
                None if conn.layers.contains_key(al) => {}
                None => conn.problems.push(format!("text {s:?} on {tl}: attach layer {al} not evaluated")),
            }
        }
    }
    for (nt, set) in labels {
        let mut it = set.into_iter();
        conn.names[nt] = it.next();
        let rest: Vec<String> = it.collect();
        if !rest.is_empty() {
            conn.problems.push(format!("net {} also labelled {}: the names are shorted together", conn.names[nt].clone().unwrap_or_default(), rest.join(", ")));
        }
    }
    conn.ports.sort();
    conn
}

/// One extracted device.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub stmt: usize,
    pub device: Device,
    /// The net of each node (`None` for a pin on no connected shape).
    pub nets: Vec<Option<usize>>,
    /// Declared properties with no value, and why.
    pub refused: BTreeMap<String, String>,
}

/// Device statements that did not run, and seed polygons that formed no device.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Recognised {
    pub found: Vec<Found>,
    pub not_run: Vec<String>,
    pub bad: Vec<String>,
}

struct DevGeom<'a> {
    seed_name: &'a str,
    seed: Tiles,
    pins: HashMap<String, Vec<Tiles>>,
    aux: HashMap<String, Vec<Tiles>>,
    db_unit: f64,
}

impl crate::deck_props::PropGeom for DevGeom<'_> {
    fn shapes(&self, l: &str) -> Result<Vec<Tiles>, String> {
        if l == self.seed_name {
            return Ok(vec![self.seed.clone()]);
        }
        if let Some(p) = self.pins.get(l).or_else(|| self.aux.get(l)) {
            return Ok(p.clone());
        }
        Err(format!("layer {l} is not the seed, a pin layer or an auxiliary layer of the device"))
    }
    fn db_unit(&self) -> f64 {
        self.db_unit
    }
}

/// The netlist element letter of a DEVICE statement.
pub fn kind_of(deck: &LvsDeck, d: &DeviceStmt) -> char {
    match deck.family(d) {
        // NETLIST ELEMENT X: the device is written as a subcircuit call
        _ if d.netlist.windows(2).any(|w| w[0].eq_ignore_ascii_case("ELEMENT") && w[1].eq_ignore_ascii_case("X")) => 'X',
        "mos" => 'M',
        "diode" if d.element.eq_ignore_ascii_case("D") => 'D',
        "bjt" => 'Q',
        "resistor" => 'R',
        "capacitor" if d.element.eq_ignore_ascii_case("C") => 'C',
        _ => 'X',
    }
}

/// Stage 4: every DEVICE statement in deck order.
pub fn recognise(ev: &mut Eval, conn: &Conn) -> Recognised {
    let deck = ev.deck;
    let mut out = Recognised::default();
    for (si, d) in deck.devices.iter().enumerate() {
        let here = format!("{}:{} DEVICE {}", d.at.0.rsplit('/').next().unwrap_or(&d.at.0), d.at.1, d.type_name());
        let seed = match ev.layer(&d.seed) {
            Ok(s) => s,
            Err(e) => {
                out.not_run.push(format!("{here}: seed NOT EVALUATED: {e}"));
                continue;
            }
        };
        let seeds = region::polygons(&seed);
        if seeds.is_empty() {
            continue;
        }
        // every pin and auxiliary layer must evaluate before any seed polygon can form a device
        let mut layer_polys: HashMap<String, Vec<Tiles>> = HashMap::new();
        let mut failed = None;
        for l in d.pins.iter().map(|(l, _)| l).chain(d.aux.iter()) {
            if l == &d.seed || layer_polys.contains_key(l) {
                continue;
            }
            match ev.layer(l) {
                Ok(t) => {
                    layer_polys.insert(l.clone(), region::polygons(&t));
                }
                Err(e) => {
                    failed = Some(format!("{here}: layer NOT EVALUATED: {e}"));
                    break;
                }
            }
        }
        if let Some(f) = failed {
            out.not_run.push(f);
            continue;
        }
        let block = deck.property_block(d);
        for (k, s) in seeds.iter().enumerate() {
            match device_at(deck, conn, d, s, &layer_polys, &block, ev.lay.db_unit) {
                Ok((pins, props)) => {
                    let kind = kind_of(deck, d);
                    let (nodes, nets) = pins.into_iter().unzip();
                    out.found.push(Found {
                        stmt: si,
                        nets,
                        device: Device { kind, name: format!("{kind}{}", out.found.len()), nodes, model: d.type_name().to_string(), params: props.values },
                        refused: props.refused,
                    });
                }
                Err(e) => out.bad.push(format!("{here} seed polygon {k}: {e}")),
            }
        }
    }
    out
}

/// One device at one seed polygon: its pin nets (in the netlist order of its kind) and its properties.
/// A pin's net: its name, and its id (`None` when the pin is on no connected shape).
type PinNet = (String, Option<usize>);

fn device_at(
    deck: &LvsDeck,
    conn: &Conn,
    d: &DeviceStmt,
    s: &Tiles,
    layer_polys: &HashMap<String, Vec<Tiles>>,
    block: &Option<Vec<Tok>>,
    db_unit: f64,
) -> Result<(Vec<PinNet>, crate::deck_props::PropValues), String> {
    let net_of = |l: &str, p: &Tiles| -> PinNet {
        match conn.net_at(l, p) {
            Some(n) => (conn.net_name(n), Some(n)),
            None => (format!("{l}:floating"), None),
        }
    };
    let mut pin_nets: Vec<(Option<String>, PinNet)> = Vec::new();
    let mut pin_shapes: HashMap<String, Vec<Tiles>> = HashMap::new();
    let mut seen: Vec<&str> = Vec::new();
    for (l, _) in &d.pins {
        if seen.contains(&l.as_str()) {
            continue;
        }
        seen.push(l);
        let names: Vec<Option<String>> = d.pins.iter().filter(|(x, _)| x == l).map(|(_, n)| n.clone()).collect();
        if l == &d.seed {
            let net = net_of(l, s);
            pin_shapes.insert(l.clone(), vec![s.clone()]);
            pin_nets.extend(names.into_iter().map(|n| (n, net.clone())));
            continue;
        }
        let cand: Vec<Tiles> = layer_polys[l].iter().filter(|p| region::touches(p, s)).cloned().collect();
        let k = names.len();
        let nets: Vec<PinNet> = if cand.len() == k {
            cand.iter().map(|p| net_of(l, p)).collect()
        } else if cand.len() > k {
            // more shapes than pins: they must fall on exactly as many nets as there are pins
            let mut by: Vec<PinNet> = Vec::new();
            for p in &cand {
                let n = net_of(l, p);
                if !by.contains(&n) {
                    by.push(n);
                }
            }
            if by.len() != k {
                return Err(format!("pin layer {l}: {} shapes on {} nets for {k} pin(s)", cand.len(), by.len()));
            }
            by
        } else {
            return Err(format!("pin layer {l}: {} shape(s) for {k} pin(s)", cand.len()));
        };
        pin_shapes.insert(l.clone(), cand);
        pin_nets.extend(names.into_iter().zip(nets));
    }
    // the netlist order of the element: MOS d g s b; otherwise the deck's pin order
    let nodes: Vec<PinNet> = if matches!(deck.family(d), "mos") {
        let get = |want: &str| pin_nets.iter().find(|(n, _)| n.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(want))).map(|(_, v)| v.clone());
        match (get("D"), get("G"), get("S"), get("B")) {
            (Some(dn), Some(g), Some(sn), Some(b)) => vec![dn, g, sn, b],
            _ => return Err("MOS without pins named D, G, S and B".into()),
        }
    } else {
        pin_nets.into_iter().map(|(_, v)| v).collect()
    };
    let aux: HashMap<String, Vec<Tiles>> =
        d.aux.iter().map(|l| (l.clone(), layer_polys[l].iter().filter(|p| region::touches(p, s)).cloned().collect())).collect();
    let geom = DevGeom { seed_name: &d.seed, seed: s.clone(), pins: pin_shapes, aux, db_unit };
    let props = match block {
        Some(b) => crate::deck_props::evaluate(b, &|n| deck.num(n), &geom),
        None => Default::default(),
    };
    Ok((nodes, props))
}

/// The devices `LVS FILTER element(model) OPEN` removes.
fn filtered(deck: &LvsDeck, model: &str) -> bool {
    deck.lvs_options.iter().any(|o| {
        let w: Vec<&str> = o.split_whitespace().collect();
        // LVS FILTER D ( model ) OPEN
        w.len() == 7 && w[1] == "FILTER" && w[3] == "(" && w[4].eq_ignore_ascii_case(model) && w[6].eq_ignore_ascii_case("OPEN")
    })
}

/// A probed layer: polygons and area, or why it was not evaluated.
pub type Probe = Result<(usize, i64), String>;

/// The whole extraction: what came out and what did not run.
pub struct Extracted {
    pub netlist: Netlist,
    pub recognised: Recognised,
    pub conn: Rc<Conn>,
    /// The deck's ERC checks (empty when the deck selects none).
    pub erc: Vec<crate::deck_erc::ErcCheck>,
    /// The probed layers: polygons and area in database units, or why not evaluated.
    pub probes: Vec<(String, Probe)>,
}

/// Stage 5: the netlist (filtered devices left out).
pub fn netlist(deck: &LvsDeck, top: &str, conn: &Conn, rec: &Recognised) -> Netlist {
    Netlist {
        name: top.to_string(),
        ports: conn.ports.clone(),
        devices: rec.found.iter().filter(|f| !filtered(deck, &f.device.model)).map(|f| f.device.clone()).collect(),
    }
}

/// Extract `lib`'s top cell under `deck`: the driver calls the stages in order.
pub fn extract(lib: &Library, top: Option<&str>, deck: &LvsDeck) -> Result<Extracted, String> {
    extract_probed(lib, top, deck, &[])
}

/// [`extract`], then the named layers evaluated and reported (a debugging aid: what a layer came to).
pub fn extract_probed(lib: &Library, top: Option<&str>, deck: &LvsDeck, probe: &[String]) -> Result<Extracted, String> {
    let lay = read_layout(lib, top)?;
    let mut ev = Eval::new(deck, &lay);
    let conn = Rc::new(connectivity(&mut ev));
    ev.conn = Some(conn.clone());
    let rec = recognise(&mut ev, &conn);
    let nl = netlist(deck, &lay.top, &conn, &rec);
    ev.paths = Some(Rc::new(crate::deck_erc::paths(&ev, &conn, &rec)));
    let erc = crate::deck_erc::run(&mut ev);
    let probes = probe.iter().map(|l| (l.clone(), ev.layer(l).map(|t| (region::polygons(&t).len(), region::area(&t))))).collect();
    Ok(Extracted { netlist: nl, recognised: rec, conn, erc, probes })
}

/// The extraction as SPICE text, with what did not run as comments.
pub fn to_spice(x: &Extracted) -> String {
    let mut s = String::new();
    for p in &x.conn.problems {
        s.push_str(&format!("* connectivity: {p}\n"));
    }
    for p in &x.recognised.not_run {
        s.push_str(&format!("* not run: {p}\n"));
    }
    for p in &x.recognised.bad {
        s.push_str(&format!("* no device: {p}\n"));
    }
    s.push_str(&format!(".subckt {} {}\n", x.netlist.name, x.netlist.ports.join(" ")));
    for d in &x.netlist.devices {
        let params: Vec<String> = d.params.iter().map(|(k, v)| format!("{k}={v:e}")).collect();
        s.push_str(&format!("{} {} {}{}{}\n", d.name, d.nodes.join(" "), d.model, if params.is_empty() { "" } else { " " }, params.join(" ")));
    }
    for f in &x.recognised.found {
        for (k, why) in &f.refused {
            s.push_str(&format!("* {} property {k} refused: {why}\n", f.device.name));
        }
    }
    for (l, r) in &x.probes {
        match r {
            Ok((n, a)) => s.push_str(&format!("* probe {l}: {n} polygon(s), area {a}\n")),
            Err(e) => s.push_str(&format!("* probe {l}: NOT EVALUATED: {e}\n")),
        }
    }
    let (mut fail, mut not_run) = (0, 0);
    for c in &x.erc {
        let what = if c.selected { "ERC" } else { "ERC diagnostic" };
        match &c.result {
            Ok(n) => {
                s.push_str(&format!("* {what} {}: {n} violation(s)\n", c.name));
                fail += usize::from(c.selected && *n > 0);
            }
            Err(e) => {
                s.push_str(&format!("* {what} {}: NOT RUN: {e}\n", c.name));
                not_run += usize::from(c.selected);
            }
        }
    }
    if !x.erc.is_empty() {
        let verdict = if fail > 0 { "FAIL" } else if not_run > 0 { "INCOMPLETE" } else { "PASS" };
        s.push_str(&format!("* ERC verdict: {verdict} (selected checks failing {fail}, not run {not_run})\n"));
    }
    s.push_str(".ends\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use vyges_layout::gds::Cell;
    use vyges_loom::deck::{statements, Line};

    fn deck(text: &str) -> LvsDeck {
        let lines: Vec<Line> = text.lines().enumerate().map(|(i, t)| Line { file: "t.lvs".into(), no: i + 1, text: t.to_string() }).collect();
        let d = LvsDeck::from_stmts(&statements(&lines).0);
        assert!(d.problems.is_empty(), "{:?}", d.problems);
        d
    }

    fn bx(layer: i16, datatype: i16, x0: i32, y0: i32, x1: i32, y1: i32) -> Element {
        Element::Boundary { layer, datatype, pts: vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0)] }
    }

    fn txt(layer: i16, texttype: i16, x: i32, y: i32, s: &str) -> Element {
        Element::Text { layer, texttype, x, y, string: s.into() }
    }

    fn lib(elements: Vec<Element>) -> Library {
        Library { cells: vec![Cell { name: "TOP".into(), elements }], ..Default::default() }
    }

    /// The layers and connectivity of a small poly resistor deck, in the foundry deck's forms: the body is
    /// poly under the salicide block, the terminals are the poly outside it, metal labels name the nets.
    const RES: &str = "LAYER MAP 30 DATATYPE 0 30\nLAYER MAP 29 DATATYPE 0 29\nLAYER MAP 50 DATATYPE 0 50\n\
LAYER MAP 61 DATATYPE 0 61\nLAYER MAP 61 TEXTTYPE 1 1061\n\
LAYER PO 30\nLAYER SAB 29\nLAYER CT 50\nLAYER M1 61\nLAYER M1T 1061\n\
rbody = PO AND SAB\nppoly = PO NOT SAB\n\
CONNECT M1 ppoly BY CT\nTEXT LAYER M1T ATTACH M1T M1\nPORT LAYER TEXT M1T\n\
VARIABLE rsh 7.5\n\
DMACRO RES_PRO seed term rs dl dw {\n[ PROPERTY W, L, MR\n W = PERIM_CO(seed, term)/2\n L = AREA(seed)/W\n SR = (L - 2*dl) * rs / (W - 2*dw)\n MR = 1 ]\n}\n\
DEVICE re_po rbody ppoly(POS) ppoly(NEG) CMACRO RES_PRO rbody ppoly rsh 0 0\n\
LVS DEVICE TYPE RESISTOR re_po\n";

    /// A 2 um x 10 um poly body between two contacted terminals: one resistor, W/L from the property block,
    /// terminals on the labelled nets in the deck's pin order.
    #[test]
    fn resistor_from_the_device_statement() {
        let d = deck(RES);
        let l = lib(vec![
            bx(30, 0, 0, 0, 14000, 2000),
            bx(29, 0, 2000, -500, 12000, 2500),
            bx(50, 0, 500, 500, 1500, 1500),
            bx(50, 0, 12500, 500, 13500, 1500),
            bx(61, 0, 0, 0, 2000, 2000),
            bx(61, 0, 12000, 0, 14000, 2000),
            txt(61, 1, 1000, 1000, "A"),
            txt(61, 1, 13000, 1000, "B"),
        ]);
        let x = extract(&l, Some("TOP"), &d).unwrap();
        assert!(x.recognised.not_run.is_empty() && x.recognised.bad.is_empty(), "{:?}", x.recognised);
        assert_eq!(x.netlist.devices.len(), 1);
        let r = &x.netlist.devices[0];
        assert_eq!((r.kind, r.model.as_str()), ('R', "re_po"));
        assert_eq!(r.nodes, vec!["A".to_string(), "B".to_string()]);
        assert!((r.params["w"] - 2e-6).abs() < 1e-15 && (r.params["l"] - 10e-6).abs() < 1e-15, "{:?}", r.params);
        assert_eq!(r.params["mr"], 1.0);
        assert_eq!(x.netlist.ports, vec!["A".to_string(), "B".to_string()]);
    }

    /// A seed layer in a form not evaluated stops its DEVICE statement, by name: no device from a guess.
    #[test]
    fn unevaluated_form_refuses_the_device() {
        let d = deck(&RES.replace("rbody = PO AND SAB", "rbody = PO COIN EDGE SAB"));
        let l = lib(vec![bx(30, 0, 0, 0, 14000, 2000), bx(29, 0, 2000, -500, 12000, 2500)]);
        let x = extract(&l, Some("TOP"), &d).unwrap();
        assert!(x.netlist.devices.is_empty());
        assert_eq!(x.recognised.not_run.len(), 1);
        assert!(x.recognised.not_run[0].contains("COIN EDGE") && x.recognised.not_run[0].contains("re_po"), "{:?}", x.recognised.not_run);
    }

    /// INTERACT needs shared area or a shared edge; a corner is not enough. INSIDE needs full cover.
    #[test]
    fn interact_inside_and_area() {
        let d = deck("LAYER A 1\nLAYER B 2\nx = A INTERACT B\ny = A INSIDE B\nz = AREA A > 50\nw = A NOT INTERACT B\nsub = BULK NOT B\n");
        let l = lib(vec![
            bx(1, 0, 0, 0, 1000, 1000),
            bx(1, 0, 3000, 0, 13000, 10000),
            bx(2, 0, 1000, 1000, 2000, 2000),
            bx(2, 0, 2900, -100, 13100, 10100),
        ]);
        let lay = read_layout(&l, Some("TOP")).unwrap();
        let mut ev = Eval::new(&d, &lay);
        assert_eq!(region::polygons(&ev.layer("x").unwrap()).len(), 1, "the corner-only pair does not interact");
        assert_eq!(region::polygons(&ev.layer("y").unwrap()).len(), 1);
        assert_eq!(region::area(&ev.layer("z").unwrap()), 100_000_000, "only the 100 um2 polygon");
        assert_eq!(region::area(&ev.layer("w").unwrap()), 1_000_000);
        // BULK spans the top cell bounding box (0..13100 x -100..10100)
        assert_eq!(region::area(&ev.layer("sub").unwrap()), 13_100 * 10_200 - 1_000_000 - 10_200 * 10_200);
    }

    /// SCONNECT: the lower polygon takes the upper net and never joins two upper nets.
    #[test]
    fn soft_connect_does_not_short_upper_nets() {
        let d = deck(
            "LAYER MAP 1 TEXTTYPE 1 101\nLAYER MAP 1 DATATYPE 0 1\nLAYER T 1\nLAYER TT 101\nLAYER W 2\n\
             SCONNECT T W\nTEXT LAYER TT ATTACH TT T\n",
        );
        let l = lib(vec![
            bx(2, 0, 0, 0, 10000, 1000),
            bx(1, 0, 0, 0, 1000, 1000),
            bx(1, 0, 9000, 0, 10000, 1000),
            txt(1, 1, 500, 500, "VSS"),
            txt(1, 1, 9500, 500, "X"),
        ]);
        let lay = read_layout(&l, Some("TOP")).unwrap();
        let mut ev = Eval::new(&d, &lay);
        let c = connectivity(&mut ev);
        let (_, nets) = &c.layers["T"];
        assert_ne!(nets[0], nets[1], "two upper nets stay apart");
        assert!(c.problems.iter().any(|p| p.starts_with("SOFTCHK")), "{:?}", c.problems);
    }

    #[test]
    fn question_mark_matches_any_run() {
        assert!(name_matches("?VDD?", "VDD"));
        assert!(name_matches("?VDD?", "AVDD_1"));
        assert!(!name_matches("?VDD?", "VSS"));
        assert!(name_matches("VSS", "VSS") && !name_matches("VSS", "vss"));
    }
}
