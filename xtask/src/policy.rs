//! The asset policy of the fork (CONTRIBUTING.md, "Asset policy"; Porto's
//! `docs/asset-policy.md` and ADR 0051): nothing from the game is committed,
//! except larp's `shaders/replace/` tree, which this private fork keeps so
//! that upstream merges stay clean.
//!
//! An allowlist, not a blocklist. A file passes only if
//! - its type is on the list (`shaders/replace/` has a list of its own);
//! - it is not too big;
//! - it does not start with the signature of a binary format;
//! - it is text (no NUL byte) and does not smuggle data inside text (long
//!   hex/base64 runs, long runs of `0x`/`\x` literals);
//! - it does not look like a decompiled or disassembled listing.
//!
//! Upstream files that break a rule and have to stay are in [`EXCEPTIONS`],
//! each with its reason.
//!
//! Over a commit range, upstream's own commits are left out: a commit that is
//! an ancestor of an upstream release tag (`refs/tags/v*`) is upstream's
//! history, which carries files this fork keeps out of its tree (upstream's
//! `.github/CODEOWNERS`, since `v1.1.8`). Our commits are never ancestors of a
//! release tag and stay checked, the merge of a release among them: what a
//! merge brings into our tree is in its diff against its first parent
//! ([`commits_to_check`]).

use std::path::Path;
use std::process::Command;

/// Larger than any source file upstream ships (`larp-gpu/src/host.rs`,
/// 684 KB in v1.1.6-amd).
const MAX_FILE_SIZE: usize = 1024 * 1024;
/// The one folder where content derived from the game may live (ADR 0051).
pub const GAME_DERIVED_DIR: &str = "shaders/replace/";
/// Larger than any replacement shader upstream ships (3.2 MB in v1.1.6-amd).
const MAX_GAME_DERIVED_SIZE: usize = 4 * 1024 * 1024;
/// Longest run of hex/base64 characters (upstream's longest: 80).
const MAX_ENCODED_RUN: usize = 512;
/// Most hex digits in one run of `0x`/`\x` literals. Upstream's longest is
/// 528, a table of 66 per-build offsets (`apps/larp/src/hud_virtual.rs`),
/// which the policy allows; 1024 digits is a 512-byte dump.
const MAX_HEX_LITERAL_DIGITS: usize = 1024;
/// Decompiler output: Hex-Rays and Ghidra type and helper names, whole
/// identifiers (upstream has none).
const MAX_DECOMPILER_TOKENS: usize = 8;
/// IDA's automatic names (`sub_1412345A0`, `qword_146...`). Upstream cites a
/// few in comments (16 at most in one file); a listing has hundreds.
const MAX_AUTO_NAMES: usize = 40;
/// Skips only the listing check: this file names the decompiler's types to
/// look for them, and its tests hold a small synthetic listing.
const LISTING_CHECK_SKIP: &[&str] = &["xtask/src/policy.rs"];

const ALLOWED_EXTENSIONS: &[&str] = &[
    "rs", "toml", "lock", "md", "txt", "json", "ini", "yml", "yaml", "bat", "cmd", "ps1", "sh",
    "py", "hlsl", "hlsli", "c", "cpp", "h",
];
const ALLOWED_NAMES: &[&str] = &[
    ".gitignore",
    ".gitattributes",
    ".larp-root",
    "LICENSE",
    "pre-commit",
];
/// What `shaders/replace/` may hold: replacement HLSL, its binding
/// declarations (`.interface`, `.views`) and its README.
const GAME_DERIVED_EXTENSIONS: &[&str] = &["hlsl", "hlsli", "interface", "views", "md"];

/// Files exempted: the path, the git blob id of the one content allowed
/// there, and the reason. Only that exact content is exempt; anything else at
/// the same path is checked like any other file (and a `.bin` is refused).
/// Keep this as short as possible.
pub const EXCEPTIONS: &[(&str, &str, &str)] = &[(
    "crates/larp-formats/src/bcpack-tables.bin",
    "1e548501764588b06e2ed47aa7fed263cd797f3b",
    "upstream since larp's first import (1c2a608): the BCPack format's constant tables, \
     include_bytes! of larp-formats; nothing decodes without them (victory-native made the \
     same exception, 2026-11-23)",
)];

