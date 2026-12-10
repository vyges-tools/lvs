//! The deck's ERC: the rule checks `ERC SELECT CHECK` names, each run over the extracted layout, and the bare
//! `ERC PATHCHK` statements as diagnostics.
//!
//! A check's statements are layer expressions; `name = expression` defines a name for that check only, every
//! other statement is an output whose polygons are the check's results. A check whose layers or forms are not
//! evaluated is reported NOT RUN with the reason, never counted as clean.
//!
//! `PATHCHK` paths run through the source-drain of MOS devices and between the two terminals of resistors,
//! and a net is on a power (ground) path when a net named by `LVS POWER NAME` (`LVS GROUND NAME`) is reached,
//! labelled when a net with a text label is reached.

use std::collections::{BTreeMap, BTreeSet};

use vyges_loom::deck::Tok;

use crate::deck_extract::{name_matches, Conn, Eval, Paths, Recognised};
use crate::lvs_deck::toks_text;
use crate::region;

/// One ERC check's outcome.
#[derive(Debug, Clone, PartialEq)]
pub struct ErcCheck {
    pub name: String,
    /// Selected by `ERC SELECT CHECK` (a violation fails the run); otherwise a diagnostic.
    pub selected: bool,
    /// Result polygons, or why the check did not run.
    pub result: Result<usize, String>,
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
}

/// The path facts per net.
pub fn paths(ev: &Eval, conn: &Conn, rec: &Recognised) -> Paths {
    let n = conn.nnets;
    let mut uf = Uf((0..n).collect());
    let mut on_device = vec![false; n];
    for f in &rec.found {
        for k in f.nets.iter().flatten() {
            on_device[*k] = true;
        }
        let ends = match ev.deck.family(&ev.deck.devices[f.stmt]) {
            "mos" => Some((0, 2)),
            "resistor" => Some((0, 1)),
            _ => None,
        };
        if let Some((a, b)) = ends {
            if let (Some(Some(x)), Some(Some(y))) = (f.nets.get(a), f.nets.get(b)) {
                let (x, y) = (uf.find(*x), uf.find(*y));
                if x != y {
                    uf.0[x.max(y)] = x.min(y);
                }
            }
        }
    }
    let named = |pats: &[String], k: usize| conn.names[k].as_ref().is_some_and(|nm| pats.iter().any(|p| name_matches(p, nm)));
    let mut group: BTreeMap<usize, (bool, bool, bool)> = BTreeMap::new();
    for (k, name) in conn.names.iter().enumerate().take(n) {
        let g = group.entry(uf.find(k)).or_default();
        g.0 |= named(&ev.deck.power_names, k);
        g.1 |= named(&ev.deck.ground_names, k);
        g.2 |= name.is_some();
    }
    let mut p = Paths { on_device, ..Default::default() };
    for k in 0..n {
        let g = group[&uf.find(k)];
        p.power.push(g.0);
        p.ground.push(g.1);
        p.labeled.push(g.2);
    }
    p
}

fn is_def(t: &[Tok]) -> Option<&str> {
    match (t.first(), t.get(1)) {
        (Some(Tok::Word(w)), Some(Tok::Sym(e))) if e == "=" => Some(w),
        _ => None,
    }
}

/// Run one rule check's statements: the number of results over its output statements.
///
/// The deck describes its PATHCHK checks as reporting NODES ("Nodes without a path to both power and ground"),
/// so an output built from PATHCHK layers is evaluated node by node: for each net its PATHCHK operands selected,
/// the operands are that net's shapes alone, and the net is a result when the output is not empty. Shapes of
/// different nets never merge into one result, nor does one net's shape remove another's. A bare PATHCHK
/// statement counts the nets it selects. Other outputs count polygons.
fn run_check(ev: &mut Eval, conn: Option<&Conn>, body: &[Vec<Tok>]) -> Result<usize, String> {
    let mut count = 0;
    let mut node_sets: BTreeMap<String, (Vec<Tok>, BTreeSet<usize>)> = BTreeMap::new();
    for st in body {
        if let Some(name) = is_def(st) {
            ev.last_pathchk = None;
            let v = ev.eval_toks(&st[2..]);
            if let Some(nets) = ev.last_pathchk.take() {
                node_sets.insert(name.to_string(), (st[2..].to_vec(), nets));
            }
            ev.set_local(name, &st[2..], v);
            continue;
        }
        ev.last_pathchk = None;
        let out = ev.eval_toks(st).map_err(|e| format!("`{}`: {e}", toks_text(st)))?;
        if let Some(nets) = ev.last_pathchk.take() {
            count += nets.len();
            continue;
        }
        let used: Vec<&String> = node_sets.keys().filter(|k| st.iter().any(|t| matches!(t, Tok::Word(w) if w == *k))).collect();
        let Some(conn) = conn.filter(|_| !used.is_empty()) else {
            count += region::polygons(&out).len();
            continue;
        };
        let cand: BTreeSet<usize> = used.iter().flat_map(|k| node_sets[*k].1.iter().copied()).collect();
        for n in cand {
            let geom: Vec<_> = conn.layers.values().flat_map(|(polys, pn)| polys.iter().zip(pn).filter(|(_, k)| **k == n).flat_map(|(p, _)| p.iter().copied())).collect();
            let geom = region::merge(&geom);
            for k in &used {
                let (def, set) = &node_sets[*k];
                ev.set_local(k, def, Ok(if set.contains(&n) { geom.clone() } else { Vec::new() }));
            }
            let r = ev.eval_toks(st).map_err(|e| format!("`{}`: {e}", toks_text(st)))?;
            count += usize::from(!r.is_empty());
        }
    }
    Ok(count)
}

