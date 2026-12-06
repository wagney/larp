//! P01: keep the unwired engine crates within ADRs 0037 and 0048.
//!
//! In this fork the `porto-` prefix is not the rule: a wired `porto-` crate
//! exists (`porto-fgpace`, `porto-e21probe`, which `larp-gpu` depends on; and
//! `porto-v16` as it lands). So the crates that must stay unwired are listed
//! **by name** here, the eleven ported from `victory-native` at `de82dc1`
//! (V21a).

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The eleven crates that must stay unwired: each depends only on another of
/// the eleven (no non-Porto dependency, and not on a wired `porto-` crate,
/// which would pull in its own non-Porto dependencies) and no
/// `unsafe`, so they port cleanly and wait for their wiring gate. Listing them
/// by name (not by prefix) is what lets `porto-fgpace`/`porto-e21probe` be wired.
const UNWIRED: [&str; 11] = [
    "porto-descriptors",
    "porto-engine",
    "porto-hooks",
    "porto-hybrid",
    "porto-memory",
    "porto-model",
    "porto-recorder",
    "porto-replay",
    "porto-resources",
    "porto-sync",
    "porto-types",
];

/// Whether `name` is one of the eleven unwired crates.
fn is_unwired(name: &str) -> bool {
    UNWIRED.contains(&name)
}

#[test]
fn workspace_respects_porto_boundary() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let violations = check_workspace(root);
    assert!(violations.is_empty(), "\n{}", violations.join("\n"));
}

fn check_workspace(root: &Path) -> Vec<String> {
    let mut violations = Vec::new();
    let mut checked = BTreeSet::new();
    check_packages(root, root, &mut checked, &mut violations);

    // Keep checking an unwired crate if the workspace explicitly excludes it.
    let crates = root.join("crates");
    match fs::read_dir(&crates) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry.expect("read crates directory entry");
                if !is_unwired(&entry.file_name().to_string_lossy()) {
                    continue;
                }
                let manifest = entry.path().join("Cargo.toml");
                if manifest.is_file() && !checked.contains(&manifest_key(&manifest)) {
                    check_packages(root, &entry.path(), &mut checked, &mut violations);
                }
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => panic!("read {}: {error}", crates.display()),
    }

    violations.sort();
    violations.dedup();
    violations
}

fn manifest_key(manifest: &Path) -> PathBuf {
    manifest
        .canonicalize()
        .unwrap_or_else(|error| panic!("locate {}: {error}", manifest.display()))
}

fn check_packages(
    root: &Path,
    directory: &Path,
    checked: &mut BTreeSet<PathBuf>,
    violations: &mut Vec<String>,
) {
    // Let Cargo interpret dependency aliases, target tables and workspace inheritance.
    let output = Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
            "--locked",
        ])
        .current_dir(directory)
        .output()
        .expect("run cargo metadata");
    assert!(
        output.status.success(),
        "cargo metadata: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata = String::from_utf8(output.stdout).expect("Cargo metadata is UTF-8");

    for package in json_items(field(&metadata, "packages")) {
        let name = json_string(field(package, "name"));
        let is_porto = is_unwired(&name);
        let manifest = PathBuf::from(json_string(field(package, "manifest_path")));
        if !checked.insert(manifest_key(&manifest)) {
            continue;
        }
        let path = manifest.strip_prefix(root).unwrap_or(&manifest);
        for dependency in json_items(field(package, "dependencies")) {
            let dependency = json_string(field(dependency, "name"));
            if is_porto && !is_unwired(&dependency) {
                // One of the eleven may depend only on another of the eleven:
                // a wired `porto-` crate (porto-fgpace, porto-v16) brings its
                // own non-Porto dependencies, so a dependency on one of those
                // from a crate that must stay unwired is a violation too.
                violations.push(format!(
                    "{}: non-Porto dependency {dependency}. Defer to {} (ADR 0048)",
                    path.display(),
                    wiring_task(&name)
                ));
            } else if !is_porto && is_unwired(&dependency) {
                // A crate not in the eleven must not depend on one of them:
                // that would be the wiring the eleven wait for. A wired
                // `porto-` crate (porto-fgpace, porto-e21probe) may be depended on.
                violations.push(format!(
                    "{}: existing crate {name} depends on the unwired {dependency}; defer wiring to N2 (ADR 0048)",
                    path.display()
                ));
            }
        }
        if is_porto {
            let package = manifest.parent().unwrap();
            check_sources(root, &name, package, &package.join("target"), violations)
                .unwrap_or_else(|error| panic!("scan {}: {error}", path.display()));
        }
    }
}

