//! `cargo heft rebuild`: what an edit to each workspace crate costs, and
//! what to change so that edits rebuild less.
//!
//! For each workspace crate it appends one unused constant to the crate's
//! root file, runs `cargo build`, counts the crates Cargo recompiles and the
//! seconds it takes, and cuts the constant off again. The time of a
//! rebuild after an edit depends far more on how many crates sit downstream
//! of the edited one than on any profile setting, so that is what it shows.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

const USAGE: &str = "\
Usage: cargo heft rebuild [--top <N>] [--json] [-- <cargo build args>]

  --top <N>   time the N workspace crates with the most dependents (default 10)
  --json      machine-readable output
  -- <args>   extra arguments for `cargo build`, such as `--features x`

Each timed crate gets one unused constant appended to its root file, and cut
off again afterwards, even on Ctrl-C. Edits you save meanwhile are kept, but
they count in the timing.";

/// A constant without a name needs no `allow`, which `#![forbid(dead_code)]`
/// would reject, and does not clash with a second one.
const PROBE: &str = "\nconst _: () = (); // added by `cargo heft rebuild`\n";

#[derive(Debug)]
struct Member {
    name: String,
    src: PathBuf,
    /// Workspace crates that use this one directly (normal or build deps).
    direct: Vec<String>,
    /// Workspace crates that use it, directly or not.
    dependents: usize,
    /// Built by a plain `cargo build` (a default member, or no list given).
    default: bool,
}

/// Workspace crates from `cargo metadata`, with who depends on whom.
/// Dev-dependencies are left out: `cargo build` does not build tests.
fn members(meta: &serde_json::Value) -> Result<Vec<Member>, String> {
    let bad = || "unexpected `cargo metadata` output".to_string();
    let ws: BTreeSet<&str> = meta["workspace_members"]
        .as_array()
        .ok_or_else(bad)?
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    let defaults: Option<BTreeSet<&str>> = meta["workspace_default_members"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect());
    let mut name = HashMap::new();
    let mut src = HashMap::new();
    for p in meta["packages"].as_array().ok_or_else(bad)? {
        let Some(id) = p["id"].as_str().filter(|id| ws.contains(id)) else {
            continue;
        };
        name.insert(id, p["name"].as_str().unwrap_or(id).to_string());
        let targets = p["targets"].as_array().ok_or_else(bad)?;
        let kind = |t: &serde_json::Value, k: &str| {
            t["kind"]
                .as_array()
                .is_some_and(|ks| ks.iter().any(|x| x.as_str().is_some_and(|x| x.contains(k))))
        };
        let root = targets
            .iter()
            .find(|t| kind(t, "lib") || kind(t, "proc-macro"))
            .or_else(|| targets.iter().find(|t| kind(t, "bin")));
        if let Some(path) = root.and_then(|t| t["src_path"].as_str()) {
            src.insert(id, PathBuf::from(path));
        }
    }
    // users[x] = workspace crates that depend on x directly
    let mut users: HashMap<&str, BTreeSet<&str>> = HashMap::new();
    for node in meta["resolve"]["nodes"].as_array().ok_or_else(bad)? {
        let Some(id) = node["id"].as_str().filter(|id| ws.contains(id)) else {
            continue;
        };
        for dep in node["deps"].as_array().into_iter().flatten() {
            let Some(pkg) = dep["pkg"].as_str().filter(|p| ws.contains(p)) else {
                continue;
            };
            let built = dep["dep_kinds"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|k| k["kind"].is_null() || k["kind"].as_str() == Some("build"));
            if built {
                users.entry(pkg).or_default().insert(id);
            }
        }
    }
    let mut out = Vec::new();
    for &id in &ws {
        let Some(src) = src.get(id) else { continue };
        let mut seen = BTreeSet::new();
        let mut stack = vec![id];
        while let Some(x) = stack.pop() {
            for &u in users.get(x).into_iter().flatten() {
                if seen.insert(u) {
                    stack.push(u);
                }
            }
        }
        let mut direct: Vec<String> = users
            .get(id)
            .into_iter()
            .flatten()
            .map(|u| name[u].clone())
            .collect();
        direct.sort();
        out.push(Member {
            name: name[id].clone(),
            src: src.clone(),
            direct,
            dependents: seen.len(),
            default: defaults.as_ref().is_none_or(|d| d.contains(id)),
        });
    }
    out.sort_by(|a, b| b.dependents.cmp(&a.dependents).then(a.name.cmp(&b.name)));
    Ok(out)
}