/// The selected checks in deck order, then the bare `ERC PATHCHK` statements as diagnostics.
pub fn run(ev: &mut Eval) -> Vec<ErcCheck> {
    let deck = ev.deck;
    let conn = ev.conn.clone();
    let mut out = Vec::new();
    for name in &deck.erc_select {
        let result = match deck.rules.iter().find(|r| &r.name == name) {
            Some(r) => run_check(ev, conn.as_deref(), &r.body),
            None => Err(format!("ERC SELECT CHECK names {name}, which the deck does not define")),
        };
        ev.clear_locals();
        out.push(ErcCheck { name: name.clone(), selected: true, result });
    }
    for p in &deck.erc_pathchk {
        let result = run_check(ev, conn.as_deref(), std::slice::from_ref(p));
        out.push(ErcCheck { name: toks_text(p), selected: false, result });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deck_extract::{connectivity, read_layout, recognise};
    use crate::lvs_deck::LvsDeck;
    use std::rc::Rc;
    use vyges_layout::gds::{Cell, Element, Library};
    use vyges_loom::deck::{statements, Line};

    fn deck(text: &str) -> LvsDeck {
        let lines: Vec<Line> = text.lines().enumerate().map(|(i, t)| Line { file: "t.lvs".into(), no: i + 1, text: t.to_string() }).collect();
        let d = LvsDeck::from_stmts(&statements(&lines).0);
        assert!(d.problems.is_empty(), "{:?}", d.problems);
        d
    }

    fn bx(layer: i16, x0: i32, y0: i32, x1: i32, y1: i32) -> Element {
        Element::Boundary { layer, datatype: 0, pts: vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0)] }
    }

    fn txt(x: i32, y: i32, s: &str) -> Element {
        Element::Text { layer: 61, texttype: 1, x, y, string: s.into() }
    }

    /// A one-transistor deck: diffusion split by a poly gate into source/drain, metal over each side with a
    /// contact, labels on metal. The checks follow the foundry deck's forms.
    const MOS: &str = "LAYER MAP 1 DATATYPE 0 1\nLAYER MAP 2 DATATYPE 0 2\nLAYER MAP 3 DATATYPE 0 3\nLAYER MAP 30 DATATYPE 0 30\nLAYER MAP 50 DATATYPE 0 50\n\
LAYER MAP 61 DATATYPE 0 61\nLAYER MAP 61 TEXTTYPE 1 1061\n\
LAYER AA 1\nLAYER PW 2\nLAYER MARK 3\nLAYER PO 30\nLAYER CT 50\nLAYER M1 61\nLAYER M1T 1061\n\
gate = AA AND PO\nnSD = AA NOT PO\nCONNECT M1 nSD BY CT\nCONNECT M1 PO BY CT\nCONNECT PO gate\nTEXT LAYER M1T ATTACH M1T M1\n\
LVS POWER NAME \"?VDD?\"\nLVS GROUND NAME \"?VSS?\"\n\
DEVICE MN(n1) gate gate(G) nSD(S) nSD(D) PW(B)\n\
nsd2ground = NET nSD LVS_GROUND_NAME\nT1 = gate TOUCH nsd2ground\nnsd2power = NET nSD LVS_POWER_NAME\nT2 = gate TOUCH nsd2power\n\
erc_mn2pg {\n T1 AND T2\n}\n\
erc_path {\n p1 = PATHCHK ! POWER && ! GROUND NOFLOAT\n p2 = PATHCHK ! LABELED NOFLOAT\n p1 AND p2\n}\n\
erc_missing {\n gate NOT INTERACT undefined_layer\n}\nerc_node {\n q = PATHCHK ! LABELED NOFLOAT\n q NOT INTERACT MARK\n}\nerc_local {\n tied = nSD INTERACT CT\n tied NOT NET LVS_GROUND_NAME\n}\n\
ERC SELECT CHECK erc_mn2pg erc_path erc_missing erc_local erc_node\nERC PATHCHK POWER && ! GROUND NOFLOAT\n";

    /// Source side, drain side, gate contact; each labelled when a name is given.
    fn layout(left: Option<&str>, right: Option<&str>, gate: Option<&str>) -> Library {
        let mut e = vec![
            bx(1, 0, 0, 3000, 1000),
            bx(2, -500, -500, 3500, 1500),
            bx(3, 0, 0, 500, 500),
            bx(30, 1400, -500, 1600, 1500),
            bx(50, 400, 400, 600, 600),
            bx(50, 2400, 400, 2600, 600),
            bx(50, 1450, 1200, 1550, 1400),
            bx(61, 0, 0, 1000, 1000),
            bx(61, 2000, 0, 3000, 1000),
            bx(61, 1300, 1100, 1700, 1500),
        ];
        for (at, name) in [((500, 500), left), ((2500, 500), right), ((1500, 1300), gate)] {
            if let Some(n) = name {
                e.push(txt(at.0, at.1, n));
            }
        }
        Library { cells: vec![Cell { name: "TOP".into(), elements: e }], ..Default::default() }
    }

    fn checks(l: &Library) -> BTreeMap<String, Result<usize, String>> {
        let d = deck(MOS);
        let lay = read_layout(l, Some("TOP")).unwrap();
        let mut ev = Eval::new(&d, &lay);
        let conn = Rc::new(connectivity(&mut ev));
        ev.conn = Some(conn.clone());
        let rec = recognise(&mut ev, &conn);
        assert_eq!(rec.found.len(), 1, "{rec:?}");
        ev.paths = Some(Rc::new(paths(&ev, &conn, &rec)));
        run(&mut ev).into_iter().map(|c| (c.name, c.result)).collect()
    }

    /// A transistor with source on ground and drain on power: erc_mn2pg reports its gate. With the drain on a
    /// signal net instead it is clean.
    #[test]
    fn mos_between_power_and_ground() {
        let c = checks(&layout(Some("VSS"), Some("VDD"), Some("G")));
        assert_eq!(c["erc_mn2pg"], Ok(1));
        let c = checks(&layout(Some("VSS"), Some("OUT"), Some("G")));
        assert_eq!(c["erc_mn2pg"], Ok(0));
        // a name the check defines carries the nets of its source layer: the OUT side is not on ground
        assert_eq!(c["erc_local"], Ok(1));
    }

    /// PATHCHK paths run through source-drain: the unlabelled drain reaches ground through the device and is
    /// not reported. An unlabelled source-drain chain with no supply is: one polygon per side (the sides do not
    /// touch). With the gate unlabelled too, three nodes.
    #[test]
    fn pathchk_through_source_drain() {
        let c = checks(&layout(Some("VSS"), None, Some("G")));
        assert_eq!(c["erc_path"], Ok(0));
        assert_eq!(c["PATHCHK POWER && ! GROUND NOFLOAT"], Ok(0));
        assert_eq!(checks(&layout(None, None, Some("G")))["erc_path"], Ok(2));
        // results are nodes (the deck: "Nodes without a path ..."): source, drain and gate nets are three even
        // though their shapes abut into one polygon
        let c = checks(&layout(None, None, None));
        assert_eq!(c["erc_path"], Ok(3));
        // node by node: the marked source side drops out, the drain and gate nets stay (merged, all three
        // abutting shapes would have gone with it)
        assert_eq!(c["erc_node"], Ok(2));
        let c = checks(&layout(Some("VDD"), None, Some("G")));
        assert_eq!(c["PATHCHK POWER && ! GROUND NOFLOAT"], Ok(2), "both sides reach power only: {c:?}");
    }

    /// A check over a layer the deck does not define is NOT RUN, with the layer named; never clean.
    #[test]
    fn undefined_layer_is_not_run() {
        let c = checks(&layout(Some("VSS"), Some("VDD"), Some("G")));
        assert!(c["erc_missing"].as_ref().unwrap_err().contains("undefined_layer"), "{c:?}");
    }
}
