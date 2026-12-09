//! An LVS rule deck as written by the foundry: what an extraction and a comparison need from it.
//!
//! The deck text is read by the shared reader (`vyges_loom::deck::read_deck`: the preprocessor, the script
//! front end for decks whose first line is `#! tvf`, and the statement cutter). This module only sorts the
//! statements it returns into the parts LVS uses, each kept as written:
//!
//! - layers: `LAYER name number...` and `LAYER MAP gds DATATYPE|TEXTTYPE d number`;
//! - derived layers: `name = expression` at deck level, in deck order;
//! - connectivity: `CONNECT a b [BY c]`, `SCONNECT upper lower [BY c]`, `TEXT LAYER t ATTACH t layer`,
//!   `PORT LAYER TEXT t...`;
//! - devices: `DEVICE element[(model)] seed pin(name)... <aux>... [CMACRO m args] [NETLIST ELEMENT x] [[PROPERTY ...]]`,
//!   with the macros (`DMACRO`) that hold their property blocks;
//! - comparison options: `TRACE PROPERTY`, `LVS POWER NAME`, `LVS GROUND NAME`, `LVS REDUCE ...`,
//!   `LVS DEVICE TYPE`, `LVS FILTER`, `VARIABLE`;
//! - ERC: `ERC SELECT CHECK` lists, the rule checks they name, the bare `ERC PATHCHK` statements.
//!
//! Nothing here evaluates geometry. A statement that does not have the shape a part needs is kept in
//! `problems` with its place, never dropped.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use vyges_loom::deck::{read_deck, Stmt, Tok};

/// Where a statement came from: deck file and line.
pub type At = (String, usize);

/// A `VARIABLE` value: a number, or a list of names (the power/ground name variables).
#[derive(Debug, Clone, PartialEq)]
pub enum VarValue {
    Num(f64),
    Names(Vec<String>),
}

/// `CONNECT a b [BY c]` (`soft: false`) or `SCONNECT upper lower [BY c]` (`soft: true`).
#[derive(Debug, Clone, PartialEq)]
pub struct Connect {
    pub soft: bool,
    pub a: String,
    pub b: String,
    pub by: Option<String>,
    pub at: At,
}

/// One `DEVICE` statement, as written.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceStmt {
    /// The element name: a built-in (`MN`, `MP`, `M`, `MD`, `D`, `Q`, `R`, `C`) or a user element (`re_npo_2t`).
    pub element: String,
    /// The model in parentheses after the element, if any.
    pub model: Option<String>,
    /// The seed (recognition) layer.
    pub seed: String,
    /// Pin layers in order, each with its pin name when the deck names it.
    pub pins: Vec<(String, Option<String>)>,
    /// Auxiliary layers (`<layer>`), passed to the property computation only.
    pub aux: Vec<String>,
    /// `CMACRO name args...`: the macro holding the property block, and its arguments.
    pub cmacro: Option<(String, Vec<String>)>,
    /// An inline property block `[ PROPERTY ... ]`, as tokens (without the brackets).
    pub props: Option<Vec<Tok>>,
    /// `NETLIST ELEMENT x` / `NETLIST MODEL x`: how the device is written to the netlist.
    pub netlist: Vec<String>,
    pub at: At,
}

impl DeviceStmt {
    /// The name the comparison matches this device under: the model when written, else the element.
    pub fn type_name(&self) -> &str {
        self.model.as_deref().unwrap_or(&self.element)
    }
}

/// `TRACE PROPERTY element[(model)] source_prop layout_prop [tolerance]`.
#[derive(Debug, Clone, PartialEq)]
pub struct Trace {
    pub element: String,
    pub model: Option<String>,
    pub source: String,
    pub layout: String,
    /// The tolerance as written: a number or a `VARIABLE` name. `None`: none written (exact).
    pub tolerance: Option<String>,
    /// `ABSOLUTE` follows the tolerance: an absolute difference, not a percentage of the source value.
    pub absolute: bool,
    pub at: At,
}

/// A rule check: its name and body statements.
#[derive(Debug, Clone, PartialEq)]
pub struct RuleCheck {
    pub name: String,
    pub body: Vec<Vec<Tok>>,
    pub at: At,
}