/// Types named in the report, so a refusal says what the file looks like.
const KNOWN_BAD_EXTENSIONS: &[(&[&str], &str)] = &[
    (
        &[
            "exe", "dll", "sys", "pdb", "lib", "obj", "a", "so", "dylib", "elf",
        ],
        "executable, library or symbols",
    ),
    (
        &["rpf", "xvd", "xct", "msixvc", "appx", "msix", "xex", "pak"],
        "game package",
    ),
    (
        &[
            "zip", "7z", "rar", "cab", "tar", "gz", "xz", "zst", "bz2", "iso",
        ],
        "archive",
    ),
    (&["dmp", "mdmp", "hdmp", "core"], "dump"),
    (
        &[
            "etl",
            "wpix",
            "pix",
            "rgp",
            "nsight-gfxtrace",
            "ngfx-capture",
            "gpudump",
            "trace",
        ],
        "capture or trace",
    ),
    (
        &[
            "png", "jpg", "jpeg", "bmp", "tga", "gif", "webp", "dds", "ktx", "ktx2", "exr", "hdr",
            "mp4", "mkv", "avi", "mov", "webm", "wav", "ogg", "mp3", "opus", "bk2",
        ],
        "image, audio or video",
    ),
    (
        &[
            "i64", "idb", "id0", "id1", "id2", "nam", "til", "gzf", "gpr", "rep", "bndb",
        ],
        "reverse-engineering database",
    ),
    (
        &["dxil", "dxbc", "cso", "spv", "fxc", "sb"],
        "compiled shader",
    ),
    (&["bin", "dat", "raw", "blob"], "raw data"),
];

/// Signatures of formats that must never be committed.
const FORBIDDEN_MAGIC: &[(&[u8], &str)] = &[
    (b"MZ", "PE executable"),
    (b"\x7fELF", "ELF executable"),
    (b"DXBC", "shader container"),
    (b"BC\xC0\xDE", "LLVM bitcode"),
    (b"DDS ", "DDS texture"),
    (b"RIFF", "RIFF (audio/video)"),
    (b"\x89PNG", "PNG image"),
    (b"\xFF\xD8\xFF", "JPEG image"),
    (b"MDMP", "minidump"),
    (b"Microsoft C/C++ MSF", "PDB"),
    (b"!<arch>", "library archive"),
    (b"PK\x03\x04", "zip"),
    (b"7z\xBC\xAF", "7-zip"),
    (b"Rar!", "rar"),
    (b"MSCF", "cabinet"),
    (b"\xD0\xCF\x11\xE0", "MSI/OLE"),
    (b"IDA0", "IDA database"),
    (b"IDA1", "IDA database"),
    (b"IDA2", "IDA database"),
];

/// Where the files come from.
pub enum Scope {
    /// Tracked files plus untracked ones that are not ignored.
    Tree,
    /// The index (the pre-commit hook).
    Staged,
    /// Every file version a commit of the range adds or changes, upstream's
    /// own commits left out ([`commits_to_check`]).
    Commits(String),
}

