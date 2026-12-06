//! `cargo xtask gates`: every local gate a PR to the fork's `main` needs, in
//! one command (there is no hosted CI: the repositories are private). The
//! small cousin of victory-native's `cargo xtask gates`.
//!
//! Each gate runs with a timeout (a hung test once froze a shared machine
//! for an hour); a gate that runs out of time has its whole process tree
//! killed and counts as failed. Each gate's output goes to
//! `target/xtask-gates/<n>-<name>.log`; the Markdown summary is printed and
//! written to `target/xtask-gates/summary.md`, ready to paste into the PR.
//!
//! On the maintainer's machine, run it in a turn of the machine's queue
//! (Porto's `machine-turn.ps1 -Kind build -- cargo xtask gates`): it builds.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub struct Options {
    /// The commits the policy checks are `<base>..HEAD`.
    pub base: String,
    pub build_timeout: Duration,
    pub test_timeout: Duration,
    /// Only the gates whose name or command contains one of these (a partial
    /// run, said so in the summary).
    pub only: Vec<String>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            base: "origin/main".to_owned(),
            build_timeout: Duration::from_secs(60 * 60),
            test_timeout: Duration::from_secs(20 * 60),
            only: Vec::new(),
        }
    }
}

const QUICK: Duration = Duration::from_secs(5 * 60);

struct Gate {
    /// Short name, for the log file.
    name: &'static str,
    /// The command as a person would type it.
    shown: String,
    program: PathBuf,
    args: Vec<String>,
    timeout: Duration,
}

enum Outcome {
    Pass,
    Fail(Option<i32>),
    Timeout,
    NotStarted(String),
}

fn plan(root: &Path, opts: &Options) -> Result<Vec<Gate>, String> {
    let cargo = PathBuf::from(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    let me = std::env::current_exe().map_err(|e| format!("finding xtask's own path: {e}"))?;
    let cargo_gate = |name, args: &str, timeout| Gate {
        name,
        shown: format!("cargo {args}"),
        program: cargo.clone(),
        args: args.split(' ').map(str::to_owned).collect(),
        timeout,
    };
    let range = format!("{}..HEAD", opts.base);
    // Formatting is checked on our own code only: upstream larp is not
    // rustfmt-clean (205 of its 296 .rs files in v1.1.6-amd), and
    // reformatting its files would make every upstream merge conflict.
    let mut fmt = "fmt --manifest-path xtask/Cargo.toml -- --check".to_owned();
    let own = own_packages(root);
    let mut gates = vec![cargo_gate("fmt-xtask", &fmt, QUICK)];
    if !own.is_empty() {
        let packages: Vec<String> = own.iter().map(|p| format!("-p {p}")).collect();
        fmt = format!("fmt {} -- --check", packages.join(" "));
        gates.push(cargo_gate("fmt-own", &fmt, QUICK));
    }
    gates.extend([
        cargo_gate("check", "check --locked --workspace", opts.build_timeout),
        cargo_gate(
            "test-build",
            "test --locked --workspace --no-run",
            opts.build_timeout,
        ),
        cargo_gate("test", "test --locked --workspace", opts.test_timeout),
        cargo_gate(
            "test-xtask",
            "test --locked --manifest-path xtask/Cargo.toml --target-dir target",
            opts.build_timeout,
        ),
        Gate {
            name: "policy-tree",
            shown: "cargo xtask policy".to_owned(),
            program: me.clone(),
            args: vec!["policy".to_owned()],
            timeout: QUICK,
        },
        Gate {
            name: "policy-commits",
            shown: format!("cargo xtask policy --commits {range}"),
            program: me,
            args: vec!["policy".to_owned(), "--commits".to_owned(), range],
            timeout: QUICK,
        },
    ]);
    Ok(gates)
}

/// Our own crates: folders `crates/porto-*` and `apps/porto-*`, each named
/// as its package (AGENTS.md, "Where our code goes").
fn own_packages(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for parent in ["crates", "apps"] {
        let Ok(entries) = std::fs::read_dir(root.join(parent)) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("porto-") && entry.path().join("Cargo.toml").is_file() {
                found.push(name);
            }
        }
    }
    found.sort();
    found
}

