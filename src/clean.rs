//! `cargo heft clean`: a cleaning plan, dry run only. It measures what
//! `cargo heft disk` measures and lists what could go, grouped by the command
//! that removes it. Nothing is removed. See docs/clean.md.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::disk::{self, Class, Home, Part};
use crate::human;

/// Version of `cargo heft clean --json`: raised when a key is removed or
/// renamed or a value changes meaning.
const CLEAN_SCHEMA_VERSION: u32 = 1;

/// One path the plan would free.
pub struct Item {
    pub path: PathBuf,
    pub bytes: u64,
    pub category: String,
    pub class: Class,
}

/// What a removal costs, in one word.
fn risk(class: Class) -> &'static str {
    match class {
        Class::Rebuilt => "low",
        Class::Download => "medium",
        Class::Keep => "never",
    }
}

/// The category of a part: the Cargo home part, a toolchain, or a target
/// directory.
fn category(home: &Home, part: &Part) -> String {
    match home.title {
        "Cargo home" => part.name.clone(),
        "rustup home" => "toolchain".to_string(),
        _ => "target directory".to_string(),
    }
}

/// Whether `--exclude <x>` names this part: its name in the inventory
/// (`registry/src`, `toolchains/1.80.0-x`, a project directory), a
/// toolchain directory alone (`1.80.0-x`), its path, or a directory above it.
fn excluded(excludes: &[String], part: &Part, path: &Path) -> bool {
    excludes.iter().any(|x| {
        let p = Path::new(x);
        let real = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        *x == part.name
            || part.name.strip_prefix("toolchains/") == Some(x.as_str())
            || path.starts_with(p)
            || path.starts_with(&real)
    })
}

pub struct Plan {
    /// One entry per command, with the paths it would free, largest first.
    pub actions: Vec<(String, Vec<Item>)>,
    pub excluded: Vec<Item>,
    pub warnings: Vec<String>,
    pub unreadable: Vec<PathBuf>,
}

impl Plan {
    pub fn would_free(&self) -> u64 {
        self.actions
            .iter()
            .flat_map(|(_, items)| items)
            .map(|i| i.bytes)
            .sum()
    }
}

/// The plan over `homes` for the classes in `want`. `keep` parts (installed
/// tools, settings, credentials, toolchains in use, unrecognised files) are
/// never in it, whatever is asked.
pub fn plan(homes: &[Home], unreadable: Vec<PathBuf>, want: &[Class], excludes: &[String]) -> Plan {
    let mut actions: Vec<(String, Vec<Item>)> = Vec::new();
    let mut excluded_items = Vec::new();
    for h in homes.iter().filter(|h| h.found) {
        // Cargo gives project paths relative to the searched directory.
        let base = h.path.canonicalize().unwrap_or_else(|_| h.path.clone());
        for p in &h.parts {
            if p.class == Class::Keep || !want.contains(&p.class) || p.bytes == 0 {
                continue;
            }
            let Some(command) = p.command.clone() else {
                continue;
            };
            let item = Item {
                path: base.join(&p.name),
                bytes: p.bytes,
                category: category(h, p),
                class: p.class,
            };
            if excluded(excludes, p, &item.path) {
                excluded_items.push(item);
                continue;
            }
            match actions.iter_mut().find(|(c, _)| *c == command) {
                Some((_, items)) => items.push(item),
                None => actions.push((command, vec![item])),
            }
        }
    }
    for (_, items) in &mut actions {
        items.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.path.cmp(&b.path)));
    }
    let total = |items: &Vec<Item>| items.iter().map(|i| i.bytes).sum::<u64>();
    actions.sort_by(|a, b| total(&b.1).cmp(&total(&a.1)).then(a.0.cmp(&b.0)));

    let mut warnings = Vec::new();
    let has = |c: Class| actions.iter().flat_map(|(_, i)| i).any(|i| i.class == c);
    if has(Class::Download) {
        warnings.push(
            "download: the next build fetches these again; offline builds fail until then"
                .to_string(),
        );
    }
    if actions.iter().any(|(c, _)| c.contains("clean gc")) {
        warnings.push(
            "`cargo clean gc` is nightly-only and removes cache entries by age; \
             this plan counts everything under those paths"
                .to_string(),
        );
    }
    if !unreadable.is_empty() {
        warnings.push(format!(
            "{} path(s) could not be read and are not counted, such as {}",
            unreadable.len(),
            unreadable[0].display()
        ));
    }
    Plan {
        actions,
        excluded: excluded_items,
        warnings,
        unreadable,
    }
}

fn item_json(i: &Item) -> serde_json::Value {
    serde_json::json!({
        "path": i.path.to_string_lossy(),
        "bytes": i.bytes,
        "category": i.category,
        "class": i.class.label(),
        "risk": risk(i.class),
    })
}