/// Property-block functions that read what the vendor's device package computed (see [`LvsDeck::vendor_calls`]).
pub const VENDOR_CALLS: &[&str] = &["DFM_VEC_VAL", "TVF_NUM_FUN"];

/// The parts of an LVS deck.
#[derive(Debug, Clone, Default)]
pub struct LvsDeck {
    pub path: String,
    /// Problems the reader reported (script commands it could not run, unbalanced statements, ...) and
    /// statements this module could not sort, each with its place.
    pub problems: Vec<String>,
    /// `LAYER name number...`: the layer numbers each name reads.
    pub layers: BTreeMap<String, Vec<u32>>,
    /// `LAYER MAP gds DATATYPE d number`: drawn (layer, datatype) pairs read as each layer number.
    pub map_shapes: BTreeMap<u32, Vec<(i32, i32)>>,
    /// `LAYER MAP gds TEXTTYPE t number`: text (layer, texttype) pairs read as each layer number.
    pub map_texts: BTreeMap<u32, Vec<(i32, i32)>>,
    /// Derived layers `name = expression`, in deck order (a later definition of a name replaces an earlier).
    pub defs: Vec<(String, Vec<Tok>, At)>,
    pub variables: BTreeMap<String, VarValue>,
    pub connects: Vec<Connect>,
    /// `TEXT LAYER t ATTACH t layer` pairs: labels on `t` name the net of `layer` under them.
    pub attach: Vec<(String, String)>,
    /// Text layers whose top-level labels are ports (`PORT LAYER TEXT`).
    pub port_text: Vec<String>,
    pub devices: Vec<DeviceStmt>,
    /// `DMACRO name params { body }`.
    pub macros: BTreeMap<String, (Vec<String>, Vec<Vec<Tok>>)>,
    /// `CMACRO name args` at deck level (outside DEVICE statements): reduction macros and the like.
    pub cmacro_calls: Vec<(String, Vec<String>, At)>,
    pub traces: Vec<Trace>,
    pub power_names: Vec<String>,
    pub ground_names: Vec<String>,
    /// Every `LVS ...` option statement not sorted elsewhere, as text (REDUCE, FILTER, SOFTCHK, ...).
    pub lvs_options: Vec<String>,
    /// `LVS DEVICE TYPE class element`: element -> class (RESISTOR, CAPACITOR, ...).
    pub device_types: BTreeMap<String, String>,
    /// The checks the `ERC SELECT CHECK` statements name, in order.
    pub erc_select: Vec<String>,
    pub rules: Vec<RuleCheck>,
    /// The bare `ERC PATHCHK ...` statements (not rule checks), as tokens after `ERC`.
    pub erc_pathchk: Vec<Vec<Tok>>,
}

fn word(t: Option<&Tok>) -> Option<&str> {
    match t {
        Some(Tok::Word(w)) => Some(w),
        _ => None,
    }
}

fn up(t: Option<&Tok>) -> String {
    word(t).map(|w| w.to_ascii_uppercase()).unwrap_or_default()
}

/// A token as deck text (for reports and problems).
pub fn tok_text(t: &Tok) -> String {
    match t {
        Tok::Word(w) => w.clone(),
        Tok::Num(v) => format!("{v}"),
        Tok::Str(s) => format!("\"{s}\""),
        Tok::Open => "(".into(),
        Tok::Close => ")".into(),
        Tok::Sym(s) => s.clone(),
    }
}

pub fn toks_text(toks: &[Tok]) -> String {
    toks.iter().map(tok_text).collect::<Vec<_>>().join(" ")
}

fn num_u32(t: Option<&Tok>) -> Option<u32> {
    match t {
        Some(Tok::Num(v)) if *v >= 0.0 && v.fract() == 0.0 => Some(*v as u32),
        _ => None,
    }
}

