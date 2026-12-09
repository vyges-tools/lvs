//! vyges-lvs CLI.
//!
//!   vyges-lvs run   JOB [-o OUT] [--json] [--fail-on-mismatch]   compare -> report
//!   vyges-lvs check JOB                                          validate the job
//!   vyges-lvs demo  [-o OUT] [--json]                            built-in pair
//!
//! Common flags: -h/--help, -V/--version, -q/--quiet, -v/--verbose.
//! Exit codes: 0 ok · 1 runtime/parse error · 2 usage/validation · 3 LVS mismatch
//! (only with --fail-on-mismatch).

use std::process::exit;

use vyges_lvs::compare::LvsResult;
use vyges_lvs::engine;
use vyges_lvs::job::LvsJob;

/// A diagnostic as a structured event (`LVS-ERROR`, or `LVS-WARNING` for a warning; `vyges-events/1.0`)
/// instead of a bare stderr line; text after a blank line (the usage) stays plain help.
fn diag_line(msg: String) {
    let (head, help) = match msg.split_once("\n\n") {
        Some((h, rest)) => (h.to_string(), Some(rest.to_string())),
        None => (msg, None),
    };
    let warn = head.starts_with("warning: ");
    let text = head.strip_prefix("error: ").or_else(|| head.strip_prefix("warning: ")).unwrap_or(&head).to_string();
    let (severity, code) = if warn { (vyges_events::Severity::Warn, "LVS-WARNING") } else { (vyges_events::Severity::Error, "LVS-ERROR") };
    vyges_events::emit(&vyges_events::Event::new("vyges-lvs", severity, text).with_code(code));
    if let Some(h) = help {
        eprintln!("{h}");
    }
}

macro_rules! diag {
    ($($t:tt)*) => { diag_line(format!($($t)*)) };
}


const USAGE: &str = "\
vyges loom lvs — layout-vs-schematic netlist comparison with clear divergence diagnostics

usage:
  vyges loom lvs run     JOB [-o OUT] [--json] [--fail-on-mismatch]
  vyges loom lvs extract GDS (--rules RULES | --pdk NAME) [--top CELL] [-o out.spice]
  vyges loom lvs check   JOB
  vyges loom lvs deck-inventory DECK [-o OUT]
  vyges loom lvs deck-extract GDS --deck DECK [--top CELL] [--probe L1,L2] [-o OUT]
  vyges loom lvs demo         [-o OUT] [--json]

A JOB is a small declarative `.lvs` file: the layout side as a SPICE netlist
(`layout:`) OR a GDS to extract natively (`layout_gds:` + `rules:`/`pdk:`), plus
the `schematic:` and an optional `top:`. The compare is name-independent (graph
colour-refinement); a mismatch reports the unmatched device/net classes.
`extract` runs native device extraction (GDS/OASIS -> SPICE) on its own.
`deck-inventory` reads a foundry LVS deck (rule text, or a `#! tvf` script deck
run through tclsh: VYGES_TCLSH or PATH) and lists its devices, tolerances,
supply names and ERC selection. `deck-extract` extracts a layout's devices under
such a deck; layer forms, statements and properties it does not evaluate are
listed as comments, never replaced by another reading.

Extraction rules come from `--rules`/`rules:` directly, or are resolved from a
PDK by `--pdk`/`pdk:` NAME via the installed pdk-store (its `lvs_device_rules`).

flags:
  --pdk NAME           resolve extraction rules from pdk-store (vs --rules)
  -o FILE              write the report to FILE (default: stdout)
  --json               machine-readable JSON instead of the text report
  --fail-on-mismatch   exit 3 if the netlists are not equivalent (CI gate)
  -q, --quiet          suppress non-essential output
  -v, --verbose        extra detail on stderr
  --describe           print a machine-readable JSON description of the command
  -h, --help           show this help
  -V, --version        show version
  --bug-report         file a bug (central: vyges/community)
  --feature-request    request a feature (central)
  --sponsor            sponsor Vyges (github.com/sponsors/vyges-ip)
  --star               star this tool on GitHub ⭐