/// Runs the policy; prints each violation. `Ok(true)` when it passes.
pub fn run(root: &Path, scope: &Scope) -> Result<bool, String> {
    let items = list(root, scope)?;
    let mut violations = Vec::new();
    for item in &items {
        let blob_id = item.blob_id_if_excepted(root);
        let content = item.read(root);
        for problem in inspect(&item.path, blob_id.as_deref(), content) {
            violations.push(match &item.commit {
                Some(c) => format!(
                    "{} (commit {}): {problem}",
                    item.path,
                    &c[..c.len().min(10)]
                ),
                None => format!("{}: {problem}", item.path),
            });
        }
    }
    let what = match scope {
        Scope::Tree => "working tree".to_owned(),
        Scope::Staged => "index".to_owned(),
        Scope::Commits(r) => format!("commits {r}"),
    };
    if violations.is_empty() {
        println!(
            "asset policy ({what}): {} files ok ({} exception(s))",
            items.len(),
            EXCEPTIONS.len()
        );
        return Ok(true);
    }
    for v in &violations {
        eprintln!("POLICY: {v}");
    }
    eprintln!(
        "asset policy ({what}): {} violation(s). Nothing from the game may be committed \
         outside {GAME_DERIVED_DIR}; see CONTRIBUTING.md, \"Asset policy\"",
        violations.len()
    );
    Ok(false)
}

/// One file to check: a path, and where its bytes are.
struct Item {
    path: String,
    /// The blob, for the index and commit ranges; `None`: the working tree.
    blob: Option<String>,
    commit: Option<String>,
}

impl Item {
    /// The bytes to check. An error (a working-tree file that cannot be read,
    /// a blob git cannot give) is a violation, never a skip.
    fn read(&self, root: &Path) -> Result<Vec<u8>, String> {
        match &self.blob {
            None => read_working_file(&root.join(&self.path)),
            Some(blob) => git_bytes(root, &["cat-file", "blob", blob]),
        }
    }

    /// The git blob id of this file version, only when its path is in
    /// [`EXCEPTIONS`] (in the working tree it costs a `git hash-object`).
    /// `None` when it cannot be computed: the file is then checked.
    fn blob_id_if_excepted(&self, root: &Path) -> Option<String> {
        if !EXCEPTIONS.iter().any(|(p, _, _)| *p == self.path) {
            return None;
        }
        match &self.blob {
            Some(blob) => Some(blob.clone()),
            None => git_bytes(root, &["hash-object", "--", &self.path])
                .ok()
                .map(|out| String::from_utf8_lossy(&out).trim().to_owned()),
        }
    }
}

fn read_working_file(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("cannot be read ({e}); the policy cannot check it"))
}

/// Whether this exact content at this path is exempt.
fn excepted(path: &str, blob_id: Option<&str>) -> bool {
    blob_id.is_some_and(|id| EXCEPTIONS.iter().any(|(p, b, _)| *p == path && *b == id))
}

/// All problems with one file version, from its path, its blob id (needed
/// only for an exception) and the result of reading it. Pure, for testing.
fn inspect(path: &str, blob_id: Option<&str>, content: Result<Vec<u8>, String>) -> Vec<String> {
    if excepted(path, blob_id) {
        return Vec::new();
    }
    match content {
        Ok(bytes) => check(path, &bytes),
        Err(e) => vec![e],
    }
}