/// Parse a DEVICE statement's tokens (after the `DEVICE` keyword).
fn device(toks: &[Tok], at: &At) -> Result<DeviceStmt, String> {
    let mut i = 0;
    let element = word(toks.get(i)).ok_or("no element name")?.to_string();
    i += 1;
    let mut model = None;
    if toks.get(i) == Some(&Tok::Open) {
        model = Some(word(toks.get(i + 1)).ok_or("no model name in parentheses")?.to_string());
        if toks.get(i + 2) != Some(&Tok::Close) {
            return Err("model parentheses not closed".into());
        }
        i += 3;
    }
    let seed = word(toks.get(i)).ok_or("no seed layer")?.to_string();
    i += 1;
    let mut d = DeviceStmt {
        element,
        model,
        seed,
        pins: Vec::new(),
        aux: Vec::new(),
        cmacro: None,
        props: None,
        netlist: Vec::new(),
        at: at.clone(),
    };
    while i < toks.len() {
        match &toks[i] {
            Tok::Sym(s) if s == "<" => {
                let l = word(toks.get(i + 1)).ok_or("`<` without a layer")?;
                if toks.get(i + 2) != Some(&Tok::Sym(">".into())) {
                    return Err("`<layer` without `>`".into());
                }
                d.aux.push(l.to_string());
                i += 3;
            }
            Tok::Sym(s) if s == "[" => {
                let end = toks.iter().rposition(|t| t == &Tok::Sym("]".into())).ok_or("`[` without `]`")?;
                d.props = Some(toks[i + 1..end].to_vec());
                i = end + 1;
            }
            Tok::Word(w) if w.eq_ignore_ascii_case("CMACRO") => {
                let name = word(toks.get(i + 1)).ok_or("CMACRO without a name")?.to_string();
                let mut args = Vec::new();
                let mut j = i + 2;
                while let Some(t) = toks.get(j) {
                    match t {
                        Tok::Word(w) if w.eq_ignore_ascii_case("NETLIST") => break,
                        Tok::Sym(s) if s == "[" => break,
                        _ => args.push(tok_text(t)),
                    }
                    j += 1;
                }
                d.cmacro = Some((name, args));
                i = j;
            }
            Tok::Word(w) if w.eq_ignore_ascii_case("NETLIST") => {
                let mut j = i + 1;
                while let Some(Tok::Word(w)) = toks.get(j) {
                    d.netlist.push(w.clone());
                    j += 1;
                }
                i = j;
            }
            Tok::Word(l) => {
                if toks.get(i + 1) == Some(&Tok::Open) {
                    let name = word(toks.get(i + 2)).ok_or("pin parentheses without a name")?;
                    if toks.get(i + 3) != Some(&Tok::Close) {
                        return Err(format!("pin {l}({name} not closed"));
                    }
                    d.pins.push((l.clone(), Some(name.to_string())));
                    i += 4;
                } else {
                    d.pins.push((l.clone(), None));
                    i += 1;
                }
            }
            t => return Err(format!("unexpected `{}`", tok_text(t))),
        }
    }
    let _ = at;
    Ok(d)
}

/// The names of a quoted-name list (`"?VDD?" "?POWER?"`), or a variable holding one.
fn names(toks: &[Tok]) -> Vec<String> {
    toks.iter()
        .filter_map(|t| match t {
            Tok::Str(s) => Some(s.clone()),
            Tok::Word(w) => Some(w.clone()),
            _ => None,
        })
        .collect()
}

impl LvsDeck {
    /// Read the deck at `path` (options for `$NAME` tests from `env`) and sort its statements.
    pub fn read(path: &Path, env: &HashMap<String, String>) -> std::io::Result<LvsDeck> {
        let (stmts, _un, problems) = read_deck(path, env)?;
        let mut d = LvsDeck::from_stmts(&stmts);
        d.path = path.display().to_string();
        d.problems.splice(0..0, problems);
        Ok(d)
    }

    /// Sort already-read statements (the reader's stage 2 output).
    pub fn from_stmts(stmts: &[Stmt]) -> LvsDeck {
        let mut d = LvsDeck::default();
        for st in stmts {
            match st {
                Stmt::Macro { name, params, body, .. } => {
                    d.macros.insert(name.clone(), (params.clone(), body.clone()));
                }
                Stmt::Rule { name, body, at, .. } => d.rules.push(RuleCheck { name: name.clone(), body: body.clone(), at: at.clone() }),
                Stmt::Plain { toks, at } => d.plain(toks, at),
            }
        }
        d
    }