";

const BUG_URL: &str =
    "https://github.com/vyges/community/issues/new?template=bug_report_template.yaml";
const FEATURE_URL: &str = "https://github.com/vyges/community/issues/new?labels=enhancement";
const SPONSOR_URL: &str = "https://github.com/sponsors/vyges-ip";
const STAR_URL: &str = "https://github.com/vyges-tools/lvs";

fn link(label: &str, url: &str) {
    use std::io::IsTerminal;
    println!("{label}:\n  {url}");
    if std::io::stdout().is_terminal() {
        let opener = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let _ = std::process::Command::new(opener).arg(url).status();
    }
}

#[derive(Default)]
struct Cli {
    positionals: Vec<String>,
    out: Option<String>,
    json: bool,
    quiet: bool,
    verbose: bool,
    fail_on_mismatch: bool,
    help: bool,
    version: bool,
    bug_report: bool,
    feature_request: bool,
    sponsor: bool,
    star: bool,
    rules: Option<String>,
    deck: Option<String>,
    probe: Vec<String>,
    pdk: Option<String>,
    top: Option<String>,
}

/// Resolve a PDK collateral key (e.g. `lvs_device_rules`) to a concrete path via the
/// shared foundation resolver (the `pdk-store` adapter, with `$VYGES_PLUGIN`
/// fallback + detailed errors). See `vyges_layout::pdk::resolve`.
fn pdk_resolve(pdk: &str, key: &str) -> Result<String, String> {
    vyges_layout::pdk::resolve(pdk, key, None)
}

/// The device-recognition deck for `pdk`.
///
/// The key was renamed from `extract_rules` — a misnomer, since it reads as *parasitic*
/// extraction and this is LVS device recognition. pdk-store aliases the old name, so asking
/// for the new one is enough against a current pdk-store. The explicit fallback here covers
/// the other skew: a current vyges-lvs run against an *older* pdk-store on PATH, which knows
/// only the old key and would otherwise fail on a descriptor that is perfectly fine.
fn pdk_device_rules(pdk: &str) -> Result<String, String> {
    match pdk_resolve(pdk, "lvs_device_rules") {
        Ok(p) => Ok(p),
        Err(new_err) => pdk_resolve(pdk, "extract_rules").map_err(|_| new_err),
    }
}

fn parse_cli(args: &[String]) -> Cli {
    let mut c = Cli::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-o" => {
                c.out = args.get(i + 1).cloned();
                i += 1;
            }
            "--probe" => {
                c.probe.extend(args.get(i + 1).map(|v| v.split(',').map(String::from).collect::<Vec<_>>()).unwrap_or_default());
                i += 1;
            }
            "--deck" => {
                c.deck = args.get(i + 1).cloned();
                i += 1;
            }
            "--rules" => {
                c.rules = args.get(i + 1).cloned();
                i += 1;
            }
            "--pdk" => {
                c.pdk = args.get(i + 1).cloned();
                i += 1;
            }
            "--top" => {
                c.top = args.get(i + 1).cloned();
                i += 1;
            }
            "--json" => c.json = true,
            "--fail-on-mismatch" => c.fail_on_mismatch = true,
            "-q" | "--quiet" => c.quiet = true,
            "-v" | "--verbose" => c.verbose = true,
            "-h" | "--help" => c.help = true,
            "-V" | "--version" => c.version = true,
            "--bug-report" => c.bug_report = true,
            "--feature-request" => c.feature_request = true,
            "--sponsor" => c.sponsor = true,
            "--star" => c.star = true,
            other => c.positionals.push(other.to_string()),
        }
        i += 1;
    }
    c
}

