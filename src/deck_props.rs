//! A DEVICE statement's property block (`[ PROPERTY a, b ... assignments ... ]`), evaluated for one device.
//!
//! The block declares the properties the device carries, then assigns them (and helper names) in order,
//! with `IF (...) { } ELSE IF (...) { } ELSE { }` branches. Geometric functions read the device's own shapes
//! (seed, pins, auxiliary layers) through [`PropGeom`]. Values are SI: lengths in metres, areas in square
//! metres (the deck's resistor formulas subtract metre-valued `dl`/`dw` from them).
//!
//! Functions evaluated: `AREA(L)`, `PERIMETER(L)`, `PERIM_CO(A, B)` (the boundary of A that B abuts from
//! outside), `COUNT(L)` (shapes of L on the device), `SQRT(x)`. Any other call is refused by name, and so is
//! every name assigned from it: a refused property is reported with the call that stopped it, never given
//! another value.

use std::collections::{BTreeMap, HashMap};

use vyges_loom::deck::Tok;

use crate::region::{self, Tiles};

pub const FUNCTIONS: &[&str] = &["AREA", "PERIMETER", "PERIM_CO", "COUNT", "SQRT"];

/// The device's shapes for the geometric functions.
pub trait PropGeom {
    /// The shapes (polygons) a layer name means on this device: the seed polygon, the pin shapes, the
    /// auxiliary shapes. `Err` when the name is none of these.
    fn shapes(&self, layer: &str) -> Result<Vec<Tiles>, String>;
    /// Metres per database unit.
    fn db_unit(&self) -> f64;
}

/// The declared properties: values, and the ones refused with the reason.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PropValues {
    /// Declared property (lower case) -> value.
    pub values: BTreeMap<String, f64>,
    /// Declared property -> why it has no value.
    pub refused: BTreeMap<String, String>,
}

type V = Result<f64, String>;

struct Run<'a> {
    t: &'a [Tok],
    vars: &'a dyn Fn(&str) -> Option<f64>,
    geom: &'a dyn PropGeom,
    env: HashMap<String, V>,
}

fn is_sym(t: Option<&Tok>, s: &str) -> bool {
    matches!(t, Some(Tok::Sym(x)) if x == s)
}

fn word_up(t: Option<&Tok>) -> Option<String> {
    match t {
        Some(Tok::Word(w)) => Some(w.to_ascii_uppercase()),
        _ => None,
    }
}

/// Evaluate a property block for one device. `vars` gives the deck's numeric `VARIABLE`s.
pub fn evaluate(block: &[Tok], vars: &dyn Fn(&str) -> Option<f64>, geom: &dyn PropGeom) -> PropValues {
    let declared = crate::lvs_deck::LvsDeck::declared_props(block);
    // the statements start after `PROPERTY a , b , ... z`
    let mut i = 1 + declared.len() * 2 - usize::from(!declared.is_empty());
    let mut run = Run { t: block, vars, geom, env: HashMap::new() };
    let end = block.len();
    if let Err(e) = run.stmts(&mut i, end) {
        // a block this reader cannot follow: every declared property not yet assigned is refused with it
        for d in &declared {
            run.env.entry(d.to_ascii_lowercase()).or_insert_with(|| Err(e.clone()));
        }
    }
    let mut out = PropValues::default();
    for d in &declared {
        let k = d.to_ascii_lowercase();
        match run.env.get(&k) {
            Some(Ok(v)) => {
                out.values.insert(k, *v);
            }
            Some(Err(e)) => {
                out.refused.insert(k, e.clone());
            }
            None => {
                out.refused.insert(k, "declared but never assigned in the block".into());
            }
        }
    }
    out
}