    fn problem(&mut self, at: &At, what: String) {
        self.problems.push(format!("{}:{} {what}", at.0, at.1));
    }

    fn plain(&mut self, toks: &[Tok], at: &At) {
        let head = up(toks.first());
        // `name = expression`
        if let (Some(n), Some(Tok::Sym(e))) = (word(toks.first()), toks.get(1)) {
            if e == "=" {
                self.defs.push((n.to_string(), toks[2..].to_vec(), at.clone()));
                return;
            }
        }
        match head.as_str() {
            "LAYER" if up(toks.get(1)) == "MAP" => {
                // LAYER MAP gds DATATYPE|TEXTTYPE d number
                let (g, kind, dt, n) = (num_u32(toks.get(2)), up(toks.get(3)), num_u32(toks.get(4)), num_u32(toks.get(5)));
                match (g, kind.as_str(), dt, n) {
                    (Some(g), "DATATYPE", Some(dt), Some(n)) => self.map_shapes.entry(n).or_default().push((g as i32, dt as i32)),
                    (Some(g), "TEXTTYPE", Some(dt), Some(n)) => self.map_texts.entry(n).or_default().push((g as i32, dt as i32)),
                    _ => self.problem(at, format!("LAYER MAP form not read: {}", toks_text(toks))),
                }
            }
            "LAYER" => match word(toks.get(1)) {
                Some(n) => {
                    let nums: Vec<u32> = toks[2..].iter().filter_map(|t| num_u32(Some(t))).collect();
                    if nums.is_empty() {
                        self.problem(at, format!("LAYER without a layer number: {}", toks_text(toks)));
                    }
                    self.layers.insert(n.to_string(), nums);
                }
                None => self.problem(at, format!("LAYER form not read: {}", toks_text(toks))),
            },
            "VARIABLE" => {
                let Some(n) = word(toks.get(1)) else {
                    return self.problem(at, format!("VARIABLE without a name: {}", toks_text(toks)));
                };
                let v = match (toks.get(2), toks.get(3)) {
                    (Some(Tok::Num(v)), None) => VarValue::Num(*v),
                    (Some(Tok::Sym(m)), Some(Tok::Num(v))) if m == "-" && toks.len() == 4 => VarValue::Num(-v),
                    _ => VarValue::Names(names(&toks[2..])),
                };
                self.variables.insert(n.to_string(), v);
            }
            "CONNECT" | "SCONNECT" => {
                let soft = head == "SCONNECT";
                let (a, b) = (word(toks.get(1)), word(toks.get(2)));
                let by = match (up(toks.get(3)).as_str(), word(toks.get(4))) {
                    ("BY", Some(c)) if toks.len() == 5 => Some(Some(c.to_string())),
                    ("", None) if toks.len() == 3 => Some(None),
                    _ => None,
                };
                match (a, b, by) {
                    (Some(a), Some(b), Some(by)) => {
                        self.connects.push(Connect { soft, a: a.to_string(), b: b.to_string(), by, at: at.clone() })
                    }
                    _ => self.problem(at, format!("{head} form not read: {}", toks_text(toks))),
                }
            }
            "TEXT" if up(toks.get(1)) == "LAYER" => {
                // TEXT LAYER t [ATTACH t layer]
                match (word(toks.get(2)), up(toks.get(3)).as_str(), word(toks.get(4)), word(toks.get(5))) {
                    (Some(t), "ATTACH", Some(t2), Some(l)) if t == t2 && toks.len() == 6 => self.attach.push((t.to_string(), l.to_string())),
                    (Some(_), "", None, None) => {}
                    _ => self.problem(at, format!("TEXT LAYER form not read: {}", toks_text(toks))),
                }
            }
            "PORT" if up(toks.get(1)) == "LAYER" && up(toks.get(2)) == "TEXT" => {
                self.port_text.extend(toks[3..].iter().filter_map(|t| word(Some(t)).map(String::from)));
            }
            "DEVICE" => match device(&toks[1..], at) {
                Ok(dev) => self.devices.push(dev),
                Err(e) => self.problem(at, format!("DEVICE not read ({e}): {}", toks_text(toks))),
            },
            "CMACRO" => {
                let name = word(toks.get(1)).unwrap_or("").to_string();
                let args = toks[2..].iter().map(tok_text).collect();
                self.cmacro_calls.push((name, args, at.clone()));
            }
            "TRACE" if up(toks.get(1)) == "PROPERTY" => {
                let mut i = 2;
                let Some(element) = word(toks.get(i)) else {
                    return self.problem(at, format!("TRACE PROPERTY form not read: {}", toks_text(toks)));
                };
                i += 1;
                let mut model = None;
                if toks.get(i) == Some(&Tok::Open) {
                    model = word(toks.get(i + 1)).map(String::from);
                    i += 3;
                }
                let rest: Vec<String> = toks[i.min(toks.len())..].iter().map(tok_text).collect();
                let (tolerance, absolute) = match &rest[2.min(rest.len())..] {
                    [] => (None, false),
                    [t] => (Some(t.clone()), false),
                    [t, a] if a.eq_ignore_ascii_case("ABSOLUTE") => (Some(t.clone()), true),
                    _ => return self.problem(at, format!("TRACE PROPERTY form not read: {}", toks_text(toks))),
                };
                match rest.as_slice() {
                    [s, l, ..] => self.traces.push(Trace {
                        element: element.into(),
                        model,
                        source: s.clone(),
                        layout: l.clone(),
                        tolerance,
                        absolute,
                        at: at.clone(),
                    }),
                    _ => self.problem(at, format!("TRACE PROPERTY form not read: {}", toks_text(toks))),
                }
            }
            "LVS" => {
                let w2 = up(toks.get(1));
                let w3 = up(toks.get(2));
                match (w2.as_str(), w3.as_str()) {
                    ("POWER", "NAME") => self.power_names.extend(names(&toks[3..])),
                    ("GROUND", "NAME") => self.ground_names.extend(names(&toks[3..])),
                    ("DEVICE", "TYPE") => match (word(toks.get(3)), word(toks.get(4))) {
                        (Some(class), Some(el)) => {
                            self.device_types.insert(el.to_string(), class.to_ascii_uppercase());
                        }
                        _ => self.problem(at, format!("LVS DEVICE TYPE form not read: {}", toks_text(toks))),
                    },
                    _ => self.lvs_options.push(toks_text(toks)),
                }
            }
            "ERC" if up(toks.get(1)) == "SELECT" && up(toks.get(2)) == "CHECK" => {
                self.erc_select.extend(toks[3..].iter().filter_map(|t| word(Some(t)).map(String::from)));
            }
            "ERC" if up(toks.get(1)) == "PATHCHK" => self.erc_pathchk.push(toks[1..].to_vec()),
            _ => {}
        }
    }

