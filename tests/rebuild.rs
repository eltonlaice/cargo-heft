//! `cargo heft rebuild` edits the user's source files. However a run ends,
//! only its own line may come out of them again.

mod common;

use std::fs;
use std::path::Path;
use std::process::Command;

use common::*;

const CORE: &str = "pub fn a() -> u8 { 1 }\n";
const PROBE: &str = "\nconst _: () = (); // added by `cargo heft rebuild`\n";

/// A workspace of two crates, `app` using `corelib`.
fn workspace(dir: &Path) {
    let write = |path: &str, text: &str| {
        let path = dir.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"core\", \"app\"]\nresolver = \"2\"\n",
    );
    let package = |name: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n")
    };
    write("core/Cargo.toml", &package("corelib"));
    write("core/src/lib.rs", CORE);
    let deps = "[dependencies]\ncorelib = { path = \"../core\" }\n";
    write("app/Cargo.toml", &(package("app") + deps));
    // No newline at the end: the file must still come back as it was.
    write("app/src/main.rs", "fn main() { corelib::a(); }");
}

fn rebuild(dir: &Path) -> Command {
    let mut cmd = Command::new(BIN);
    cmd.current_dir(dir)
        .args(["rebuild", "--json"])
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .env_remove("RUSTC_WRAPPER");
    cmd
}

/// Stdout of a run that must succeed.
fn stdout(cmd: &mut Command) -> String {
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn core(dir: &Path) -> String {
    fs::read_to_string(dir.join("core/src/lib.rs")).unwrap()
}

#[test]
fn every_file_is_put_back_and_a_second_run_works() {
    let dir = TempDir::new("rebuild");
    workspace(dir.path());
    for _ in 0..2 {
        let v: serde_json::Value = serde_json::from_str(&stdout(&mut rebuild(dir.path()))).unwrap();
        let crates = v["crates"].as_array().unwrap();
        let rebuilt = |name: &str| {
            let row = crates.iter().find(|c| c["name"] == name).unwrap();
            row["crates_rebuilt"].as_u64().unwrap()
        };
        assert_eq!((rebuilt("corelib"), rebuilt("app")), (2, 1), "{v}");
        assert_eq!(core(dir.path()), CORE);
        let main = fs::read_to_string(dir.join("app/src/main.rs")).unwrap();
        assert_eq!(main, "fn main() { corelib::a(); }");
    }
}

#[test]
fn a_quiet_cargo_still_counts_what_it_compiled() {
    let dir = TempDir::new("rebuild-quiet");
    workspace(dir.path());
    let mut flag = rebuild(dir.path());
    flag.args(["--", "--quiet"]);
    let mut variable = rebuild(dir.path());
    variable.env("CARGO_TERM_QUIET", "true");
    for mut cmd in [flag, variable] {
        let v: serde_json::Value = serde_json::from_str(&stdout(&mut cmd)).unwrap();
        let crates = v["crates"].as_array().unwrap();
        let mut rebuilt: Vec<_> = crates.iter().map(|c| &c["crates_rebuilt"]).collect();
        rebuilt.sort_by_key(|n| n.as_u64());
        assert_eq!(rebuilt, [1, 2], "{v}");
        assert_eq!(v["profile"], "dev");
    }
}

#[test]
fn the_profile_timed_is_named() {
    let dir = TempDir::new("rebuild-profile");
    workspace(dir.path());
    let json = stdout(rebuild(dir.path()).args(["--", "--release"]));
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["profile"], "release");
}

#[test]
fn a_crate_that_forbids_dead_code_is_timed() {
    let dir = TempDir::new("rebuild-forbid");
    workspace(dir.path());
    let strict = format!("#![forbid(dead_code)]\n{CORE}");
    fs::write(dir.join("core/src/lib.rs"), &strict).unwrap();
    stdout(&mut rebuild(dir.path()));
    assert_eq!(core(dir.path()), strict);
}

#[test]
fn what_a_killed_run_left_is_removed() {
    let dir = TempDir::new("rebuild-left");
    workspace(dir.path());
    fs::write(dir.join("core/src/lib.rs"), format!("{CORE}{PROBE}")).unwrap();
    stdout(&mut rebuild(dir.path()));
    assert_eq!(core(dir.path()), CORE);
}

/// A `RUSTC_WRAPPER` that runs `action` in the build that times `corelib`:
/// the one with the added line in the file. `$HEFT` is cargo-heft's process id.
#[cfg(unix)]
fn write_wrapper(dir: &Path, action: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let wrapper = dir.join("wrapper.sh");
    let script = format!(
        "#!/bin/sh\ncase \"$*\" in *'--crate-name corelib'*)\n\
         if grep -q 'cargo heft rebuild' core/src/lib.rs; then\n\
         HEFT=$(ps -o ppid= -p $PPID)\n{action}\nfi;; esac\nexec \"$@\"\n"
    );
    fs::write(&wrapper, script).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    wrapper
}

#[cfg(unix)]
fn during_the_timing(dir: &Path, action: &str) -> std::process::Output {
    workspace(dir);
    let wrapper = write_wrapper(dir, action);
    rebuild(dir).env("RUSTC_WRAPPER", wrapper).output().unwrap()
}

#[test]
#[cfg(unix)]
fn an_edit_saved_during_the_timing_is_kept() {
    // An editor that has the file without the added line, and one that has it.
    let new = "pub fn a() -> u8 { 1 }\npub fn mine() {}\n";
    for (name, saved) in [
        ("rebuild-edit", new.to_string()),
        ("rebuild-edit-probed", format!("{new}{PROBE}")),
    ] {
        let dir = TempDir::new(name);
        let saved_file = dir.join("saved");
        fs::write(&saved_file, saved).unwrap();
        let out = during_the_timing(dir.path(), "cp saved core/src/lib.rs");
        assert!(out.status.success(), "{out:?}");
        assert_eq!(core(dir.path()), new);
    }
}

#[test]
#[cfg(unix)]
fn a_failed_build_puts_the_file_back() {
    let dir = TempDir::new("rebuild-failed");
    let out = during_the_timing(dir.path(), "exit 1");
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(core(dir.path()), CORE);
}

#[test]
#[cfg(unix)]
fn a_signal_puts_the_file_back() {
    // Closing the terminal, Ctrl-C and a plain `kill`.
    for (signal, code) in [("HUP", 129), ("INT", 130), ("TERM", 143)] {
        let dir = TempDir::new(&format!("rebuild-{signal}"));
        let out = during_the_timing(dir.path(), &format!("kill -{signal} $HEFT"));
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        assert_eq!(core(dir.path()), CORE, "after SIG{signal}");
    }
}

#[test]
#[cfg(unix)]
fn under_nohup_a_closed_terminal_does_not_stop_it() {
    let dir = TempDir::new("rebuild-nohup");
    workspace(dir.path());
    // `kill` comes from the build, as in the tests above.
    let wrapper = write_wrapper(dir.path(), "kill -HUP $HEFT");
    let out = Command::new("sh")
        .args(["-c", "trap '' HUP; exec \"$0\" rebuild --json", BIN])
        .current_dir(dir.path())
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .env("RUSTC_WRAPPER", wrapper)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(core(dir.path()), CORE);
}