fn wiring_task(name: &str) -> &'static str {
    match name {
        "porto-types" | "porto-hooks" | "porto-model" => "N2",
        "porto-hybrid" => "N3",
        "porto-replay" => "N3b",
        "porto-resources" => "N4",
        "porto-descriptors" => "N5",
        "porto-recorder" => "N6",
        "porto-sync" => "N7",
        "porto-memory" => "N9",
        _ => "the owning N task",
    }
}

fn check_sources(
    root: &Path,
    name: &str,
    dir: &Path,
    build_output: &Path,
    violations: &mut Vec<String>,
) -> io::Result<()> {
    let upper_layer = matches!(
        name,
        "porto-types" | "porto-hooks" | "porto-model" | "porto-hybrid"
    );
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() && path != build_output {
            check_sources(root, name, &path, build_output, violations)?;
        } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "rs") {
            let source = fs::read_to_string(&path)?;
            for (offset, ident) in identifiers(&source) {
                let rule = if ident == "unsafe" {
                    "unsafe code"
                } else if upper_layer && is_graphics_name(ident) {
                    "D3D, Direct3D or DXGI name in an upper layer"
                } else {
                    continue;
                };
                let task = wiring_task(name);
                let file = path.strip_prefix(root).unwrap_or(&path).display();
                let line = source[..offset]
                    .bytes()
                    .filter(|&byte| byte == b'\n')
                    .count()
                    + 1;
                if ident == "unsafe" {
                    violations.push(format!("{file}:{line}: {rule}; defer to {task} (ADR 0048)"));
                } else {
                    violations.push(format!(
                        "{file}:{line}: {rule}: {ident}; keep it behind the backend during {task} (ADR 0037)"
                    ));
                }
            }
        }
    }
    Ok(())
}

fn is_graphics_name(ident: &str) -> bool {
    if ident.starts_with(|ch: char| ch.is_ascii_digit()) {
        return false;
    }
    let ident = ident.to_ascii_lowercase();
    ["d3d", "direct3d", "dxgi"]
        .iter()
        .any(|name| ident.contains(name))
}

fn identifiers(source: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut offset = 0;
    std::iter::from_fn(move || {
        while offset < source.len() {
            let start = offset;
            let rest = &source.as_bytes()[start..];
            if let Some(length) = non_code_length(rest) {
                offset += length;
                continue;
            }
            let prefix = usize::from(
                rest.starts_with(b"r#")
                    && rest.get(2).is_some_and(|&byte| is_identifier_byte(byte)),
            ) * 2;
            if is_identifier_byte(rest[0]) {
                let end = prefix
                    + rest[prefix..]
                        .iter()
                        .position(|&byte| !is_identifier_byte(byte))
                        .unwrap_or(rest.len() - prefix);
                offset += end;
                return Some((start, &source[start..offset]));
            }
            offset += 1;
        }
        None
    })
}

fn is_identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || !byte.is_ascii()
}

