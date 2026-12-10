//! vyges-lvs — layout-vs-schematic netlist comparison.
//!
//! The comparator half of LVS: given two SPICE netlists — a layout-extracted one
//! and the schematic/reference — decide whether they describe the **same circuit**,
//! independent of net and instance names, and report **where they diverge** when
//! they don't. (The weak open incumbent, Netgen, is correct but its diagnostics are
//! cryptic; clear divergence reporting is the point here.)
//!
//! Boundaries (per the Vyges flow architecture): inputs and outputs are files
//! (two SPICE netlists in, a match report out). The whole v0 is pure std and
//! unit-tested offline — there is no subprocess. The correlation baseline
//! (Netgen) is not a runtime dependency.
//!
//! v0 scope: structural equivalence by **graph colour-refinement** (1-WL) on the
//! device/net bipartite graph — device kind + per-terminal net colours refine until
//! stable, then the two netlists' colour multisets are compared. Catches device/net
//! count and connectivity divergence with per-class diagnostics. Depth reserved:
//! exact isomorphism with backtracking for refinement-equivalent symmetric graphs,
//! source/drain (and other terminal) symmetry, series/parallel device folding, and
//! native layout extraction (GDS → devices, via `vyges-layout`).

// The SPICE netlist reader now lives in the shared vyges-loom foundation (next to the
// gate-level readers), re-exported so `crate::spice::{Device, Netlist, flatten}` keeps
// resolving across the engine.

// The crate's own name inside it: the command-line entry ([`cli_main`]) is built into the
// library too, and its `vyges_lvs::…` paths resolve here.
extern crate self as vyges_lvs;
pub use vyges_loom::spice;
pub mod compare;
pub mod engine;
pub mod job;
// geometry kernel now comes from the shared vyges-layout foundation (was vendored
// under src/layout/). Aliased so `crate::layout::{boolean,gds,geom,flatten}` keeps
// resolving across the engine.
pub use vyges_layout as layout;
pub mod extract; // native device extraction (GDS -> netlist)
/// A foundry LVS rule deck (Calibre rule text, script decks read through the shared reader): devices,
/// connectivity, comparison tolerances and ERC checks as the deck writes them.
pub mod lvs_deck;
/// Rectilinear regions (polygons, touch/overlap, perimeters) for deck-driven extraction.
pub mod region;
/// A DEVICE statement's property block, evaluated for one device.
pub mod deck_props;
/// Device extraction driven by the foundry LVS deck.
pub mod deck_extract;
/// The deck's ERC checks, run over the extracted layout.
pub mod deck_erc;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const COPYRIGHT: &str = "© 2026 Vyges. All Rights Reserved.  https://vyges.com";

/// The `vyges-lvs` command-line entry (the binary's `main`), built into the library too so a
/// suite binary can link every engine and run the one it is invoked as.
#[cfg(feature = "suite")]
#[doc(hidden)]
#[path = "main.rs"]
pub mod cli_main;