/// A file with the probe at its end, which is cut off again however the
/// measurement ends. The rest of the file is never written, so an edit saved
/// meanwhile stays, and no failure can cost the user their source.
#[derive(Debug)]
struct Probe {
    path: PathBuf,
}

impl Probe {
    fn place(path: &Path) -> Result<Probe, String> {
        let add = || {
            cut_probe(path)?; // left by a run that was killed
            let mut file = OpenOptions::new().append(true).open(path)?;
            let len = file.metadata()?.len();
            file.write_all(PROBE.as_bytes())
                .inspect_err(|_| drop(file.set_len(len))) // a full disk
        };
        add().map_err(|e: io::Error| format!("{}: {e}", path.display()))?;
        Ok(Probe { path: path.into() })
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        if let Err(e) = cut_probe(&self.path) {
            eprintln!("cargo-heft: could not restore {}: {e}", self.path.display());
        }
    }
}

/// Cuts the probe off the end of a file, if it is there.
fn cut_probe(path: &Path) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let mut text = Vec::new();
    file.read_to_end(&mut text)?;
    if text.ends_with(PROBE.as_bytes()) {
        return file.set_len((text.len() - PROBE.len()) as u64);
    }
    if String::from_utf8_lossy(&text).contains(PROBE.trim()) {
        return Err(io::Error::other(
            "the line added by `cargo heft rebuild` is no longer at its end; remove it by hand",
        ));
    }
    Ok(())
}

/// Call it only when no file has a probe: exiting runs no destructor.
fn stop_if_interrupted() {
    if let Some(code) = crate::interrupt::exit_code() {
        eprintln!("interrupted; every file was put back");
        std::process::exit(code);
    }
}

struct Built {
    seconds: f64,
    /// How many crates were compiled.
    rebuilt: usize,
    /// `None` if Cargo did not say.
    profile: Option<String>,
}