fn non_code_length(rest: &[u8]) -> Option<usize> {
    if rest.starts_with(b"//") {
        return Some(
            rest.iter()
                .position(|&byte| byte == b'\n')
                .unwrap_or(rest.len()),
        );
    }
    if rest.starts_with(b"/*") {
        let mut end = 2;
        let mut depth = 1;
        while end + 1 < rest.len() {
            match &rest[end..end + 2] {
                b"/*" => depth += 1,
                b"*/" => depth -= 1,
                _ => {
                    end += 1;
                    continue;
                }
            }
            end += 2;
            if depth == 0 {
                return Some(end);
            }
        }
        return Some(rest.len());
    }
    if rest[0] == b'"' {
        return Some(quoted_end(rest));
    }
    if let Some(tail) = rest.strip_prefix(b"'") {
        return char_literal_length(tail);
    }
    for prefix in [b"r".as_slice(), b"br", b"cr"] {
        if let Some(tail) = rest.strip_prefix(prefix) {
            let hashes = tail.iter().take_while(|&&byte| byte == b'#').count();
            if tail.get(hashes) == Some(&b'"') {
                let closing = &tail[..hashes];
                let start = prefix.len() + hashes + 1;
                return Some(
                    rest[start..]
                        .windows(hashes + 1)
                        .position(|window| window[0] == b'"' && &window[1..] == closing)
                        .map_or(rest.len(), |end| start + end + hashes + 1),
                );
            }
        }
    }
    None
}

fn char_literal_length(tail: &[u8]) -> Option<usize> {
    let first = *tail.first()?;
    let width = match (first, tail.get(1)) {
        (b'\\', Some(b'u')) => tail.iter().position(|&byte| byte == b'}')? + 1,
        (b'\\', Some(b'x')) => 4,
        (b'\\', Some(_)) => 2,
        _ if first.is_ascii() => 1,
        _ => {
            1 + tail[1..]
                .iter()
                .take_while(|&&byte| byte & 0xc0 == 0x80)
                .count()
        }
    };
    (tail.get(width) == Some(&b'\'')).then_some(width + 2)
}

// Cargo's versioned JSON output is the input. Read only the arrays, objects and
// strings needed here so this integration test adds no crate dependency.
fn field<'a>(object: &'a str, name: &str) -> &'a str {
    for item in json_items(object) {
        let (key, value) = item.split_once(':').expect("Cargo metadata object member");
        if key.trim().trim_matches('"') == name {
            return value.trim();
        }
    }
    panic!("Cargo metadata is missing {name}");
}

fn json_items(input: &str) -> impl Iterator<Item = &str> {
    let input = input.trim();
    let mut remaining = input[1..input.len() - 1].trim();
    std::iter::from_fn(move || {
        if remaining.is_empty() {
            return None;
        }
        let bytes = remaining.as_bytes();
        let mut depth = 0;
        let mut offset = 0;
        while offset < bytes.len() {
            match bytes[offset] {
                b'"' => {
                    offset += quoted_end(&bytes[offset..]);
                    continue;
                }
                b'[' | b'{' => depth += 1,
                b']' | b'}' => depth -= 1,
                b',' if depth == 0 => break,
                _ => {}
            }
            offset += 1;
        }
        let item = remaining[..offset].trim();
        remaining = remaining.get(offset + 1..).unwrap_or_default().trim_start();
        Some(item)
    })
}

fn quoted_end(bytes: &[u8]) -> usize {
    let mut offset = 1;
    while offset < bytes.len() {
        match bytes[offset] {
            b'"' => return offset + 1,
            b'\\' => offset += 2,
            _ => offset += 1,
        }
    }
    bytes.len()
}

fn json_string(input: &str) -> String {
    let inner = input
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .expect("Cargo metadata string");
    let mut chars = inner.chars();
    let mut result = String::new();
    while let Some(ch) = chars.next() {
        result.push(if ch == '\\' {
            match chars.next().expect("JSON escape") {
                ch @ ('"' | '\\' | '/') => ch,
                'b' => '\u{8}',
                'f' => '\u{c}',
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                'u' => {
                    let digits: String = chars.by_ref().take(4).collect();
                    char::from_u32(u32::from_str_radix(&digits, 16).expect("JSON escape"))
                        .expect("Unicode scalar in Cargo metadata")
                }
                escape => panic!("unknown JSON escape {escape}"),
            }
        } else {
            ch
        });
    }
    result
}