/// Add `"report_path"` to a `--json` payload so the result says where its report landed.
///
/// String surgery rather than a JSON round-trip because this crate is std-only. Inserting
/// after the opening brace keeps every existing field untouched; an empty object gets no
/// trailing comma.
fn with_report_path(json: &str, path: Option<&str>) -> String {
    let (Some(p), Some(rest)) = (path, json.trim_start().strip_prefix('{')) else {
        return json.to_string();
    };
    let esc = p.replace('\\', "\\\\").replace('"', "\\\"");
    let sep = if rest.trim_start().starts_with('}') {
        ""
    } else {
        ","
    };
    format!("{{\"report_path\": \"{esc}\"{sep}{rest}")
}

/// Write the report, and — when `--json` — always put the machine payload on stdout.
///
/// `-o` used to redirect the JSON itself, so asking for the report file cost you the parsed
/// result: stdout carried only `wrote <path>`. Now the file still receives exactly what it
/// did before, the notice moves to stderr where status messages belong, and stdout keeps the
/// payload so a caller gets the verdict *and* the artifact.
fn write_out(text: &str, cli: &Cli) {
    match &cli.out {
        Some(path) => match std::fs::write(path, text) {
            Ok(_) => {
                if !cli.quiet {
                    eprintln!("wrote {path}");
                }
                if cli.json {
                    print!("{text}");
                }
            }
            Err(e) => {
                diag!("error: {path}: {e}");
                exit(1);
            }
        },
        None => print!("{text}"),
    }
}

/// Emit the vyges-events causal trail for the LVS verdict + each divergence — to stderr
/// (the report goes to stdout / -o). code=LVS-* is the clustering key; objects are the
/// device/port refs used for cross-stage co-reference.
fn emit_lvs_events(r: &LvsResult) {
    use vyges_events::{Event, Severity};
    let e = |sev, code: &str, msg: String, objs: Vec<String>| {
        vyges_events::emit(
            &Event::new("vyges-lvs", sev, msg)
                .with_code(code)
                .with_objects(objs),
        );
    };
    for d in &r.property_diffs {
        e(
            Severity::Warn,
            "LVS-PARAM",
            format!(
                "parameter '{}' differs on {} vs {}: {} vs {}",
                d.param, d.a_device, d.b_device, d.a_value, d.b_value
            ),
            vec![
                format!("device:{}", d.a_device),
                format!("device:{}", d.b_device),
            ],
        );
    }
    for (kind, a, b) in &r.device_kind_diff {
        e(
            Severity::Warn,
            "LVS-DEVCOUNT",
            format!("device-kind '{kind}' count differs: a={a} b={b}"),
            vec![format!("kind:{kind}")],
        );
    }
    for p in &r.only_in_a_ports {
        e(
            Severity::Warn,
            "LVS-PORT",
            format!("port only in layout: {p}"),
            vec![format!("port:{p}")],
        );
    }
    for p in &r.only_in_b_ports {
        e(
            Severity::Warn,
            "LVS-PORT",
            format!("port only in schematic: {p}"),
            vec![format!("port:{p}")],
        );
    }
    let note = r
        .note
        .as_deref()
        .map(|n| format!(" — {n}"))
        .unwrap_or_default();
    if r.matched {
        e(
            Severity::Info,
            "LVS-MATCH",
            format!(
                "LVS MATCH ({} devices, {} nets){}{}",
                r.a_devices,
                r.a_nets,
                if r.verified { " [verified]" } else { "" },
                note
            ),
            vec![],
        );
    } else {
        e(
            Severity::Error,
            "LVS-MISMATCH",
            format!("LVS MISMATCH{note}"),
            vec![],
        );
    }
}

fn emit(r: &LvsResult, cli: &Cli) -> ! {
    emit_lvs_events(r);
    let text = if cli.json {
        with_report_path(&engine::report_json(r), cli.out.as_deref())
    } else {
        engine::render_report(r)
    };
    write_out(&text, cli);
    if cli.fail_on_mismatch && !r.matched {
        if !cli.quiet {
            eprintln!("LVS MISMATCH");
        }
        exit(3);
    }
    exit(0);
}

