//! `cargo xtask`: the fork's own tooling (moesuito-dev/larp).
//!
//! - `cargo xtask policy`: the asset policy over the working tree.
//! - `cargo xtask policy --staged`: over what is staged (the pre-commit hook).
//! - `cargo xtask policy --commits <a>..<b>`: over every file version that
//!   any commit of the range adds or changes, so something added and removed
//!   again is still caught (it would stay in the history).
//! - `cargo xtask gates`: every local gate, with timeouts, and a Markdown
//!   summary to paste into the PR.
//!
//! Run from the repository's root (the alias in `.cargo/config.toml` points
//! at `xtask/Cargo.toml` with a relative path).

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

mod gates;
mod policy;

const USAGE: &str = "\
usage:
  cargo xtask policy [--staged | --commits <a>..<b>]
  cargo xtask gates [--base <ref>] [--build-timeout-min <n>] [--test-timeout-min <n>] [--only <text>]...

policy: the asset policy (CONTRIBUTING.md, \"Asset policy\") over the working
        tree, the index (--staged), or every file version a commit range adds.
gates:  fmt (our own code), check, tests, xtask tests, the policy over the tree
        and over <base>..HEAD (base: origin/main); prints a Markdown summary.";

/// The repository's root: the parent of this crate's folder.
pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives one folder below the root")
        .to_path_buf()
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("xtask: {e}");
            ExitCode::from(2)
        }
    }
}

fn value<'a>(args: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, String> {
    *i += 1;
    args.get(*i)
        .map(String::as_str)
        .ok_or_else(|| format!("{flag} needs a value\n\n{USAGE}"))
}

fn minutes(text: &str, flag: &str) -> Result<Duration, String> {
    text.parse::<u64>()
        .map(|m| Duration::from_secs(m * 60))
        .map_err(|_| format!("{flag} takes whole minutes, not '{text}'"))
}

fn run(args: &[String]) -> Result<ExitCode, String> {
    let root = workspace_root();
    match args.first().map(String::as_str) {
        Some("policy") => {
            let mut scope = policy::Scope::Tree;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--staged" => scope = policy::Scope::Staged,
                    "--commits" => {
                        scope = policy::Scope::Commits(value(args, &mut i, "--commits")?.to_owned())
                    }
                    other => return Err(format!("unknown option '{other}'\n\n{USAGE}")),
                }
                i += 1;
            }
            Ok(if policy::run(&root, &scope)? {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Some("gates") => {
            let mut opts = gates::Options::default();
            let mut i = 1;
            while i < args.len() {
                let flag = args[i].clone();
                match flag.as_str() {
                    "--base" => opts.base = value(args, &mut i, &flag)?.to_owned(),
                    "--build-timeout-min" => {
                        opts.build_timeout = minutes(value(args, &mut i, &flag)?, &flag)?
                    }
                    "--test-timeout-min" => {
                        opts.test_timeout = minutes(value(args, &mut i, &flag)?, &flag)?
                    }
                    "--only" => opts.only.push(value(args, &mut i, &flag)?.to_owned()),
                    other => return Err(format!("unknown option '{other}'\n\n{USAGE}")),
                }
                i += 1;
            }
            Ok(if gates::run(&root, &opts)? {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Some("-h" | "--help" | "help") | None => {
            println!("{USAGE}");
            Ok(ExitCode::SUCCESS)
        }
        Some(other) => Err(format!("unknown command '{other}'\n\n{USAGE}")),
    }
}