#[test]
fn rejects_a_windows_dependency_even_when_renamed_and_target_specific() {
    let fixture = Fixture::new(
        r#"
[workspace.dependencies]
platform = { package = "windows-sys", path = "windows-sys" }
"#,
    );
    fixture.package("windows-sys", "", "");
    fixture.package(
        "porto-resources",
        "\n[target.'cfg(windows)'.build-dependencies]\nplatform.workspace = true\n",
        "",
    );
    fixture.expect_violation("non-Porto dependency windows-sys", "N4");
}

#[test]
fn rejects_unsafe_in_a_porto_crate() {
    let fixture = Fixture::new("");
    fixture.package("porto-memory", "", "pub unsafe fn update() {}");
    fixture.expect_violation("unsafe code", "N9");
}

#[test]
fn rejects_wiring_an_existing_crate_before_n2() {
    let fixture = Fixture::new("");
    fixture.package("porto-types", "", "");
    fixture.package(
        "legacy-app",
        "\n[dev-dependencies]\nengine = { package = 'porto-types', path = '../porto-types' }\n",
        "",
    );
    fixture.expect_violation(
        "existing crate legacy-app depends on the unwired porto-types",
        "N2",
    );
}

#[test]
fn rejects_graphics_names_in_each_upper_layer() {
    for (name, ident, task) in [
        ("porto-types", "D3D12_RESOURCE_DESC", "N2"),
        ("porto-hooks", "ID3D12GraphicsCommandList", "N2"),
        ("porto-model", "IDXGIFactory", "N2"),
        ("porto-hybrid", "ID3D12Device", "N3"),
        ("porto-model", "Direct3D12", "N2"),
        ("porto-types", "D3D_PRIMITIVE_TOPOLOGY", "N2"),
    ] {
        let fixture = Fixture::new("");
        fixture.package(name, "", &format!("pub struct {ident};"));
        fixture.expect_violation(ident, task);
    }
}

#[test]
fn accepts_a_workspace_without_porto_crates() {
    let fixture = Fixture::new("");
    fixture.package("windows", "", "");
    fixture.package(
        "legacy-app",
        "\n[dependencies]\nwindows = { path = '../windows' }\n",
        "pub unsafe fn old_code() {}",
    );
    assert!(check_workspace(&fixture.0).is_empty());
}

#[test]
fn accepts_a_wired_porto_crate_as_a_dependency() {
    // In the fork a `porto-` crate exists that is wired (`porto-fgpace`,
    // `porto-e21probe`). A crate depending on it is not wiring one of the
    // eleven, so the boundary must allow it — this is why the rule is the
    // eleven-name list, not the `porto-` prefix.
    let fixture = Fixture::new("");
    fixture.package("porto-fgpace", "", "");
    fixture.package(
        "larp-gpu",
        "\n[dependencies]\nporto-fgpace = { path = '../porto-fgpace' }\n",
        "",
    );
    assert!(check_workspace(&fixture.0).is_empty());
}

#[test]
fn rejects_one_of_the_eleven_depending_on_a_wired_porto_crate() {
    // A wired `porto-` crate (porto-fgpace) carries its own non-Porto
    // dependencies (tracing), so an unwired crate must not depend on it: that
    // would pull tracing, then the host, into a crate that must stay unwired
    // (ADR 0048). The prefix rule missed this because "porto-fgpace" matches
    // "porto-"; the eleven-name list catches it.
    let fixture = Fixture::new("");
    fixture.package("tracing", "", "");
    fixture.package(
        "porto-fgpace",
        "\n[dependencies]\ntracing = { path = '../tracing' }\n",
        "",
    );
    fixture.package(
        "porto-model",
        "\n[dependencies]\nporto-fgpace = { path = '../porto-fgpace' }\n",
        "",
    );
    fixture.expect_violation("non-Porto dependency porto-fgpace", "N2");
}