fn json_report(plan: &Plan, want: &[Class]) -> serde_json::Value {
    serde_json::json!({
        "schema_version": CLEAN_SCHEMA_VERSION,
        "dry_run": true,
        "classes": want.iter().map(|c| c.label()).collect::<Vec<_>>(),
        "would_free_bytes": plan.would_free(),
        "actions": plan.actions.iter().map(|(command, items)| serde_json::json!({
            "command": command,
            "bytes": items.iter().map(|i| i.bytes).sum::<u64>(),
            "paths": items.iter().map(item_json).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "excluded": plan.excluded.iter().map(item_json).collect::<Vec<_>>(),
        "warnings": plan.warnings,
        "unreadable": plan.unreadable.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(),
    })
}

pub fn run(args: impl Iterator<Item = OsString>) -> Result<(), String> {
    const USAGE: &str = "Usage: cargo heft clean [--rebuilt] [--download] [--exclude <NAME|PATH>]...\n                        \
        [--projects <DIR>]... [--json]\n\n  \
        Prints a cleaning plan: what could be removed from the Cargo home, the\n  \
        rustup home and, with --projects, target directories, grouped by the\n  \
        command that removes it. A dry run: nothing is removed.\n\n  \
        --rebuilt         parts recreated on this machine without the network\n                    \
        (the default when neither class is named)\n  \
        --download        parts the next build fetches again\n  \
        --exclude <X>     leave out a part by name (registry/src, a toolchain)\n                    \
        or by path (repeatable)\n  \
        --projects <DIR>  also the target directories of the workspaces under DIR\n  \
        --json            machine-readable output (schema in docs/clean.md)\n\n  \
        Never in the plan: bin/, settings and credentials, toolchains in use\n  \
        (default, override, RUSTUP_TOOLCHAIN, rust-toolchain.toml) and files\n  \
        cargo-heft does not recognise.";
    let (mut json, mut want) = (false, Vec::new());
    let (mut excludes, mut project_dirs) = (Vec::new(), Vec::new());
    let mut args = args.peekable();
    while let Some(a) = args.next() {
        let s = a.to_string_lossy().into_owned();
        let (flag, inline) = match s.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (s.clone(), None),
        };
        let mut value = |flag: &str| {
            inline
                .clone()
                .or_else(|| args.next().map(|v| v.to_string_lossy().into_owned()))
                .ok_or_else(|| format!("{flag} needs a value\n{USAGE}"))
        };
        match flag.as_str() {
            "--rebuilt" => want.push(Class::Rebuilt),
            "--download" => want.push(Class::Download),
            "--exclude" => excludes.push(value("--exclude")?),
            "--projects" => project_dirs.push(PathBuf::from(value("--projects")?)),
            "--json" => json = true,
            "-h" | "--help" => {
                say!("{USAGE}");
                return Ok(());
            }
            _ => {
                return Err(format!(
                    "unknown argument `{s}` for `cargo heft clean`\n{USAGE}"
                ));
            }
        }
    }
    if want.is_empty() {
        want.push(Class::Rebuilt);
    }
    let (homes, unreadable) = disk::inventory(
        disk::home_dir("CARGO_HOME", ".cargo")?,
        disk::home_dir("RUSTUP_HOME", ".rustup")?,
        project_dirs,
    );
    let plan = plan(&homes, unreadable, &want, &excludes);
    if json {
        say!("{:#}", json_report(&plan, &want));
        return Ok(());
    }
    let classes: Vec<&str> = want.iter().map(|c| c.label()).collect();
    say!(
        "Cleaning plan ({}), dry run: nothing was removed.\nWould free {}.\n",
        classes.join(" and "),
        human(plan.would_free())
    );
    if plan.actions.is_empty() {
        say!("  nothing to clean in these classes\n");
    }
    for (command, items) in &plan.actions {
        say!(
            "{command}  ({})",
            human(items.iter().map(|i| i.bytes).sum())
        );
        for i in items {
            say!(
                "  {:>10}  {:<8}  {:<6}  {}  [{}]",
                human(i.bytes),
                i.class.label(),
                risk(i.class),
                i.path.display(),
                i.category
            );
        }
        say!("");
    }
    if !plan.excluded.is_empty() {
        say!("Excluded:");
        for i in &plan.excluded {
            say!("  {:>10}  {}", human(i.bytes), i.path.display());
        }
        say!("");
    }
    if !want.contains(&Class::Download) {
        say!("Add --download for the caches and toolchains the next build fetches again.");
    }
    say!(
        "Never planned: bin/, settings and credentials, toolchains in use, and files\n\
         cargo-heft does not recognise."
    );
    for w in &plan.warnings {
        eprintln!("cargo-heft: warning: {w}");
    }
    Ok(())
}