    /// A variable's numeric value.
    pub fn num(&self, name: &str) -> Option<f64> {
        match self.variables.get(name) {
            Some(VarValue::Num(v)) => Some(*v),
            _ => None,
        }
    }

    /// The device family of an element, for reports: the built-in element letter, the class an
    /// `LVS DEVICE TYPE` statement gives, else a user element.
    pub fn family(&self, d: &DeviceStmt) -> &'static str {
        if let Some(c) = self.device_types.get(&d.element) {
            return match c.as_str() {
                "RESISTOR" => "resistor",
                "CAPACITOR" => "capacitor",
                "DIODE" => "diode",
                _ => "user",
            };
        }
        match d.element.to_ascii_uppercase().as_str() {
            "MN" | "MP" | "M" | "MD" | "ME" => "mos",
            "D" => "diode",
            "Q" => "bjt",
            "R" => "resistor",
            "C" => "capacitor",
            "L" => "inductor",
            e if e.starts_with("MOM") => "mom",
            e if e.starts_with("VAR") => "varactor",
            _ => "user",
        }
    }

    /// The property block of a device: inline, else its CMACRO's body with the arguments substituted for
    /// the parameters. Returns the tokens between `[` and `]`.
    pub fn property_block(&self, d: &DeviceStmt) -> Option<Vec<Tok>> {
        if let Some(p) = &d.props {
            return Some(p.clone());
        }
        let (name, args) = d.cmacro.as_ref()?;
        let (params, body) = self.macros.get(name)?;
        let sub: HashMap<&str, &str> = params.iter().map(String::as_str).zip(args.iter().map(String::as_str)).collect();
        let block = body.iter().find(|st| st.first() == Some(&Tok::Sym("[".into())))?;
        let end = block.iter().rposition(|t| t == &Tok::Sym("]".into()))?;
        Some(
            block[1..end]
                .iter()
                .map(|t| match t {
                    Tok::Word(w) => match sub.get(w.as_str()) {
                        Some(a) => match a.parse::<f64>() {
                            Ok(v) => Tok::Num(v),
                            Err(_) => Tok::Word((*a).to_string()),
                        },
                        None => t.clone(),
                    },
                    _ => t.clone(),
                })
                .collect(),
        )
    }

    /// The properties a block declares (`PROPERTY a, b, ...`), in order.
    pub fn declared_props(block: &[Tok]) -> Vec<String> {
        let mut out = Vec::new();
        if !matches!(block.first(), Some(Tok::Word(w)) if w.eq_ignore_ascii_case("PROPERTY")) {
            return out;
        }
        let mut i = 1;
        while let Some(Tok::Word(w)) = block.get(i) {
            out.push(w.clone());
            if block.get(i + 1) == Some(&Tok::Sym(",".into())) {
                i += 2;
            } else {
                break;
            }
        }
        out
    }

    /// The functions a property block calls, in first-use order.
    pub fn calls(block: &[Tok]) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for w in block.windows(2) {
            if let (Tok::Word(f), Tok::Open) = (&w[0], &w[1]) {
                let u = f.to_ascii_uppercase();
                if !["IF", "ELSE"].contains(&u.as_str()) && !out.contains(&u) {
                    out.push(u);
                }
            }
        }
        out
    }

    /// The calls of a block that read results of the vendor's device package: `DFM_VEC_VAL` reads the
    /// vectors `device::enclosure_measurements` (package CalibreDFM_DEVICE) wrote, and `TVF_NUM_FUN` runs a
    /// Tcl procedure of the run (here the WPE/LOD formulas of package CalibreLVS_DEVICE_DFM).
    pub fn vendor_calls(block: &[Tok]) -> Vec<String> {
        LvsDeck::calls(block).into_iter().filter(|c| VENDOR_CALLS.contains(&c.as_str())).collect()
    }

    /// The inventory report: devices by family with recognition and property source, tolerances, power and
    /// ground names, reduction options, ERC selection.
    pub fn inventory(&self) -> String {
        let mut s = String::new();
        let mut fam: BTreeMap<&str, usize> = BTreeMap::new();
        for d in &self.devices {
            *fam.entry(self.family(d)).or_default() += 1;
        }
        s.push_str(&format!("deck: {}\n", self.path));
        s.push_str(&format!(
            "layers {} (shape maps {}, text maps {}), derived layers {}, CONNECT {}, SCONNECT {}, text attach {}, port text layers {}\n",
            self.layers.len(),
            self.map_shapes.values().map(Vec::len).sum::<usize>(),
            self.map_texts.values().map(Vec::len).sum::<usize>(),
            self.defs.len(),
            self.connects.iter().filter(|c| !c.soft).count(),
            self.connects.iter().filter(|c| c.soft).count(),
            self.attach.len(),
            self.port_text.len()
        ));
        s.push_str(&format!("DEVICE statements (active): {}\n", self.devices.len()));
        for (f, n) in &fam {
            s.push_str(&format!("  {f}: {n}\n"));
        }
        s.push_str("devices:\n");
        for d in &self.devices {
            let pins: Vec<String> = d.pins.iter().map(|(l, n)| format!("{l}({})", n.as_deref().unwrap_or("-"))).collect();
            let block = self.property_block(d);
            let props = block.as_deref().map(LvsDeck::declared_props).unwrap_or_default();
            let vendor = block.as_deref().map(LvsDeck::vendor_calls).unwrap_or_default();
            let calls = block.as_deref().map(LvsDeck::calls).unwrap_or_default();
            s.push_str(&format!(
                "  {}:{} {} {} seed={} pins=[{}] aux=[{}] props={} [{}] calls=[{}]{}{}\n",
                d.at.0.rsplit('/').next().unwrap_or(&d.at.0),
                d.at.1,
                self.family(d),
                d.type_name(),
                d.seed,
                pins.join(" "),
                d.aux.join(" "),
                d.cmacro.as_ref().map(|(m, _)| format!("CMACRO {m}")).unwrap_or_else(|| if d.props.is_some() { "inline".into() } else { "none".into() }),
                props.join(","),
                calls.join(","),
                if vendor.is_empty() { String::new() } else { format!(" vendor=[{}]", vendor.join(",")) },
                if d.netlist.is_empty() { String::new() } else { format!(" netlist={}", d.netlist.join(" ")) }
            ));
        }
        s.push_str(&format!("TRACE PROPERTY: {}\n", self.traces.len()));
        let mut tol: BTreeMap<String, usize> = BTreeMap::new();
        for t in &self.traces {
            let v = t.tolerance.clone().unwrap_or_else(|| "(none: exact)".into());
            let shown = match self.num(&v) {
                Some(n) => format!("{v} = {n}"),
                None => v,
            };
            *tol.entry(format!("{} {} {}", t.source, t.layout, shown)).or_default() += 1;
        }
        for (k, n) in &tol {
            s.push_str(&format!("  {k}: {n}\n"));
        }
        s.push_str(&format!("LVS POWER NAME {:?}\nLVS GROUND NAME {:?}\n", self.power_names, self.ground_names));
        for o in &self.lvs_options {
            s.push_str(&format!("  {o}\n"));
        }
        s.push_str(&format!("ERC SELECT CHECK ({}): {}\n", self.erc_select.len(), self.erc_select.join(" ")));
        for r in &self.erc_select {
            let body = self.rules.iter().find(|x| &x.name == r).map(|x| x.body.iter().map(|b| toks_text(b)).collect::<Vec<_>>().join(" ; "));
            s.push_str(&format!("  {r}: {}\n", body.unwrap_or_else(|| "(no rule check of this name)".into())));
        }
        for p in &self.erc_pathchk {
            s.push_str(&format!("  bare ERC {}\n", toks_text(p)));
        }
        s.push_str(&format!("problems: {}\n", self.problems.len()));
        for p in &self.problems {
            s.push_str(&format!("  {p}\n"));
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vyges_loom::deck::{statements, Line};

    fn deck(text: &str) -> LvsDeck {
        let lines: Vec<Line> = text.lines().enumerate().map(|(i, t)| Line { file: "t.lvs".into(), no: i + 1, text: t.to_string() }).collect();
        LvsDeck::from_stmts(&statements(&lines).0)
    }

    /// Calibre DEVICE form: `DEVICE element(model) seed pin(name)... <aux> CMACRO macro args`, pins in deck order.
    #[test]
    fn device_statement_pins_aux_and_macro() {
        let d = deck(
            "DEVICE MN(nm1p2_svt_lp) g g(G) nSD(S) nSD(D) pWell(B) CMACRO MOS_LVS g nSD\n\
             DEVICE re_ndif_sab_2t seed nSD(POS) nSD(NEG) <dev> <junc> CMACRO RES_AA_SAB_PRO seed nSD dev junc r dl dw\n\
             DEVICE D(dnw) s bulk_all(POS) DNW(NEG) [ PROPERTY A, P\n A = area(DNW)\n P = perimeter(DNW) ]\n",
        );
        assert_eq!(d.devices.len(), 3, "{:?}", d.problems);
        let m = &d.devices[0];
        assert_eq!((m.element.as_str(), m.model.as_deref(), m.seed.as_str()), ("MN", Some("nm1p2_svt_lp"), "g"));
        assert_eq!(m.pins, vec![("g".into(), Some("G".into())), ("nSD".into(), Some("S".into())), ("nSD".into(), Some("D".into())), ("pWell".into(), Some("B".into()))]);
        assert_eq!(m.cmacro, Some(("MOS_LVS".into(), vec!["g".into(), "nSD".into()])));
        assert_eq!(d.devices[1].aux, vec!["dev".to_string(), "junc".to_string()]);
        assert_eq!(d.devices[1].type_name(), "re_ndif_sab_2t");
        let p = d.devices[2].props.as_ref().expect("inline property block");
        assert_eq!(LvsDeck::declared_props(p), vec!["A".to_string(), "P".to_string()]);
    }

    /// TRACE PROPERTY keeps the tolerance as written (a variable name is resolved later, by the comparison).
    #[test]
    fn trace_property_and_supply_names() {
        let d = deck(
            "VARIABLE mos_err 0.1\nTRACE PROPERTY MN(nm1p2_svt_lp) W W mos_err\nTRACE PROPERTY var1 NF NF 0\n\
             TRACE PROPERTY D(x) A A\nLVS POWER NAME \"?VDD?\" \"?POWER?\"\nLVS GROUND NAME \"?VSS?\"\n\
             ERC SELECT CHECK a b\nERC SELECT CHECK c\nERC PATHCHK ! LABELED NOFLOAT\n",
        );
        assert_eq!(d.traces.len(), 3);
        assert_eq!(d.traces[0].model.as_deref(), Some("nm1p2_svt_lp"));
        assert_eq!(d.traces[0].tolerance.as_deref(), Some("mos_err"));
        assert_eq!(d.num("mos_err"), Some(0.1));
        assert_eq!(d.traces[1].tolerance.as_deref(), Some("0"));
        assert_eq!(d.traces[2].tolerance, None);
        assert!(!d.traces[0].absolute);
        assert_eq!(d.power_names, vec!["?VDD?".to_string(), "?POWER?".to_string()]);
        assert_eq!(d.erc_select, vec!["a", "b", "c"]);
        assert_eq!(d.erc_pathchk.len(), 1);
    }

    /// A CMACRO's property block is the macro body with the call's arguments put for its parameters.
    #[test]
    fn cmacro_property_block_substitutes_arguments() {
        let d = deck(
            "DMACRO DIODE_PRO seedlayer {\n [ PROPERTY A, P, M\n A = area(seedlayer)\n P = perimeter(seedlayer)\n M = 1 ]\n}\n\
             DEVICE D(dio) s pWell(POS) s(NEG) CMACRO DIODE_PRO s\n",
        );
        let b = d.property_block(&d.devices[0]).expect("block");
        let t = toks_text(&b);
        assert!(t.contains("area ( s )") && !t.contains("seedlayer"), "{t}");
        assert!(LvsDeck::vendor_calls(&b).is_empty());
        assert_eq!(LvsDeck::calls(&b), vec!["AREA".to_string(), "PERIMETER".to_string()]);
    }

    /// Layer numbers and maps, connectivity and text attach statements.
    #[test]
    fn layers_connect_text() {
        let d = deck(
            "LAYER MAP 81 DATATYPE 1 2031\nLAYER MAP 81 TEXTTYPE 1 2031\nLAYER MET1 2031\nM1s = MET1 NOT x\n\
             CONNECT M1s M2s BY VA1\nSCONNECT pTap pWell BY sub\nCONNECT a b\nTEXT LAYER MET1 ATTACH MET1 M1s\nPORT LAYER TEXT MET1 MET1text\n",
        );
        assert_eq!(d.layers["MET1"], vec![2031]);
        assert_eq!(d.map_shapes[&2031], vec![(81, 1)]);
        assert_eq!(d.map_texts[&2031], vec![(81, 1)]);
        assert_eq!(d.defs[0].0, "M1s");
        assert_eq!(d.connects.len(), 3);
        assert!(d.connects[1].soft && d.connects[1].by.as_deref() == Some("sub"));
        assert_eq!(d.connects[2].by, None);
        assert_eq!(d.attach, vec![("MET1".to_string(), "M1s".to_string())]);
        assert_eq!(d.port_text, vec!["MET1".to_string(), "MET1text".to_string()]);
    }
}