fn git_bytes(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .map_err(|e| format!("running git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

fn nul_fields(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).replace('\\', "/"))
        .collect()
}

/// `--raw -z` records: `:<modes> <src> <dst> <status>\0<path>\0` (two paths
/// for renames and copies). Returns (dst blob, path) of every added, copied,
/// modified or renamed file.
fn raw_changes(raw: &[u8]) -> Vec<(String, String)> {
    let fields = nul_fields(raw);
    let mut out = Vec::new();
    let mut i = 0;
    while i < fields.len() {
        let head = &fields[i];
        let parts: Vec<&str> = head.trim_start_matches(':').split(' ').collect();
        if parts.len() < 5 {
            i += 1;
            continue;
        }
        let status = parts[4];
        let paths = if status.starts_with('R') || status.starts_with('C') {
            2
        } else {
            1
        };
        let path = fields.get(i + paths).cloned().unwrap_or_default();
        let mode = parts[1];
        // A gitlink (submodule) has no blob to read.
        if !status.starts_with('D') && mode != "160000" {
            out.push((parts[3].to_owned(), path));
        }
        i += 1 + paths;
    }
    out
}

fn list(root: &Path, scope: &Scope) -> Result<Vec<Item>, String> {
    match scope {
        Scope::Tree => {
            let out = git_bytes(
                root,
                &[
                    "ls-files",
                    "-z",
                    "--cached",
                    "--others",
                    "--exclude-standard",
                ],
            )?;
            let mut paths = nul_fields(&out);
            paths.sort();
            paths.dedup();
            Ok(paths
                .into_iter()
                .map(|path| Item {
                    path,
                    blob: None,
                    commit: None,
                })
                .collect())
        }
        Scope::Staged => {
            let out = git_bytes(
                root,
                &[
                    "diff",
                    "--cached",
                    "--raw",
                    "-z",
                    "--no-abbrev",
                    "--diff-filter=ACMR",
                ],
            )?;
            Ok(raw_changes(&out)
                .into_iter()
                .map(|(blob, path)| Item {
                    path,
                    blob: Some(blob),
                    commit: None,
                })
                .collect())
        }
        Scope::Commits(range) => {
            let (commits, upstream) = commits_to_check(root, range)?;
            if upstream > 0 {
                println!(
                    "asset policy: {upstream} commit(s) of {range} are upstream's (ancestors of \
                     a release tag, {RELEASE_TAGS}), not checked; {} of ours checked",
                    commits.len()
                );
            }
            let mut seen = std::collections::HashSet::new();
            let mut items = Vec::new();
            for commit in commits {
                // `-m`: a merge is compared with each parent, so what a merge
                // resolution adds is seen too; `--root`: a first commit.
                let out = git_bytes(
                    root,
                    &[
                        "diff-tree",
                        "-r",
                        "-m",
                        "--root",
                        "--no-commit-id",
                        "--raw",
                        "-z",
                        "--no-abbrev",
                        "--diff-filter=ACMR",
                        &commit,
                    ],
                )?;
                for (blob, path) in raw_changes(&out) {
                    if seen.insert((blob.clone(), path.clone())) {
                        items.push(Item {
                            path,
                            blob: Some(blob),
                            commit: Some(commit.clone()),
                        });
                    }
                }
            }
            Ok(items)
        }
    }
}

/// The tags of upstream's releases (`vX.Y.Z`, `vX.Y.Z-amd`), as `git
/// rev-list --tags=` takes them. The fork holds no tag of its own: the sync
/// pushes upstream's (`docs/fork/SYNC.md`, step 2).
const RELEASE_TAGS: &str = "refs/tags/v*";

/// The commits of `range` the policy checks, and how many it leaves out:
/// those that are ancestors of an upstream release tag ([`RELEASE_TAGS`])
/// are upstream's history, not ours. A sync merges a release, and that
/// history carries every file version upstream ever had, files we keep out
/// of our tree among them; what the merge brings into our tree is checked in
/// the merge commit itself, which is ours.
fn commits_to_check(root: &Path, range: &str) -> Result<(Vec<String>, usize), String> {
    let lines = |out: Vec<u8>| {
        String::from_utf8_lossy(&out)
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let all = lines(git_bytes(root, &["rev-list", range])?);
    let tags = format!("--tags={}", RELEASE_TAGS.trim_start_matches("refs/tags/"));
    let ours = lines(git_bytes(
        root,
        &["rev-list", range, "--not", tags.as_str()],
    )?);
    let upstream = all.len() - ours.len();
    Ok((ours, upstream))
}

/// All problems with one file. Pure, for testing.
pub fn check(path: &str, content: &[u8]) -> Vec<String> {
    let mut problems = Vec::new();
    let name = path.rsplit('/').next().unwrap_or(path);
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    let game_derived = path.starts_with(GAME_DERIVED_DIR);
    let allowed = if game_derived {
        GAME_DERIVED_EXTENSIONS.contains(&ext.as_str())
    } else {
        ALLOWED_NAMES.contains(&name) || ALLOWED_EXTENSIONS.contains(&ext.as_str())
    };
    if !allowed {
        let kind = KNOWN_BAD_EXTENSIONS
            .iter()
            .find(|(exts, _)| exts.contains(&ext.as_str()))
            .map(|(_, what)| *what);
        problems.push(match (kind, game_derived) {
            (Some(what), _) => format!("a .{ext} file ({what}) is never committed"),
            (None, true) => format!(
                "only {} files may live in {GAME_DERIVED_DIR}",
                GAME_DERIVED_EXTENSIONS.join("/")
            ),
            (None, false) => "file type not on the allowlist".to_owned(),
        });
    }
    let limit = if game_derived {
        MAX_GAME_DERIVED_SIZE
    } else {
        MAX_FILE_SIZE
    };
    if content.len() > limit {
        problems.push(format!(
            "{} bytes exceeds the {limit}-byte limit",
            content.len()
        ));
    }
    for (magic, what) in FORBIDDEN_MAGIC {
        if content.starts_with(magic) {
            problems.push(format!("looks like a {what}"));
        }
    }
    if content.len() > 0x208 && &content[0x200..0x208] == b"msft-xvd" {
        problems.push("looks like an XVD package".to_owned());
    }
    if content.len() > 4 && content.starts_with(b"RPF") && content[3].is_ascii_digit() {
        problems.push("looks like an RPF archive".to_owned());
    }
    if content.contains(&0) {
        problems.push("binary content (NUL bytes)".to_owned());
        return problems;
    }
    let run = longest_encoded_run(content);
    if run > MAX_ENCODED_RUN {
        problems.push(format!("{run}-character hex/base64 run (embedded data?)"));
    }
    let digits = longest_hex_literal_run(content);
    if digits > MAX_HEX_LITERAL_DIGITS {
        problems.push(format!(
            "{digits} hex digits in one run of \\x/0x literals (embedded data?)"
        ));
    }
    let (decompiler, auto_names) = listing_marks(content);
    let listing = decompiler > MAX_DECOMPILER_TOKENS || auto_names > MAX_AUTO_NAMES;
    if listing && !LISTING_CHECK_SKIP.contains(&path) {
        problems.push(format!(
            "looks like a decompiled or disassembled listing ({decompiler} decompiler type \
             names, {auto_names} IDA/Ghidra automatic names)"
        ));
    }
    problems
}

/// Longest run of characters that could be hex or base64 payload.
fn longest_encoded_run(content: &[u8]) -> usize {
    let is_payload = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=');
    content
        .split(|b| !is_payload(b))
        .map(<[u8]>::len)
        .max()
        .unwrap_or(0)
}

/// Most hex digits in `\xNN` escapes or `0x` literals with only commas,
/// whitespace or backslashes between them: a byte string or `xxd -i` array.
fn longest_hex_literal_run(content: &[u8]) -> usize {
    let (mut i, mut run, mut longest) = (0, 0, 0);
    while i < content.len() {
        match &content[i..] {
            [b'\\' | b'0', b'x' | b'X', rest @ ..] => {
                let len = rest
                    .iter()
                    .take_while(|b| b.is_ascii_hexdigit() || **b == b'_')
                    .count();
                run += rest[..len].iter().filter(|b| b.is_ascii_hexdigit()).count();
                longest = longest.max(run);
                // Skip a type suffix such as `u8` or `u32`.
                let suffix = rest[len..]
                    .iter()
                    .take_while(|b| b.is_ascii_alphanumeric())
                    .count();
                i += 2 + len + suffix;
            }
            [b, ..] if matches!(b, b',' | b'\\') || b.is_ascii_whitespace() => i += 1,
            _ => {
                run = 0;
                i += 1;
            }
        }
    }
    longest
}

/// Counts, over whole identifiers: Hex-Rays/Ghidra type and helper names,
/// and IDA/Ghidra automatic names (a prefix, `_`, six or more hex digits).
fn listing_marks(content: &[u8]) -> (usize, usize) {
    const DECOMPILER: &[&[u8]] = &[
        b"__fastcall",
        b"_QWORD",
        b"_DWORD",
        b"_WORD",
        b"_BYTE",
        b"_OWORD",
        b"LODWORD",
        b"HIDWORD",
        b"LOBYTE",
        b"HIBYTE",
        b"BYTE1",
        b"undefined1",
        b"undefined2",
        b"undefined4",
        b"undefined8",
    ];
    const AUTO_PREFIXES: &[&[u8]] = &[
        b"sub",
        b"loc",
        b"unk",
        b"off",
        b"byte",
        b"word",
        b"dword",
        b"qword",
        b"xmmword",
        b"nullsub",
        b"locret",
        b"FUN",
        b"DAT",
        b"LAB",
        b"PTR",
        b"thunk_FUN",
    ];
    let (mut decompiler, mut auto) = (0, 0);
    let is_ident = |b: &u8| b.is_ascii_alphanumeric() || *b == b'_';
    for word in content.split(|b| !is_ident(b)).filter(|w| !w.is_empty()) {
        if DECOMPILER.contains(&word) {
            decompiler += 1;
            continue;
        }
        if let Some(cut) = word.iter().rposition(|b| *b == b'_') {
            let (prefix, digits) = (&word[..cut], &word[cut + 1..]);
            if digits.len() >= 6
                && digits.iter().all(u8::is_ascii_hexdigit)
                && AUTO_PREFIXES.contains(&prefix)
            {
                auto += 1;
            }
        }
    }
    (decompiler, auto)
}

#[cfg(test)]
mod tests {
    use super::{
        EXCEPTIONS, Scope, check, commits_to_check, inspect, list, raw_changes, read_working_file,
    };
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// A throwaway git repository under the temp folder, removed on drop.
    struct Repo(PathBuf);

    impl Repo {
        fn new(name: &str) -> Repo {
            let dir =
                std::env::temp_dir().join(format!("xtask-policy-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let repo = Repo(dir);
            repo.git(&["init", "-q"]);
            repo
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn git(&self, args: &[&str]) -> String {
            let out = Command::new("git")
                .env_remove("GIT_DIR")
                .env_remove("GIT_INDEX_FILE")
                .env_remove("GIT_WORK_TREE")
                .args([
                    "-c",
                    "user.name=test",
                    "-c",
                    "user.email=test@example.invalid",
                ])
                .args(args)
                .current_dir(&self.0)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        }

        fn write(&self, path: &str, content: &[u8]) {
            let file = self.0.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, content).unwrap();
            self.git(&["add", "--", path]);
        }

        /// Commits `path` with `content`; returns the commit's id.
        fn commit(&self, path: &str, content: &[u8], message: &str) -> String {
            self.write(path, content);
            self.git(&["commit", "-q", "-m", message]);
            self.git(&["rev-parse", "HEAD"])
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn upstream_release_history_is_left_out_and_our_commits_are_checked() {
        let repo = Repo::new("release-history");
        let base = repo.commit("README.md", b"base\n", "the fork's main");
        let ours_branch = repo.git(&["rev-parse", "--abbrev-ref", "HEAD"]);
        // Upstream: a release whose history carries a file the policy
        // refuses (a file with no extension), tagged as upstream tags.
        repo.git(&["switch", "-q", "-c", "upstream"]);
        let owners = repo.commit(".github/CODEOWNERS", b"* @owner\n", "upstream: owners");
        let release = repo.commit("src/lib.rs", b"fn f() {}\n", "upstream: the release");
        repo.git(&["tag", "v1.0.0-amd"]);
        // Ours: the release merged with the refused file left out, then a
        // commit of our own that the policy refuses.
        repo.git(&["switch", "-q", &ours_branch]);
        repo.git(&["merge", "-q", "--no-ff", "--no-commit", "upstream"]);
        // `-f`: the merge staged the file, and a plain `git rm` refuses a staged change.
        repo.git(&["rm", "-q", "-f", "--", ".github/CODEOWNERS"]);
        repo.git(&["commit", "-q", "-m", "merge the release"]);
        let merge = repo.git(&["rev-parse", "HEAD"]);
        let binary = repo.commit("tools/a.exe", b"MZ\x90\x00", "ours: a binary");
        let range = format!("{base}..HEAD");

        let (checked, upstream) = commits_to_check(repo.path(), &range).unwrap();
        assert_eq!(upstream, 2);
        assert_eq!(checked, vec![binary.clone(), merge.clone()]);
        assert!(!checked.contains(&owners) && !checked.contains(&release));

        let items = list(repo.path(), &Scope::Commits(range.clone())).unwrap();
        let paths: Vec<(&str, &str)> = items
            .iter()
            .map(|i| (i.path.as_str(), i.commit.as_deref().unwrap_or("")))
            .collect();
        // The release's file is checked as the merge brings it in; the
        // refused file stays in upstream's history only.
        assert!(paths.contains(&("src/lib.rs", merge.as_str())), "{paths:?}");
        assert!(
            paths.contains(&("tools/a.exe", binary.as_str())),
            "{paths:?}"
        );
        assert!(
            !paths.iter().any(|(p, _)| *p == ".github/CODEOWNERS"),
            "{paths:?}"
        );

        // The same file in a commit of ours is checked, and refused.
        let ours = repo.commit(".github/CODEOWNERS", b"* @us\n", "ours: owners");
        let items = list(repo.path(), &Scope::Commits(range)).unwrap();
        let refused: Vec<_> = items
            .iter()
            .filter(|i| i.path == ".github/CODEOWNERS")
            .map(|i| {
                (
                    i.commit.clone().unwrap(),
                    check(&i.path, &i.read(repo.path()).unwrap()),
                )
            })
            .collect();
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert_eq!(refused[0].0, ours);
        assert!(!refused[0].1.is_empty());
    }

    #[test]
    fn an_unreadable_file_fails() {
        // A directory where a file is expected: reading it errors everywhere.
        let dir = std::env::temp_dir();
        let read = read_working_file(&dir);
        assert!(read.is_err());
        let problems = inspect("crates/x/src/lib.rs", None, read);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("cannot be read"), "{problems:?}");
    }

    #[test]
    fn the_exception_holds_only_for_its_blob() {
        let (path, blob, _) = EXCEPTIONS[0];
        let data = b"\x00\x01\x02 tables".to_vec();
        // The pinned content is exempt, even unreadable here.
        assert!(inspect(path, Some(blob), Ok(data.clone())).is_empty());
        assert!(inspect(path, Some(blob), Err("x".to_owned())).is_empty());
        // Other content at the same path is checked like any file.
        let other = "f".repeat(40);
        assert!(!inspect(path, Some(&other), Ok(data.clone())).is_empty());
        // No blob id (it could not be computed): checked.
        assert!(!inspect(path, None, Ok(data.clone())).is_empty());
        // The pinned blob elsewhere is not exempt.
        assert!(!inspect("crates/x/src/tables.bin", Some(blob), Ok(data)).is_empty());
    }

    #[test]
    fn accepts_source_and_the_replacement_tree() {
        assert!(check("crates/x/src/lib.rs", b"fn main() {}\n").is_empty());
        assert!(check(".gitignore", b"/target\n").is_empty());
        assert!(check(".githooks/pre-commit", b"#!/bin/sh\n").is_empty());
        assert!(
            check(
                "shaders/replace/0123456789abcdef.compute.hlsl",
                b"[numthreads(64,1,1)]\n"
            )
            .is_empty()
        );
        assert!(check("shaders/replace/0123456789abcdef.compute.views", b"t0 2d\n").is_empty());
        // 2 MiB of 80-column text: over the general limit, under the tree's.
        let big: Vec<u8> = (0..2 * 1024 * 1024)
            .map(|i| if i % 80 == 79 { b'\n' } else { b'a' })
            .collect();
        assert!(check("shaders/replace/big.compute.hlsl", &big).is_empty());
        assert!(!check("crates/x/src/big.rs", &big).is_empty());
    }

    #[test]
    fn replacement_types_only_in_the_replacement_tree() {
        assert!(!check("crates/x/src/a.views", b"t0\n").is_empty());
        assert!(!check("shaders/replace/a.dxil", b"text").is_empty());
        assert!(!check("shaders/replace/notes.txt", b"text").is_empty());
    }

    #[test]
    fn rejects_game_like_files() {
        for (path, bytes) in [
            ("bin/game.exe", &b"MZ\x90\0"[..]),
            ("notes.txt", b"MZ\x90\0"),
            ("x/game.rpf", b"RPF8...."),
            ("x/a.txt", b"RPF7 data"),
            ("dump.dmp", b"MDMP"),
            ("cap.wpix", b"text"),
            ("t.dds", b"DDS \x7c\0\0\0"),
            ("db.i64", b"IDA2"),
            ("a.zip", b"PK\x03\x04"),
            ("s.dxil", b"DXBC"),
            ("data.bin", b"hello"),
        ] {
            assert!(!check(path, bytes).is_empty(), "{path} passed");
        }
        let mut xvd = vec![b' '; 0x300];
        xvd[0x200..0x208].copy_from_slice(b"msft-xvd");
        assert!(!check("a.txt", &xvd).is_empty());
        assert!(
            !check("a.rs", &vec![b'a'; 1100 * 1024]).is_empty(),
            "too big"
        );
    }

    #[test]
    fn rejects_data_smuggled_into_text() {
        let blob = format!("const DATA: &str = \"{}\";", "A1".repeat(400));
        assert!(!check("src/blob.rs", blob.as_bytes()).is_empty());
        // `xxd -i` style: 1024 synthetic bytes as hex literals.
        let lits: Vec<String> = (0..1024u32)
            .map(|i| format!("0x{:02x}", (i * 37 + 11) % 256))
            .collect();
        let src = format!("pub const DATA: [u8; 1024] = [{}];\n", lits.join(", "));
        assert!(!check("src/data.rs", src.as_bytes()).is_empty());
        // A table of 66 offsets, like upstream's, stays legal.
        let table: Vec<String> = (0..66u32)
            .map(|i| format!("0x{:08x}", i * 0x1234))
            .collect();
        let src = format!("const T: [u32; 66] = [{}];\n", table.join(", "));
        assert!(check("src/table.rs", src.as_bytes()).is_empty());
    }

    #[test]
    fn rejects_listings_but_not_comments_citing_a_few_names() {
        let listing = "__int64 __fastcall sub_140001000(__int64 a1)\n{\n  _QWORD *v1;\n  LODWORD(v1) = *(_DWORD *)(a1 + 8);\n  return *(_QWORD *)qword_146000000;\n}\n".repeat(4);
        assert!(!check("notes/f.c", listing.as_bytes()).is_empty());
        let names: String = (0..50)
            .map(|i| format!("loc_1400{i:05X}: jmp short loc_1400{:05X}\n", i + 1))
            .collect();
        assert!(!check("notes/f.txt", names.as_bytes()).is_empty());
        let comment =
            "// The title's settings getter (sub_14504C1B0) reads qword_1461ECEF0.\nfn f() {}\n";
        assert!(check("src/hooks.rs", comment.as_bytes()).is_empty());
        // Identifiers that merely contain the words stay legal.
        assert!(check("src/a.rs", b"const MAX_BYTE: u8 = 1; let sub_total = 2;\n").is_empty());
    }

    #[test]
    fn reads_raw_diff_records() {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let raw = format!(
            ":000000 100644 {z} {a} A\0new.rs\0:100644 100644 {a} {b} R090\0old.rs\0moved.rs\0:100644 000000 {b} {z} D\0gone.rs\0",
            z = "0".repeat(40)
        );
        let got = raw_changes(raw.as_bytes());
        assert_eq!(
            got,
            vec![
                (a.clone(), "new.rs".to_owned()),
                (b.clone(), "moved.rs".to_owned())
            ]
        );
    }
}