pub fn run(root: &Path, opts: &Options) -> Result<bool, String> {
    let mut gates = plan(root, opts)?;
    let partial = !opts.only.is_empty();
    if partial {
        gates.retain(|g| {
            opts.only
                .iter()
                .any(|o| g.name.contains(o.as_str()) || g.shown.contains(o.as_str()))
        });
        if gates.is_empty() {
            return Err(format!("no gate matches {:?}", opts.only));
        }
    }
    let dir = root.join("target").join("xtask-gates");
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;

    let mut rows = Vec::new();
    for (n, gate) in gates.iter().enumerate() {
        let log = dir.join(format!("{}-{}.log", n + 1, gate.name));
        eprintln!("[{}/{}] {} ...", n + 1, gates.len(), gate.shown);
        let started = Instant::now();
        let outcome = run_one(root, gate, &log);
        let took = started.elapsed();
        eprintln!(
            "[{}/{}] {} ({})",
            n + 1,
            gates.len(),
            verdict(&outcome),
            secs(took)
        );
        rows.push((gate, outcome, took, log));
    }

    let passed = rows.iter().filter(|r| matches!(r.1, Outcome::Pass)).count();
    let summary = summary(root, opts, partial, &rows, passed);
    print!("{summary}");
    let path = dir.join("summary.md");
    std::fs::write(&path, &summary).map_err(|e| format!("writing {}: {e}", path.display()))?;
    eprintln!("summary: {}; logs: {}", path.display(), dir.display());
    Ok(passed == rows.len())
}

fn run_one(root: &Path, gate: &Gate, log: &Path) -> Outcome {
    let mut cmd = Command::new(&gate.program);
    cmd.args(&gate.args).current_dir(root);
    run_command(cmd, log, gate.timeout)
}

fn run_command(mut cmd: Command, log: &Path, timeout: Duration) -> Outcome {
    let file = match File::create(log) {
        Ok(f) => f,
        Err(e) => return Outcome::NotStarted(format!("creating {}: {e}", log.display())),
    };
    let err = match file.try_clone() {
        Ok(f) => f,
        Err(e) => return Outcome::NotStarted(e.to_string()),
    };
    cmd.stdin(Stdio::null()).stdout(file).stderr(err);
    configure_child(&mut cmd);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Outcome::NotStarted(format!("{}: {e}", cmd.get_program().display())),
    };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Outcome::Pass,
            Ok(Some(status)) => return Outcome::Fail(status.code()),
            Ok(None) => {}
            Err(e) => return Outcome::NotStarted(e.to_string()),
        }
        if started.elapsed() > timeout {
            kill_tree(child.id());
            let _ = child.kill();
            let _ = child.wait();
            return Outcome::Timeout;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Puts each spawned gate command into its own process group on Unix so
/// [`kill_tree`] can terminate the entire subtree (`pgid == pid`).
fn configure_child(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    let _ = cmd;
}

/// Kills a process and every process it started (cargo's rustc and test
/// binaries), so nothing keeps running or holding the build folder.
fn kill_tree(pid: u32) {
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(unix)]
    {
        // `configure_child` sets `pgid == pid`; `-<pid>` signals the process group.
        let pgid = format!("-{pid}");
        let ok = Command::new("kill")
            .args(["-s", "KILL", "--", &pgid])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            // Some BSD/macOS `kill` builds reject `--` after `-s KILL`.
            let _ = Command::new("kill")
                .args(["-KILL", &pgid])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    #[cfg(not(any(windows, unix)))]
    compile_error!("unsupported target platform for kill_tree");
}

fn verdict(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Pass => "pass".to_owned(),
        Outcome::Fail(Some(code)) => format!("**FAIL** (exit {code})"),
        Outcome::Fail(None) => "**FAIL** (killed)".to_owned(),
        Outcome::Timeout => "**FAIL** (timed out)".to_owned(),
        Outcome::NotStarted(why) => format!("**FAIL** (did not start: {why})"),
    }
}