fn build(extra: &[OsString]) -> Result<Built, String> {
    let start = Instant::now();
    let out = crate::cargo()
        // Unlike the "Compiling" lines, the messages are there when Cargo is
        // quiet. Errors still go to stderr, as text.
        .args(["build", "--message-format=json-render-diagnostics"])
        .args(extra)
        .env("CARGO_TERM_COLOR", "never")
        .env("CARGO_TERM_QUIET", "false") // a quiet Cargo does not name the profile
        .output()
        .map_err(|e| format!("could not run cargo build: {e}"))?;
    let seconds = start.elapsed().as_secs_f64();
    if !out.status.success() {
        return Err(format!(
            "cargo build failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    // A crate with a build script gives several artifacts: count it once.
    let compiled: BTreeSet<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|m| m["reason"] == "compiler-artifact" && m["fresh"] == false)
        .filter_map(|m| m["package_id"].as_str().map(String::from))
        .collect();
    Ok(Built {
        seconds,
        rebuilt: compiled.len(),
        profile: crate::named_profile(&out.stderr),
    })
}

struct Row<'m> {
    member: &'m Member,
    seconds: f64,
    rebuilt: usize,
}

pub fn run(mut args: impl Iterator<Item = OsString>) -> Result<(), String> {
    let (mut top, mut json, mut extra) = (10usize, false, Vec::new());
    while let Some(a) = args.next() {
        match a.to_string_lossy().as_ref() {
            "--top" => {
                top = args
                    .next()
                    .and_then(|n| n.to_str().and_then(|n| n.parse().ok()))
                    .filter(|&n| n > 0)
                    .ok_or_else(|| format!("--top needs a whole number above 0\n{USAGE}"))?;
            }
            "--json" => json = true,
            // Cargo's output is not shown anyway, and `build` reads it.
            "--" => {
                extra = args
                    .by_ref()
                    .filter(|a| a != "--quiet" && a != "-q")
                    .collect()
            }
            "-h" | "--help" => {
                say!("{USAGE}");
                return Ok(());
            }
            other => return Err(format!("unknown argument `{other}`\n{USAGE}")),
        }
    }
    crate::interrupt::catch();
    let out = crate::cargo()
        .args(["metadata", "--format-version", "1"])
        .output()
        .map_err(|e| format!("could not run cargo metadata: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "cargo metadata failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let meta: serde_json::Value =
        serde_json::from_slice(&out.stdout).map_err(|e| format!("cargo metadata: {e}"))?;
    let all = members(&meta)?;
    eprintln!("building once so the timings start from an up-to-date target directory");
    let untimed = || {
        let result = build(&extra);
        stop_if_interrupted();
        result
    };
    let profile = untimed()?.profile;
    let timed = |m: &Member| -> Result<Built, String> {
        let probe = Probe::place(&m.src)?;
        let result = build(&extra);
        drop(probe);
        stop_if_interrupted();
        let r = result?;
        // The restored file is newer than this build: build again, untimed,
        // or the next crate's timing would include recompiling this one.
        untimed()?;
        Ok(r)
    };
    // The crates with most dependents first.
    let mut rows = Vec::new();
    let mut skipped = Vec::new();
    let head = all.len().min(top);
    for (i, m) in all[..head].iter().enumerate() {
        eprintln!("timing {}/{head}: an edit to {}", i + 1, m.name);
        let Built {
            seconds, rebuilt, ..
        } = timed(m)?;
        if rebuilt == 0 {
            skipped.push(m.name.as_str()); // not part of this `cargo build`
            continue;
        }
        rows.push(Row {
            member: m,
            seconds,
            rebuilt,
        });
    }
    // Then the floor to compare against: the built crate with fewest
    // dependents, which is what an edit costs when nothing sits downstream.
    for m in all[head..].iter().rev().filter(|m| m.default).take(3) {
        eprintln!("timing the floor: an edit to {}", m.name);
        let Built {
            seconds, rebuilt, ..
        } = timed(m)?;
        if rebuilt == 0 {
            skipped.push(m.name.as_str());
            continue;
        }
        rows.push(Row {
            member: m,
            seconds,
            rebuilt,
        });
        break;
    }
    rows.sort_by(|a, b| b.seconds.total_cmp(&a.seconds));
    if !skipped.is_empty() {
        eprintln!(
            "not built by this `cargo build` (pass features or -p after --): {}",
            skipped.join(", ")
        );
    }

    if json {
        let crates: Vec<_> = rows
            .iter()
            .map(|r| {
                serde_json::json!({
                    "name": r.member.name,
                    "dependents": r.member.dependents,
                    "direct_dependents": r.member.direct,
                    "crates_rebuilt": r.rebuilt,
                    "rebuild_seconds": r.seconds,
                })
            })
            .collect();
        say!(
            "{:#}",
            serde_json::json!({ "schema_version": crate::SCHEMA_VERSION, "profile": profile, "workspace_crates": all.len(), "crates": crates })
        );
        return Ok(());
    }
    print_report(&rows, profile.as_deref(), all.len(), all.len() > head + 1);
    Ok(())
}

fn print_report(rows: &[Row], profile: Option<&str>, workspace: usize, untimed: bool) {
    let profile = profile.map_or(String::new(), |p| format!(" with the `{p}` profile"));
    say!("rebuild after a one-line edit{profile}, by the crate edited (slowest first)\n");
    say!(
        "  {:<28} {:>10} {:>9} {:>9}",
        "edited crate",
        "dependents",
        "rebuilt",
        "time"
    );
    for r in rows {
        say!(
            "  {:<28} {:>10} {:>9} {:>8.1}s",
            r.member.name,
            r.member.dependents,
            r.rebuilt,
            r.seconds
        );
    }
    if untimed {
        say!(
            "  ({} of {workspace} workspace crates timed; --top to time more)",
            rows.len()
        );
    }
    let (Some(worst), Some(best)) = (rows.first(), rows.last()) else {
        return;
    };
    say!("\nwhat to change");
    if worst.rebuilt <= 1 || rows.len() == 1 {
        say!("  an edit rebuilds only the crate edited: the crate graph adds nothing here.");
        say!("  what is left is the compiler and the linker; `cargo heft --what-if` measures");
        say!("  what each profile setting saves.");
        return;
    }
    say!(
        "  an edit to `{}` costs {:.1}s because {} crates are compiled again after it,",
        worst.member.name,
        worst.seconds,
        worst.rebuilt
    );
    say!(
        "  against {:.1}s for `{}`. That gap comes from the crate graph, not the compiler.",
        best.seconds,
        best.member.name
    );
    if !worst.member.direct.is_empty() {
        let d = &worst.member.direct;
        let more = if d.len() > 8 {
            format!(" and {} more", d.len() - 8)
        } else {
            String::new()
        };
        say!(
            "  crates that use `{}` directly: {}{more}",
            worst.member.name,
            d[..d.len().min(8)].join(", ")
        );
    }
    say!(
        "  - move the parts of `{}` that change often into their own crate,",
        worst.member.name
    );
    say!("    so that an edit there reaches only the crates that need it;");
    say!("  - a crate above that uses only a few types from it can depend on a smaller");
    say!("    crate that holds just those types;");
    say!("  - edits there are the ones to batch before building.");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn dependents_follow_build_edges_and_skip_dev_ones() {
        // core <- mid <- app, and tool uses core only as a dev-dependency.
        let pkg = |id: &str| serde_json::json!({ "id": id, "name": id, "targets": [{ "kind": ["lib"], "src_path": format!("/{id}/lib.rs") }] });
        let dep = |pkg: &str, kind: serde_json::Value| serde_json::json!({ "pkg": pkg, "dep_kinds": [{ "kind": kind }] });
        let meta = serde_json::json!({
            "workspace_members": ["core", "mid", "app", "tool"],
            "workspace_default_members": ["core", "mid", "app"],
            "packages": [pkg("core"), pkg("mid"), pkg("app"), pkg("tool")],
            "resolve": { "nodes": [
                { "id": "core", "deps": [] },
                { "id": "mid", "deps": [dep("core", serde_json::Value::Null)] },
                { "id": "app", "deps": [dep("mid", serde_json::json!("build"))] },
                { "id": "tool", "deps": [dep("core", serde_json::json!("dev"))] },
            ]}
        });
        let m = members(&meta).unwrap();
        let get = |n: &str| m.iter().find(|x| x.name == n).unwrap();
        assert_eq!(get("core").dependents, 2);
        assert_eq!(get("core").direct, vec!["mid".to_string()]);
        assert_eq!(get("mid").dependents, 1);
        assert_eq!(get("tool").dependents, 0);
        assert_eq!(m[0].name, "core"); // most dependents first
        assert!(get("app").default && !get("tool").default);
    }

    #[test]
    fn a_probe_puts_the_file_back_byte_for_byte() {
        let dir = std::env::temp_dir().join(format!("heft-probe-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let f = dir.join("lib.rs");
        fs::write(&f, b"pub fn a() {}").unwrap();
        {
            let _p = Probe::place(&f).unwrap();
            assert!(fs::read_to_string(&f).unwrap().contains(PROBE));
        }
        assert_eq!(fs::read(&f).unwrap(), b"pub fn a() {}");

        // Code after the probe: say so, and leave the file alone.
        let moved = format!("pub fn a() {{}}{PROBE}pub fn b() {{}}");
        fs::write(&f, &moved).unwrap();
        assert!(Probe::place(&f).unwrap_err().contains("by hand"));
        assert_eq!(fs::read_to_string(&f).unwrap(), moved);
        let _ = fs::remove_dir_all(&dir);
    }
}