#[test]
fn accepts_safe_code_and_unwired_dependencies_between_porto_crates() {
    let fixture = Fixture::new("");
    fixture.package("porto-types", "", "");
    fixture.package(
        "porto-hybrid",
        "\n[dependencies]\nporto-types = { path = '../porto-types' }\n",
        r###"
#![forbid(unsafe_code)]
fn r#unsafe() {}
const MAGIC: u32 = 0xD3D12;
/* A nested /* unsafe */ comment about DXGI. */
fn text<'a>(_: &'a str) -> &'a str {
    let _ = '"';
    let _ = "the \"unsafe\" DXGI type";
    let _ = br##"ignore the quote " and unsafe and DXGI"##;
    "ok"
}
"###,
    );
    fixture.package("porto-resources", "", "pub struct ID3D12Resource;");
    assert!(check_workspace(&fixture.0).is_empty());
}

#[test]
fn rejects_a_violation_in_an_excluded_porto_crate() {
    let fixture = Fixture::new("");
    fs::write(
        fixture.0.join("Cargo.toml"),
        "[workspace]\nresolver = '3'\nmembers = ['legacy-app']\nexclude = ['crates/porto-resources']\n",
    )
    .unwrap();
    fixture.package("legacy-app", "", "");
    fixture.package("crates/porto-resources", "", "fn copy() { unsafe {} }");
    fixture.expect_violation("unsafe code", "N4");
}

#[test]
fn rejects_directx_dependencies_in_the_backend_layer() {
    for dependency in ["d3d12", "dxgi"] {
        let fixture = Fixture::new("");
        fixture.package(dependency, "", "");
        fixture.package(
            "porto-resources",
            &format!("\n[dependencies]\ngraphics = {{ package = '{dependency}', path = '../{dependency}' }}\n"),
            "",
        );
        fixture.expect_violation(&format!("non-Porto dependency {dependency}"), "N4");
    }
}

#[test]
fn rejects_a_host_dependency_that_brings_in_windows() {
    let fixture = Fixture::new("");
    fixture.package("windows", "", "");
    fixture.package(
        "victory-gpu",
        "\n[dependencies]\nwindows = { path = '../windows' }\n",
        "",
    );
    fixture.package(
        "porto-model",
        "\n[dependencies]\nvictory-gpu = { path = '../victory-gpu' }\n",
        "",
    );
    fixture.expect_violation("non-Porto dependency victory-gpu", "N2");
}

#[test]
fn checks_source_modules_named_target_but_skips_build_output() {
    let fixture = Fixture::new("");
    fixture.package("porto-resources", "", "pub mod target;");
    let package = fixture.0.join("porto-resources");
    let module = package.join("src/target");
    let build_output = package.join("target");
    fs::create_dir_all(&module).unwrap();
    fs::create_dir_all(&build_output).unwrap();
    fs::write(module.join("mod.rs"), "pub unsafe fn update() {}").unwrap();
    fs::write(
        build_output.join("generated.rs"),
        "pub unsafe fn generated() {}",
    )
    .unwrap();

    fixture.expect_violation("mod.rs:1: unsafe code", "N4");
}

struct Fixture(PathBuf);

impl Fixture {
    fn new(workspace_dependencies: &str) -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "porto-boundary-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).expect("create fresh fixture directory");
        let fixture = Self(root);
        fs::write(
            fixture.0.join("Cargo.toml"),
            format!("[workspace]\nresolver = '3'\nmembers = ['*/']\n{workspace_dependencies}"),
        )
        .unwrap();
        fixture
    }

    fn package(&self, path: &str, dependencies: &str, source: &str) {
        let dir = self.0.join(path);
        let name = dir.file_name().unwrap().to_str().unwrap();
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(
            dir.join("Cargo.toml"),
            format!(
                "[package]\nname = '{name}'\nversion = '0.1.0'\nedition = '2024'\n{dependencies}"
            ),
        )
        .unwrap();
        fs::write(dir.join("src/lib.rs"), source).unwrap();
    }

    fn expect_violation(&self, rule: &str, task: &str) {
        let result = check_workspace(&self.0);
        assert_eq!(result.len(), 1, "{result:#?}");
        assert!(
            result[0].contains(rule) && result[0].contains(task),
            "{result:#?}"
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