fn secs(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 60 {
        format!("{}m {:02}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

fn git_line(root: &Path, args: &[&str]) -> String {
    Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_else(|| "?".to_owned())
}

/// Whether the working tree has tracked changes or non-ignored untracked
/// files (such as an added `crates/porto-*` crate picked up by `own_packages`).
fn is_dirty(root: &Path) -> bool {
    !git_line(root, &["status", "--porcelain"]).is_empty()
}

fn summary(
    root: &Path,
    opts: &Options,
    partial: bool,
    rows: &[(&Gate, Outcome, Duration, PathBuf)],
    passed: usize,
) -> String {
    let head = git_line(root, &["rev-parse", "HEAD"]);
    let branch = git_line(root, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let dirty = is_dirty(root);
    let rustc = Command::new("rustc")
        .arg("-V")
        .current_dir(root)
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_else(|| "rustc ?".to_owned());

    let mut s = String::new();
    s.push_str("### Local gates (`cargo xtask gates`)\n\n");
    s.push_str(&format!(
        "Head `{head}` (`{branch}`){}; {rustc}; policy over `{}..HEAD`{}.\n\n",
        if dirty {
            ", **with uncommitted changes**"
        } else {
            ""
        },
        opts.base,
        if std::env::var_os("HARNESS_MACHINE_TURN").is_some() {
            "; run in a machine-turn"
        } else {
            ""
        },
    ));
    s.push_str("| Gate | Result | Time | Timeout |\n|---|---|---:|---:|\n");
    for (gate, outcome, took, _) in rows {
        s.push_str(&format!(
            "| `{}` | {} | {} | {} |\n",
            gate.shown,
            verdict(outcome),
            secs(*took),
            secs(gate.timeout)
        ));
    }
    s.push('\n');
    if passed == rows.len() {
        s.push_str(&format!("**All {} gates pass.**", rows.len()));
    } else {
        s.push_str(&format!(
            "**{} of {} gates fail.**",
            rows.len() - passed,
            rows.len()
        ));
    }
    if partial {
        s.push_str(" Partial run (`--only`): not every gate ran.");
    }
    s.push('\n');
    for (gate, outcome, _, log) in rows {
        if matches!(outcome, Outcome::Pass) {
            continue;
        }
        let text = std::fs::read_to_string(log).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        let tail = lines[lines.len().saturating_sub(25)..].join("\n");
        s.push_str(&format!(
            "\n<details><summary><code>{}</code>: last lines</summary>\n\n```text\n{tail}\n```\n\n</details>\n",
            gate.shown
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    const ROLE_ENV: &str = "XTASK_KILL_TREE_ROLE";
    const DIR_ENV: &str = "XTASK_KILL_TREE_DIR";
    const HELPER_TEST: &str = "gates::tests::kill_tree_kills_process_tree";

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("larp-xtask-{tag}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct PidGuard(Vec<u32>);

    impl Drop for PidGuard {
        fn drop(&mut self) {
            for &pid in &self.0 {
                if is_process_alive(pid) {
                    kill_tree(pid);
                }
            }
        }
    }

    fn run_git(root: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn write_pid(dir: &Path, name: &str, pid: u32) {
        let tmp = dir.join(format!("{name}.pid.tmp"));
        let dst = dir.join(format!("{name}.pid"));
        std::fs::write(&tmp, pid.to_string()).expect("write temp pid");
        std::fs::rename(&tmp, &dst).expect("publish pid");
    }

    fn wait_for_pid(dir: &Path, name: &str) -> u32 {
        let path = dir.join(format!("{name}.pid"));
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok(text) = std::fs::read_to_string(&path)
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                return pid;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("timed out waiting for {}", path.display());
    }

    fn is_process_alive(pid: u32) -> bool {
        #[cfg(windows)]
        {
            let Ok(out) = Command::new("tasklist")
                .args(["/NH", "/FO", "CSV", "/FI", &format!("PID eq {pid}")])
                .output()
            else {
                return false;
            };
            let needle = format!(",\"{pid}\",");
            String::from_utf8_lossy(&out.stdout).contains(&needle)
        }
        #[cfg(unix)]
        {
            Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        }
    }

    fn wait_until_dead(pid: u32) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if !is_process_alive(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        !is_process_alive(pid)
    }

    fn helper_command(role: &str, dir: &Path) -> Command {
        let exe = std::env::current_exe().expect("test executable path");
        let mut cmd = Command::new(exe);
        cmd.args(["--exact", HELPER_TEST])
            .env(ROLE_ENV, role)
            .env(DIR_ENV, dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd
    }

    #[test]
    fn dirty_includes_untracked_files() {
        let dir = TempDir::new("dirty");
        run_git(&dir.0, &["init", "-q"]);
        run_git(&dir.0, &["config", "user.name", "xtask-test"]);
        run_git(&dir.0, &["config", "user.email", "xtask-test@example.com"]);
        std::fs::write(dir.0.join(".gitignore"), "ignored/\n").expect("write .gitignore");
        std::fs::write(dir.0.join("tracked.txt"), "clean\n").expect("write tracked.txt");
        run_git(&dir.0, &["add", ".gitignore", "tracked.txt"]);
        run_git(&dir.0, &["commit", "-q", "-m", "init"]);

        assert!(!is_dirty(&dir.0), "freshly committed tree should be clean");

        std::fs::create_dir_all(dir.0.join("ignored")).expect("create ignored dir");
        std::fs::write(dir.0.join("ignored").join("build.log"), "ok\n").expect("write ignored");
        assert!(!is_dirty(&dir.0), "ignored files must not mark tree dirty");

        let untracked_dir = dir.0.join("crates").join("porto-new");
        std::fs::create_dir_all(&untracked_dir).expect("create untracked dir");
        std::fs::write(
            untracked_dir.join("Cargo.toml"),
            "[package]\nname = \"porto-new\"\n",
        )
        .expect("write untracked file");
        assert!(is_dirty(&dir.0), "untracked file must mark tree dirty");
        let text = summary(&dir.0, &Options::default(), false, &[], 0);
        assert!(
            text.contains(", **with uncommitted changes**"),
            "summary omitted dirty marker:\n{text}"
        );

        std::fs::remove_dir_all(dir.0.join("crates")).expect("remove untracked dir");
        assert!(
            !is_dirty(&dir.0),
            "removing untracked file restores clean tree"
        );

        std::fs::write(dir.0.join("tracked.txt"), "changed\n").expect("modify tracked file");
        assert!(is_dirty(&dir.0), "modified tracked file marks tree dirty");
    }

    #[test]
    fn kill_tree_kills_process_tree() {
        if let Some(role) = std::env::var_os(ROLE_ENV) {
            let dir = PathBuf::from(std::env::var_os(DIR_ENV).expect("helper dir env"));
            let role = role.to_string_lossy();
            match role.as_ref() {
                "grandchild" => {
                    write_pid(&dir, "grandchild", std::process::id());
                    std::thread::sleep(Duration::from_secs(60));
                }
                "parent" => {
                    let mut child = helper_command("grandchild", &dir)
                        .spawn()
                        .expect("spawn grandchild");
                    let _ = wait_for_pid(&dir, "grandchild");
                    write_pid(&dir, "parent", std::process::id());
                    std::thread::sleep(Duration::from_secs(60));
                    let _ = child.kill();
                    let _ = child.wait();
                }
                "sleep" => {
                    write_pid(&dir, "sleep", std::process::id());
                    std::thread::sleep(Duration::from_secs(60));
                }
                other => panic!("unexpected helper role: {other}"),
            }
            return;
        }

        let dir = TempDir::new("kill-tree");
        let mut cmd = helper_command("parent", &dir.0);
        configure_child(&mut cmd);
        let mut child = cmd.spawn().expect("spawn parent");
        let parent_pid = wait_for_pid(&dir.0, "parent");
        let grandchild_pid = wait_for_pid(&dir.0, "grandchild");
        let _guard = PidGuard(vec![grandchild_pid, parent_pid]);

        assert_eq!(parent_pid, child.id());
        assert!(is_process_alive(parent_pid), "parent should be alive");
        assert!(
            is_process_alive(grandchild_pid),
            "grandchild should be alive"
        );

        kill_tree(parent_pid);
        let _ = child.wait();

        assert!(
            wait_until_dead(parent_pid),
            "parent {parent_pid} stayed alive"
        );
        assert!(
            wait_until_dead(grandchild_pid),
            "grandchild {grandchild_pid} stayed alive"
        );
    }

    #[test]
    fn run_command_timeout_kills_process() {
        let dir = TempDir::new("timeout");
        let log = dir.0.join("gate.log");
        let cmd = helper_command("sleep", &dir.0);
        let outcome = run_command(cmd, &log, Duration::from_millis(750));
        assert!(
            matches!(outcome, Outcome::Timeout),
            "expected Timeout, got {}",
            verdict(&outcome)
        );
        let pid = wait_for_pid(&dir.0, "sleep");
        assert!(wait_until_dead(pid), "timed-out child {pid} stayed alive");
    }
}