// On Linux the whole binary (Rust, C and C++) allocates through TCMalloc, as the reference does: naming
// the crate links it in place of `malloc` and `operator new`. See Cargo.toml for the pin.
// Not when this file is built into the library as `cli_main` (feature `suite`): the suite's binaries link
// it themselves.
#[cfg(all(feature = "tcmalloc", not(feature = "suite")))]
extern crate vyges_tcmalloc_lib;

pub fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--describe") {
        // Machine-readable description of `run` for tooling that drives it.
        const DESCRIBE: &str = r#"{
  "schema": "vyges-tool-descriptor/1.1",
  "name": "lvs",
  "summary": "layout-vs-schematic comparison (job → report)",
  "maturity": "workflow-validated",
  "provenance_limitations": [
      "The job names the layout, schematic and extraction rules; input_hash covers the job path and arguments, not their contents, and SPICE `.include` chains are not followed."
  ],
  "invocation": {
    "args_template": ["run", "{job}"],
    "optional": [ { "arg": "out", "flag": "-o" } ],
    "emits_json": true
  },
  "inputs": {
    "type": "object",
    "required": ["job"],
    "properties": {
      "job": { "type": "string", "description": "the LVS job file" },
      "out": { "type": "string", "description": "write the report to FILE instead of stdout" }
    }
  },
  "artifacts": [ { "role": "lvs_report", "field": "report_path" } ],
  "assertion": {
    "id": "lvs-match",
    "field": "lvs_met",
    "pass_when": { "is_true": true },
    "summary_field": "note"
  },
  "consumes": ["gds", "schematic"]
}
"#;
        print!("{DESCRIBE}");
        return;
    }
    let cli = parse_cli(&args);

    if cli.bug_report {
        return link("Report a bug (central — vyges/community)", BUG_URL);
    }
    if cli.feature_request {
        return link("Request a feature (central — vyges/community)", FEATURE_URL);
    }
    if cli.sponsor {
        return link("Sponsor Vyges", SPONSOR_URL);
    }
    if cli.star {
        return link("Star vyges-lvs on GitHub ⭐", STAR_URL);
    }
    if cli.version {
        println!(
            "vyges-lvs {} ({})",
            vyges_lvs::VERSION,
            env!("VYGES_GIT_SHA")
        );
        println!("{}", vyges_lvs::COPYRIGHT);
        return;
    }
    let cmd = cli.positionals.first().cloned().unwrap_or_default();
    if cli.help || cmd.is_empty() {
        print!("{USAGE}");
        exit(if cmd.is_empty() && !cli.help { 2 } else { 0 });
    }

    match cmd.as_str() {
        "demo" => emit(&engine::demo(), &cli),
        "extract" => {
            let Some(gds) = cli.positionals.get(1) else {
                eprintln!("usage: vyges-lvs extract GDS --rules RULES [--top CELL] [-o out.spice]");
                exit(2);
            };
            // rules come from --rules, else are resolved from --pdk via pdk-store
            let rules_path = if let Some(r) = &cli.rules {
                r.clone()
            } else if let Some(p) = &cli.pdk {
                match pdk_device_rules(p) {
                    Ok(path) => path,
                    Err(e) => {
                        diag!("error: {e}");
                        exit(2);
                    }
                }
            } else {
                eprintln!("usage: vyges-lvs extract GDS (--rules RULES | --pdk NAME)");
                exit(2);
            };
            let rules = match vyges_lvs::extract::Rules::load(&rules_path) {
                Ok(r) => r,
                Err(e) => {
                    diag!("error: {e}");
                    exit(2);
                }
            };
            match vyges_lvs::extract::extract_file(gds, cli.top.as_deref(), &rules) {
                Ok(nl) => {
                    let spice = vyges_lvs::extract::to_spice(&nl);
                    match &cli.out {
                        Some(p) => std::fs::write(p, &spice).unwrap_or_else(|e| {
                            diag!("error: {p}: {e}");
                            exit(1);
                        }),
                        None => print!("{spice}"),
                    }
                    if cli.verbose {
                        eprintln!(
                            "extracted {} device(s), {} port(s)",
                            nl.devices.len(),
                            nl.ports.len()
                        );
                    }
                }
                Err(e) => {
                    diag!("error: {e}");
                    exit(1);
                }
            }
        }
        "deck-extract" => {
            let (Some(gds), Some(deck)) = (cli.positionals.get(1), cli.deck.as_ref()) else {
                eprintln!("usage: vyges-lvs deck-extract GDS --deck DECK [--top CELL] [-o OUT]");
                exit(2);
            };
            let d = match vyges_lvs::lvs_deck::LvsDeck::read(std::path::Path::new(deck), &std::env::vars().collect()) {
                Ok(d) => d,
                Err(e) => {
                    diag!("error: {deck}: {e}");
                    exit(2);
                }
            };
            let lib = match vyges_lvs::layout::gds::Library::load_any(gds) {
                Ok(l) => l,
                Err(e) => {
                    diag!("error: {gds}: {e}");
                    exit(2);
                }
            };
            match vyges_lvs::deck_extract::extract_probed(&lib, cli.top.as_deref(), &d, &cli.probe) {
                Ok(x) => write_out(&vyges_lvs::deck_extract::to_spice(&x), &cli),
                Err(e) => {
                    diag!("error: {e}");
                    exit(1);
                }
            }
        }
        "deck-inventory" => {
            let Some(deck) = cli.positionals.get(1) else {
                eprintln!("usage: vyges-lvs deck-inventory DECK [-o OUT]");
                exit(2);
            };
            match vyges_lvs::lvs_deck::LvsDeck::read(std::path::Path::new(deck), &std::env::vars().collect()) {
                Ok(d) => write_out(&d.inventory(), &cli),
                Err(e) => {
                    diag!("error: {deck}: {e}");
                    exit(2);
                }
            }
        }
        "check" => {
            let Some(path) = cli.positionals.get(1) else {
                eprintln!("usage: vyges-lvs check JOB");
                exit(2);
            };
            match LvsJob::load(path) {
                Ok(j) => println!(
                    "OK  layout={} schematic={} top={}",
                    j.layout_gds
                        .as_deref()
                        .or(j.layout.as_deref())
                        .unwrap_or("?"),
                    j.schematic,
                    j.top.as_deref().unwrap_or("(top-level)")
                ),
                Err(e) => {
                    diag!("error: {e}");
                    exit(2);
                }
            }
        }
        "run" => {
            let Some(path) = cli.positionals.get(1) else {
                eprintln!("usage: vyges-lvs run JOB [-o OUT]");
                exit(2);
            };
            let mut job = match LvsJob::load(path) {
                Ok(j) => j,
                Err(e) => {
                    diag!("error: {e}");
                    exit(2);
                }
            };
            // native extraction needs `rules`; if absent, resolve from the job's
            // `pdk:` (or --pdk) via pdk-store — so a job can name a PDK, not a path.
            if job.rules.is_none() && job.layout_gds.is_some() {
                if let Some(p) = job.pdk.clone().or_else(|| cli.pdk.clone()) {
                    match pdk_device_rules(&p) {
                        Ok(path) => job.rules = Some(path),
                        Err(e) => {
                            diag!("error: {e}");
                            exit(2);
                        }
                    }
                }
            }
            if cli.verbose {
                let src = job
                    .layout_gds
                    .as_deref()
                    .or(job.layout.as_deref())
                    .unwrap_or("?");
                eprintln!("comparing {} vs {}", src, job.schematic);
            }
            match engine::run_job(&job) {
                Ok(r) => emit(&r, &cli),
                Err(e) => {
                    diag!("error: {e}");
                    exit(1);
                }
            }
        }
        other => {
            eprintln!("vyges-lvs: unknown command {other:?}\n");
            print!("{USAGE}");
            exit(2);
        }
    }
}