impl Run<'_> {
    /// Statements from `*i` up to `end` (exclusive) or a closing `}`.
    fn stmts(&mut self, i: &mut usize, end: usize) -> Result<(), String> {
        while *i < end {
            if is_sym(self.t.get(*i), "}") {
                return Ok(());
            }
            match word_up(self.t.get(*i)).as_deref() {
                Some("IF") => self.if_chain(i, end)?,
                Some(_) if is_sym(self.t.get(*i + 1), "=") => {
                    let Some(Tok::Word(name)) = self.t.get(*i) else { unreachable!() };
                    let name = name.to_ascii_lowercase();
                    *i += 2;
                    let v = self.expr(i);
                    self.env.insert(name, v);
                }
                _ => return Err(format!("property block statement not read at `{}`", self.t.get(*i).map(crate::lvs_deck::tok_text).unwrap_or_default())),
            }
        }
        Ok(())
    }

    /// `IF ( cond ) { ... } [ ELSE IF ( cond ) { ... } ]* [ ELSE { ... } ]`.
    fn if_chain(&mut self, i: &mut usize, end: usize) -> Result<(), String> {
        let mut taken = false;
        let mut cond_err: Option<String> = None;
        loop {
            // at IF
            *i += 1;
            if self.t.get(*i) != Some(&Tok::Open) {
                return Err("IF without a parenthesised condition".into());
            }
            *i += 1;
            let c = self.expr(i);
            if self.t.get(*i) != Some(&Tok::Close) {
                return Err("IF condition not closed".into());
            }
            *i += 1;
            let run_it = !taken && cond_err.is_none() && matches!(c, Ok(v) if v != 0.0);
            if let (Err(e), false, None) = (&c, taken, &cond_err) {
                cond_err = Some(e.clone());
            }
            self.block(i, end, run_it)?;
            taken |= run_it;
            if word_up(self.t.get(*i)).as_deref() != Some("ELSE") {
                break;
            }
            *i += 1;
            if word_up(self.t.get(*i)).as_deref() == Some("IF") {
                continue;
            }
            let run_it = !taken && cond_err.is_none();
            self.block(i, end, run_it)?;
            break;
        }
        if let Some(e) = cond_err {
            // the branch could not be chosen: every name any branch assigns is refused with the reason
            return Err(format!("IF condition not evaluated ({e})"));
        }
        Ok(())
    }

    /// `{ statements }`, run or skipped.
    fn block(&mut self, i: &mut usize, end: usize, run: bool) -> Result<(), String> {
        if !is_sym(self.t.get(*i), "{") {
            return Err("IF branch without `{`".into());
        }
        *i += 1;
        if run {
            self.stmts(i, end)?;
        } else {
            let mut depth = 0;
            while *i < end {
                if is_sym(self.t.get(*i), "{") {
                    depth += 1;
                } else if is_sym(self.t.get(*i), "}") {
                    if depth == 0 {
                        break;
                    }
                    depth -= 1;
                }
                *i += 1;
            }
        }
        if !is_sym(self.t.get(*i), "}") {
            return Err("IF branch not closed".into());
        }
        *i += 1;
        Ok(())
    }

    fn expr(&mut self, i: &mut usize) -> V {
        self.or(i)
    }

    fn or(&mut self, i: &mut usize) -> V {
        let mut a = self.and(i);
        while is_sym(self.t.get(*i), "||") {
            *i += 1;
            let b = self.and(i);
            a = Ok(f64::from(a? != 0.0 || b? != 0.0));
        }
        a
    }

    fn and(&mut self, i: &mut usize) -> V {
        let mut a = self.cmp(i);
        while is_sym(self.t.get(*i), "&&") {
            *i += 1;
            let b = self.cmp(i);
            a = Ok(f64::from(a? != 0.0 && b? != 0.0));
        }
        a
    }

    fn cmp(&mut self, i: &mut usize) -> V {
        let a = self.add(i);
        for op in ["==", "!=", "<=", ">=", "<", ">"] {
            if is_sym(self.t.get(*i), op) {
                *i += 1;
                let b = self.add(i);
                let (a, b) = (a?, b?);
                return Ok(f64::from(match op {
                    "==" => a == b,
                    "!=" => a != b,
                    "<=" => a <= b,
                    ">=" => a >= b,
                    "<" => a < b,
                    _ => a > b,
                }));
            }
        }
        a
    }

    fn add(&mut self, i: &mut usize) -> V {
        let mut a = self.mul(i);
        loop {
            let op = if is_sym(self.t.get(*i), "+") {
                '+'
            } else if is_sym(self.t.get(*i), "-") {
                '-'
            } else {
                return a;
            };
            *i += 1;
            let b = self.mul(i);
            a = match (a, b) {
                (Ok(x), Ok(y)) => Ok(if op == '+' { x + y } else { x - y }),
                (Err(e), _) | (_, Err(e)) => Err(e),
            };
        }
    }

    fn mul(&mut self, i: &mut usize) -> V {
        let mut a = self.unary(i);
        loop {
            let op = if is_sym(self.t.get(*i), "*") {
                '*'
            } else if is_sym(self.t.get(*i), "/") {
                '/'
            } else {
                return a;
            };
            *i += 1;
            let b = self.unary(i);
            a = match (a, b) {
                (Ok(x), Ok(y)) if op == '*' => Ok(x * y),
                (Ok(_), Ok(0.0)) => Err("division by zero".into()),
                (Ok(x), Ok(y)) => Ok(x / y),
                (Err(e), _) | (_, Err(e)) => Err(e),
            };
        }
    }

    fn unary(&mut self, i: &mut usize) -> V {
        if is_sym(self.t.get(*i), "-") {
            *i += 1;
            return self.unary(i).map(|v| -v);
        }
        if is_sym(self.t.get(*i), "!") {
            *i += 1;
            return self.unary(i).map(|v| f64::from(v == 0.0));
        }
        self.primary(i)
    }

    fn primary(&mut self, i: &mut usize) -> V {
        match self.t.get(*i).cloned() {
            Some(Tok::Num(v)) => {
                *i += 1;
                Ok(v)
            }
            Some(Tok::Open) => {
                *i += 1;
                let v = self.expr(i);
                if self.t.get(*i) == Some(&Tok::Close) {
                    *i += 1;
                }
                v
            }
            Some(Tok::Word(w)) if self.t.get(*i + 1) == Some(&Tok::Open) => {
                *i += 2;
                let mut args: Vec<Vec<Tok>> = vec![Vec::new()];
                let mut depth = 0;
                while let Some(t) = self.t.get(*i) {
                    match t {
                        Tok::Close if depth == 0 => break,
                        Tok::Open => depth += 1,
                        Tok::Close => depth -= 1,
                        Tok::Sym(s) if s == "," && depth == 0 => {
                            args.push(Vec::new());
                            *i += 1;
                            continue;
                        }
                        _ => {}
                    }
                    if let Some(last) = args.last_mut() {
                        last.push(t.clone());
                    }
                    *i += 1;
                }
                *i += 1;
                self.call(&w, &args)
            }
            Some(Tok::Word(w)) => {
                *i += 1;
                if let Some(v) = self.env.get(&w.to_ascii_lowercase()) {
                    return v.clone();
                }
                (self.vars)(&w).ok_or_else(|| format!("name `{w}` has no value (not assigned in the block, not a numeric VARIABLE)"))
            }
            Some(t) => {
                *i += 1;
                Err(format!("unexpected `{}` in a property expression", crate::lvs_deck::tok_text(&t)))
            }
            None => Err("property expression ends early".into()),
        }
    }

    fn layer_arg(&self, a: &[Tok]) -> Result<Vec<Tiles>, String> {
        match a {
            [Tok::Word(l)] => self.geom.shapes(l),
            _ => Err(format!("layer argument not a name: `{}`", crate::lvs_deck::toks_text(a))),
        }
    }

    fn call(&mut self, f: &str, args: &[Vec<Tok>]) -> V {
        let u = f.to_ascii_uppercase();
        let du = self.geom.db_unit();
        let flat = |p: Vec<Tiles>| -> Tiles { region::merge(&p.concat()) };
        match (u.as_str(), args.len()) {
            ("AREA", 1) => Ok(region::area(&flat(self.layer_arg(&args[0])?)) as f64 * du * du),
            ("PERIMETER", 1) => Ok(self.layer_arg(&args[0])?.iter().map(|p| region::perimeter(p)).sum::<i64>() as f64 * du),
            ("PERIM_CO", 2) => {
                let a = flat(self.layer_arg(&args[0])?);
                let b = flat(self.layer_arg(&args[1])?);
                Ok(region::perim_coincident(&a, &b) as f64 * du)
            }
            ("COUNT", 1) => Ok(self.layer_arg(&args[0])?.len() as f64),
            ("SQRT", 1) => {
                let mut j = 0;
                let save = std::mem::take(&mut self.env);
                let mut sub = Run { t: &args[0], vars: self.vars, geom: self.geom, env: save };
                let v = sub.expr(&mut j);
                self.env = sub.env;
                let v = v?;
                if v < 0.0 {
                    Err("SQRT of a negative value".into())
                } else {
                    Ok(v.sqrt())
                }
            }
            _ => Err(format!("{u}() not evaluated (vendor or unsupported property function)")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vyges_layout::geom::Rect;

    struct G(BTreeMap<&'static str, Vec<Tiles>>);
    impl PropGeom for G {
        fn shapes(&self, l: &str) -> Result<Vec<Tiles>, String> {
            self.0.get(l).cloned().ok_or_else(|| format!("{l} not a device layer"))
        }
        fn db_unit(&self) -> f64 {
            1e-9
        }
    }

    fn toks(s: &str) -> Vec<Tok> {
        vyges_loom::deck::tokens(s)
    }

    fn r(x0: i32, y0: i32, x1: i32, y1: i32) -> Rect {
        Rect { x0, y0, x1, y1 }
    }

    /// MOS_LVS: W = PERIM_CO(gate, SD)/2, L = AREA(gate)/W, in metres (1 nm database unit).
    #[test]
    fn mos_w_l_from_the_gate() {
        let g = G(BTreeMap::from([("gate", vec![vec![r(450, 0, 550, 600)]]), ("nSD", vec![vec![r(0, 0, 450, 600)], vec![r(550, 0, 1000, 600)]])]));
        let v = evaluate(&toks("PROPERTY W, L W = PERIM_CO(gate, nSD)/2 L = AREA(gate)/W"), &|_| None, &g);
        assert!(v.refused.is_empty(), "{v:?}");
        assert!((v.values["w"] - 0.6e-6).abs() < 1e-15 && (v.values["l"] - 0.1e-6).abs() < 1e-15, "{v:?}");
    }

    /// Variables, IF/ELSE, COUNT; a vendor call refuses the names assigned from it, by name.
    #[test]
    fn branches_variables_and_refusals() {
        let g = G(BTreeMap::from([("f", vec![vec![r(0, 0, 100, 1900)], vec![r(200, 0, 300, 1900)]])]));
        let vars = |n: &str| (n == "k").then_some(2.0);
        let b = "PROPERTY NF, A, SA, X NF = COUNT(f) A = AREA(f)/NF IF (NF == 2) { X = k } ELSE { X = 0 } SA = TVF_NUM_FUN(\"calc\", A)";
        let v = evaluate(&toks(b), &vars, &g);
        assert_eq!(v.values["nf"], 2.0);
        assert!((v.values["a"] - 0.19e-12).abs() < 1e-24);
        assert_eq!(v.values["x"], 2.0);
        assert!(v.refused["sa"].contains("TVF_NUM_FUN"), "{v:?}");
    }

    /// A declared property never assigned, and a layer that is not the device's, are refused.
    #[test]
    fn unassigned_and_unknown_layer() {
        let g = G(BTreeMap::new());
        let v = evaluate(&toks("PROPERTY A, M M = 1 A = area(other)"), &|_| None, &g);
        assert_eq!(v.values["m"], 1.0);
        assert!(v.refused["a"].contains("other"));
        let v = evaluate(&toks("PROPERTY A, M M = 1"), &|_| None, &g);
        assert!(v.refused["a"].contains("never assigned"));
    }
}
