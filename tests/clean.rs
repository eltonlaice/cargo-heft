//! `cargo heft clean`: the dry-run cleaning plan, on homes these tests lay
//! out themselves.

mod common;

use std::fs;
use std::path::Path;

use common::*;

fn file(path: &Path, bytes: usize) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, vec![7u8; bytes]).unwrap();
}

/// Both homes, with a default toolchain, an older one, an installed tool,
/// credentials and a config file.
fn homes(root: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let (cargo, rustup) = (root.join("cargo"), root.join("rustup"));
    file(&cargo.join("registry/index/idx"), 10_000);
    file(&cargo.join("registry/cache/a.crate"), 20_000);
    file(&cargo.join("registry/src/a/lib.rs"), 30_000);
    file(&cargo.join("git/db/repo/pack"), 40_000);
    file(&cargo.join("git/checkouts/repo/x.rs"), 50_000);
    file(&cargo.join("bin/tool"), 60_000);
    file(&cargo.join("credentials.toml"), 100);
    file(&cargo.join("config.toml"), 100);
    file(&rustup.join("toolchains/stable-x/lib/libstd.rlib"), 70_000);
    file(&rustup.join("toolchains/1.80.0-x/lib/libstd.rlib"), 80_000);
    fs::write(
        rustup.join("settings.toml"),
        "version = \"12\"\ndefault_toolchain = \"stable-x\"\n",
    )
    .unwrap();
    (cargo, rustup)
}

fn clean_in(dir: &Path, cargo: &Path, rustup: &Path, args: &[&str]) -> Outcome {
    let (c, r) = (cargo.to_str().unwrap(), rustup.to_str().unwrap());
    let mut all = vec!["clean"];
    all.extend_from_slice(args);
    run_with(
        dir,
        &all,
        &[("CARGO_HOME", c), ("RUSTUP_HOME", r)],
        &["RUSTUP_TOOLCHAIN"],
    )
}

fn clean(cargo: &Path, rustup: &Path, args: &[&str]) -> serde_json::Value {
    let mut a = args.to_vec();
    a.push("--json");
    clean_in(&repo(), cargo, rustup, &a).json()
}

/// Every path in the plan, with its category.
fn planned(v: &serde_json::Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = v["actions"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|a| a["paths"].as_array().unwrap().clone())
        .map(|p| {
            (
                p["path"].as_str().unwrap().to_string(),
                p["category"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    out.sort();
    out
}

fn categories(v: &serde_json::Value) -> Vec<String> {
    let mut c: Vec<String> = planned(v).into_iter().map(|(_, c)| c).collect();
    c.sort();
    c.dedup();
    c
}

#[test]
fn by_default_only_what_is_rebuilt_without_the_network() {
    let t = TempDir::new("clean-default");
    let (cargo, rustup) = homes(t.path());
    let v = clean(&cargo, &rustup, &[]);
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["dry_run"], true);
    assert_eq!(v["classes"], serde_json::json!(["rebuilt"]));
    assert_eq!(categories(&v), ["git/checkouts", "registry/src"]);
    let sum: u64 = v["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["bytes"].as_u64().unwrap())
        .sum();
    assert_eq!(v["would_free_bytes"].as_u64().unwrap(), sum);
    assert!(sum >= 80_000, "{sum}");
}

#[test]
fn download_adds_caches_and_toolchains_not_in_use() {
    let t = TempDir::new("clean-download");
    let (cargo, rustup) = homes(t.path());
    let v = clean(&cargo, &rustup, &["--rebuilt", "--download"]);
    assert_eq!(
        categories(&v),
        [
            "git/checkouts",
            "git/db",
            "registry/cache",
            "registry/index",
            "registry/src",
            "toolchain"
        ]
    );
    let paths: Vec<String> = planned(&v).into_iter().map(|(p, _)| p).collect();
    assert!(paths.iter().any(|p| p.ends_with("1.80.0-x")), "{paths:?}");
    let cmds: Vec<&str> = v["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["command"].as_str().unwrap())
        .collect();
    assert!(
        cmds.contains(&"rustup toolchain uninstall 1.80.0-x"),
        "{cmds:?}"
    );
    let w = v["warnings"].to_string();
    assert!(w.contains("offline builds fail"), "{w}");
}

#[test]
fn never_plans_tools_settings_credentials_or_toolchains_in_use() {
    let t = TempDir::new("clean-never");
    let (cargo, rustup) = homes(t.path());
    let v = clean(&cargo, &rustup, &["--rebuilt", "--download"]);
    for (path, _) in planned(&v) {
        for kept in [
            "bin",
            "credentials.toml",
            "config.toml",
            "stable-x",
            "settings.toml",
        ] {
            assert!(!path.ends_with(kept), "{path} is planned");
        }
    }

    // A toolchain pinned by rust-toolchain.toml here is kept as well.
    let project = t.join("project");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"1.80.0\"\n",
    )
    .unwrap();
    let pinned = clean_in(&project, &cargo, &rustup, &["--download", "--json"]).json();
    assert!(
        !planned(&pinned)
            .iter()
            .any(|(p, _)| p.ends_with("1.80.0-x")),
        "{pinned}"
    );
}

#[test]
fn exclude_by_name_toolchain_or_path() {
    let t = TempDir::new("clean-exclude");
    let (cargo, rustup) = homes(t.path());
    let src = cargo.join("registry/src");
    let v = clean(
        &cargo,
        &rustup,
        &[
            "--rebuilt",
            "--download",
            "--exclude",
            "git/checkouts",
            "--exclude=1.80.0-x",
            "--exclude",
            src.to_str().unwrap(),
        ],
    );
    assert_eq!(
        categories(&v),
        ["git/db", "registry/cache", "registry/index"]
    );
    let excluded: Vec<&str> = v["excluded"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["category"].as_str().unwrap())
        .collect();
    assert_eq!(excluded.len(), 3, "{excluded:?}");
}

#[test]
fn nothing_is_removed_and_the_text_says_so() {
    let t = TempDir::new("clean-dry");
    let (cargo, rustup) = homes(t.path());
    let out = clean_in(&repo(), &cargo, &rustup, &["--rebuilt", "--download"]);
    out.assert_ok();
    assert!(
        out.stdout.contains("dry run: nothing was removed"),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("rustup toolchain uninstall 1.80.0-x"),
        "{}",
        out.stdout
    );
    for p in [
        "registry/src/a/lib.rs",
        "git/checkouts/repo/x.rs",
        "registry/cache/a.crate",
    ] {
        assert!(cargo.join(p).is_file(), "{p} was removed");
    }
    assert!(rustup.join("toolchains/1.80.0-x").is_dir());
}

#[test]
fn unknown_arguments_and_missing_values_fail() {
    run(&["clean", "--force"]).assert_failed();
    run(&["clean", "--exclude"]).assert_failed();
}
