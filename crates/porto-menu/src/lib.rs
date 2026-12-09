//! V29 (moesuito-dev/porto#673): the "Porto" page of larp's F10 menu.
//!
//! The fork's user-facing switches exist only as environment variables. This
//! crate is the table the page is built from and the `[porto]` section of
//! `settings.ini` it is kept in. It has **no dependency on `larp-hle`**: the
//! wiring (the tab, the rows, the section) is a few `// porto:` lines there,
//! and the table stays testable on its own.
//!
//! Behind `LARP_V29_PORTO_MENU` (off): with it off, larp's menu is upstream's
//! and a `[porto]` section is ignored, which is the inert line the task file
//! asks for.

use std::collections::BTreeMap;

/// The switch that turns the page on.
pub const SWITCH: &str = "LARP_V29_PORTO_MENU";

/// Whether the page exists in this run.
#[inline]
pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var(SWITCH).is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("Porto menu ({SWITCH}): the F10 menu carries a Porto page");
        }
        on
    })
}

/// When a change takes effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    /// The crate reads its switch again while the title runs.
    Now,
    /// Read once at start (`OnceLock`): the row says "next start".
    NextStart,
}

/// One row of the page: the switch, its choices, and when it takes effect.
#[derive(Clone, Copy, Debug)]
pub struct Row {
    /// The option's key in `[porto]` and its i18n key (`porto.<key>`).
    pub key: &'static str,
    /// The environment variable that wins over the file.
    pub env: &'static str,
    /// `(value, i18n key of the choice)`, the first the default.
    pub choices: &'static [(&'static str, &'static str)],
    pub when: When,
    /// The i18n key of the one-line help.
    pub help: &'static str,
}

/// The rows, and the only list the page and the registry check share.
///
/// **Only user-facing switches are here** — the rule in `docs/fork/SWITCHES.md`:
/// a switch is user-facing if it changes what the player sees or feels. A
/// probe, a comparator or a counter never is.
pub const ROWS: &[Row] = &[
    Row {
        key: "fg_pacing",
        env: "LARP_V22_FG_PACING",
        choices: &[("1", "porto.on"), ("0", "porto.off")],
        when: When::NextStart,
        help: "porto.fg_pacing.help",
    },
    Row {
        key: "fg_output_cap",
        env: "LARP_V27_FG_OUTPUT_CAP",
        choices: &[("1", "porto.on"), ("0", "porto.off")],
        when: When::NextStart,
        help: "porto.fg_output_cap.help",
    },
    Row {
        key: "display_paced",
        env: "LARP_V27_DISPLAY_PACED",
        choices: &[("0", "porto.off"), ("1", "porto.on")],
        when: When::NextStart,
        help: "porto.display_paced.help",
    },
    Row {
        key: "antilag2",
        env: "LARP_V23_ANTILAG2",
        choices: &[("0", "porto.off"), ("1", "porto.on")],
        when: When::NextStart,
        help: "porto.antilag2.help",
    },
    Row {
        key: "zlib_cache",
        env: "LARP_V16_ZLIB_CACHE",
        choices: &[("1", "porto.on"), ("0", "porto.off")],
        when: When::NextStart,
        help: "porto.zlib_cache.help",
    },
    Row {
        key: "amd_only_copy",
        env: "LARP_AMD_ONLY_COPY",
        choices: &[("0", "porto.off"), ("1", "porto.on")],
        when: When::NextStart,
        help: "porto.amd_only_copy.help",
    },
    Row {
        key: "low_room_mb",
        env: "LARP_LOW_ROOM_MB",
        // Off, then the two sizes the AMD boot stop needed and a larger one.
        choices: &[
            ("0", "porto.off"),
            ("512", "porto.mb.512"),
            ("1024", "porto.mb.1024"),
            ("2048", "porto.mb.2048"),
        ],
        when: When::NextStart,
        help: "porto.low_room_mb.help",
    },
    Row {
        key: "v21c_pass",
        env: "LARP_V21C_PASS",
        // On by default (class C): `direct` records the pass natively, `0`
        // turns it off. `time` is a measurement mode and stays environment-only.
        choices: &[("direct", "porto.on"), ("0", "porto.off")],
        when: When::NextStart,
        help: "porto.v21c_pass.help",
    },
];

/// Where a row's effective value came from, which the run log prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The environment variable is set before the start: it wins.
    Environment,
    /// The menu wrote it into `settings.ini`'s `[porto]` section.
    File,
    /// The menu put it into the environment at start (`set_by_menu`), which is
    /// **not** the same as a person setting it: the row must not say "ambiente".
    Menu,
    /// Nothing set it.
    Default,
}

/// A row's value and where it came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Value<'a> {
    pub value: &'a str,
    pub source: Source,
}

/// What the page shows for `row`: the environment first, then the file, then
/// the default. `menu_set` names the variables the menu itself put into the
/// environment at start, so they are `Source::Menu` and not "ambiente".
pub fn effective<'a>(
    row: &'a Row,
    from_env: Option<&'a str>,
    from_file: Option<&'a str>,
    menu_set: &[&str],
) -> Value<'a> {
    if let Some(v) = from_env.filter(|v| !v.trim().is_empty()) {
        let source = if menu_set.contains(&row.env) {
            Source::Menu
        } else {
            Source::Environment
        };
        return Value {
            value: v.trim(),
            source,
        };
    }
    if let Some(v) = from_file.filter(|v| !v.trim().is_empty()) {
        return Value {
            value: v.trim(),
            source: Source::File,
        };
    }
    Value {
        value: row.choices[0].0,
        source: Source::Default,
    }
}

/// Whether `row` may be edited: a value the **environment** fixed is refused,
/// with the note larp uses for its own options. A value the menu itself put
/// there (`Source::Menu`) is the menu's to change.
pub fn editable(row: &Row, from_env: Option<&str>, menu_set: &[&str]) -> bool {
    match from_env.filter(|v| !v.trim().is_empty()) {
        None => true,
        Some(_) => menu_set.contains(&row.env),
    }
}

/// Which row a `[porto]` key names.
pub fn row_for(key: &str) -> Option<&'static Row> {
    ROWS.iter().find(|r| r.key == key)
}

/// The `[porto]` section of `settings.ini`, as the page keeps it: `key = value`
/// lines, one per row, with no comment and no other section touched.
pub fn render(values: &BTreeMap<&str, &str>) -> String {
    let mut out = String::from("[porto]\n");
    for row in ROWS {
        // Only a row the page knows, and only a choice it offers: a stray line
        // in the file cannot reach the environment.
        let Some(&(value, _)) = values
            .get(row.key)
            .and_then(|v| row.choices.iter().find(|(c, _)| c == v))
        else {
            continue;
        };
        out.push_str(row.key);
        out.push_str(" = ");
        out.push_str(value);
        out.push('\n');
    }
    out
}

/// The `[porto]` values in `settings.ini`'s text, ignoring every other section
/// and every comment. A key the page does not know is left out, so an older
/// file cannot reintroduce a switch that was removed.
pub fn parse(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut in_porto = false;
    for raw in text.lines() {
        let line = raw.split([';', '#']).next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_porto = line[1..line.len() - 1].trim().eq_ignore_ascii_case("porto");
            continue;
        }
        if !in_porto {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        if row_for(k).is_some() && !v.is_empty() {
            out.insert(k.to_owned(), v.to_owned());
        }
    }
    out
}

/// 1-based line numbers in `settings.ini`'s `text` that sit inside a `[porto]`
/// section (excluding section headers), computed in a single O(n) pass.
/// Strips a leading UTF-8 BOM the same way `larp-hle::settings::file::File::parse`
/// does, so line numbers match `File::entries()`.
pub fn porto_section_lines(text: &str) -> std::collections::BTreeSet<usize> {
    let mut out = std::collections::BTreeSet::new();
    let mut in_porto = false;
    for (idx, raw) in text.trim_start_matches('\u{FEFF}').lines().enumerate() {
        let line = raw.split([';', '#']).next().unwrap_or("").trim();
        let is_header = line.starts_with('[') && line.ends_with(']');
        if is_header {
            in_porto = line[1..line.len() - 1].trim().eq_ignore_ascii_case("porto");
        } else if in_porto {
            out.insert(idx + 1);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_on_only_for_one() {
        let on = |v: Option<&str>| v.is_some_and(|v| v.trim() == "1");
        for off in [None, Some("0"), Some("on"), Some(""), Some("yes")] {
            assert!(!on(off), "{off:?}");
        }
        assert!(on(Some("1")));
    }

    #[test]
    fn the_environment_wins_over_the_file() {
        let row = row_for("fg_pacing").expect("the row");
        let v = effective(row, Some("0"), Some("1"), &[]);
        assert_eq!(
            v,
            Value {
                value: "0",
                source: Source::Environment
            }
        );
    }

    /// A value with no environment variable and a file value is `File`, not
    /// `Default`. The boot log once passed `None` for the file, so every row
    /// read out of `settings.ini` was logged as `Default` -- a reader checking
    /// a run's settings was told the row was unset when it was set.
    #[test]
    fn a_value_from_the_file_reports_file_and_not_default() {
        let row = row_for("fg_pacing").expect("the row");
        assert_eq!(
            effective(row, None, Some("1"), &[]),
            Value {
                value: "1",
                source: Source::File
            }
        );
        // The three it can also answer, so a change to one arm is visible here.
        assert_eq!(effective(row, None, None, &[]).source, Source::Default);
        assert_eq!(
            effective(row, Some("1"), None, &[]).source,
            Source::Environment
        );
        assert_eq!(
            effective(row, Some("1"), None, &[row.env]).source,
            Source::Menu
        );
        // An all-whitespace file value is not a value: it falls to the default.
        assert_eq!(
            effective(row, None, Some("   "), &[]).source,
            Source::Default
        );
    }

    #[test]
    fn a_value_the_menu_set_at_start_is_not_shown_as_ambiente() {
        // `menu_choices` puts each next-start value into the environment; that
        // is the menu's own doing, and the row must not refuse its own edit
        // because of it (`set_by_menu`, extra.rs:255).
        let row = row_for("zlib_cache").expect("the row");
        let v = effective(row, Some("1"), None, &["LARP_V16_ZLIB_CACHE"]);
        assert_eq!(v.source, Source::Menu);
        assert!(editable(row, Some("1"), &["LARP_V16_ZLIB_CACHE"]));
        // A person's variable is refused.
        assert!(!editable(row, Some("1"), &[]));
        assert!(editable(row, None, &[]));
    }

    #[test]
    fn the_file_is_read_back_and_nothing_else_is_touched() {
        let text = "\
; a comment
[picture]
language = en

[porto]
fg_pacing = 1
low_room_mb = 1024
not_a_row = 1

[untested]
bvh_quality = default
";
        let got = parse(text);
        assert_eq!(got.get("fg_pacing").map(String::as_str), Some("1"));
        assert_eq!(got.get("low_room_mb").map(String::as_str), Some("1024"));
        assert_eq!(
            got.get("not_a_row"),
            None,
            "a key the page does not know is left out"
        );
        assert_eq!(got.len(), 2);
    }

    #[test]
    fn a_value_outside_the_rows_choices_never_reaches_the_file() {
        let mut values = BTreeMap::new();
        values.insert("fg_pacing", "1");
        let out = render(&values);
        assert_eq!(out, "[porto]\nfg_pacing = 1\n");
        let mut bad = BTreeMap::new();
        bad.insert("fg_pacing", "2"); // not a choice
        assert_eq!(render(&bad), "[porto]\n");
    }

    #[test]
    fn the_table_and_the_registry_agree_in_both_directions() {
        // The check the task file asks for: every row has a switch file whose
        // `Menu:` line says yes, and every switch file whose `Menu:` line says
        // yes has a row. One direction alone would let a switch be marked
        // user-facing and never appear, or appear without being marked.
        //
        // The line itself is **required** (`docs/fork/SWITCHES.md`: the file
        // template has it). A missing line defaulting to `no` would silently
        // wave a user-facing switch past this check -- which is what happened
        // to `LARP_OVERLAY_SCALE`, a legibility switch with no `Menu:` line.
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/fork/switches");
        let mut marked_yes: Vec<String> = Vec::new();
        for entry in std::fs::read_dir(dir).expect("the switch registry") {
            let path = entry.expect("a dir entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_owned();
            let text = std::fs::read_to_string(&path).expect("a switch file");
            let line = text.lines().find(|l| l.starts_with("- **Menu:**"));
            let Some(line) = line else {
                panic!("{name}: its switch file has no `Menu:` line (SWITCHES.md requires one)");
            };
            if line.contains("yes") {
                marked_yes.push(name);
            }
        }
        let rows: Vec<String> = ROWS.iter().map(|r| r.env.to_owned()).collect();
        for row in &rows {
            assert!(
                marked_yes.contains(row),
                "{row} is a row in the page but its switch file does not say `Menu: yes`"
            );
        }
        for marked in &marked_yes {
            if marked == SWITCH {
                continue; // the page's own switch cannot list itself
            }
            assert!(
                rows.contains(marked),
                "{marked} says `Menu: yes` but the page has no row for it"
            );
        }
    }

    #[test]
    fn a_menu_value_is_editable_and_the_edit_wins_over_the_stale_copy() {
        // The bug the review at bea837c found: `load` writes a menu value into
        // the environment AND into the state; `effective` then preferred the
        // environment, so editing the row changed nothing. `Source::Menu` is
        // what tells the two apart, and `editable` must let the menu's own
        // value through.
        let row = row_for("zlib_cache").expect("the row");
        let menu_set = ["LARP_V16_ZLIB_CACHE"];
        let v = effective(row, Some("0"), Some("1"), &menu_set);
        assert_eq!(v.source, Source::Menu, "the menu's own value, not ambiente");
        assert!(
            editable(row, Some("0"), &menu_set),
            "the menu may change its own"
        );
        // A person's variable is still refused, which is the whole point of
        // the marker not being a blanket pass.
        assert!(!editable(row, Some("0"), &[]));
    }

    #[test]
    fn zlib_cache_defaults_to_on_and_zero_turns_it_off() {
        let row = row_for("zlib_cache").expect("the row");
        assert_eq!(
            effective(row, None, None, &[]),
            Value {
                value: "1",
                source: Source::Default,
            }
        );
        assert_eq!(
            effective(row, None, Some("0"), &[]),
            Value {
                value: "0",
                source: Source::File,
            }
        );
        assert_eq!(
            effective(row, Some("0"), None, &[]),
            Value {
                value: "0",
                source: Source::Environment,
            }
        );
    }

    #[test]
    fn the_fg_pacing_rows_default_to_on_and_zero_turns_them_off() {
        for key in ["fg_pacing", "fg_output_cap"] {
            let row = row_for(key).expect("the row");
            assert_eq!(
                effective(row, None, None, &[]),
                Value {
                    value: "1",
                    source: Source::Default,
                },
                "{key}"
            );
            assert_eq!(
                effective(row, None, Some("0"), &[]),
                Value {
                    value: "0",
                    source: Source::File,
                },
                "{key}"
            );
            assert_eq!(
                effective(row, Some("0"), None, &[]),
                Value {
                    value: "0",
                    source: Source::Environment,
                },
                "{key}"
            );
        }
    }

    #[test]
    fn display_paced_defaults_to_off_and_one_turns_it_on() {
        let row = row_for("display_paced").expect("the row");
        assert_eq!(
            effective(row, None, None, &[]),
            Value {
                value: "0",
                source: Source::Default,
            }
        );
        assert_eq!(
            effective(row, None, Some("1"), &[]),
            Value {
                value: "1",
                source: Source::File,
            }
        );
    }

    #[test]
    fn v21c_pass_defaults_to_direct_and_zero_turns_it_off() {
        let row = row_for("v21c_pass").expect("the row");
        assert_eq!(
            effective(row, None, None, &[]),
            Value {
                value: "direct",
                source: Source::Default,
            }
        );
        assert_eq!(
            effective(row, None, Some("0"), &[]),
            Value {
                value: "0",
                source: Source::File,
            }
        );
        // `time` is not offered: the page cannot write it to the file.
        let mut values = BTreeMap::new();
        values.insert("v21c_pass", "time");
        assert_eq!(render(&values), "[porto]\n");
    }

    #[test]
    fn every_row_names_a_switch_file() {
        // The check the task file asks for: the page's table and the registry
        // agree. A row whose file does not exist, or a user-facing file with no
        // row, fails here.
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/fork/switches");
        for row in ROWS {
            // The page indexes `choices[porto_index(..).min(len - 1)]`, so a
            // row with no choices would underflow `len - 1` and panic the
            // panel.
            assert!(!row.choices.is_empty(), "{} has no choices", row.env);
            let path = format!("{dir}/{}.md", row.env);
            assert!(
                std::path::Path::new(&path).is_file(),
                "{} has no switch file at {path}",
                row.env
            );
        }
    }

    /// Every Porto switch in the tree has a registry file.
    ///
    /// The page's own check walks `ROWS`; this walks the **code**, which is
    /// the direction that catches a switch nobody registered. It reads the
    /// workspace's sources rather than a maintained list, so a new switch is
    /// covered the moment it lands. Upstream larp's own `LARP_*` are not ours
    /// and live in `docs/environment-variables.md`: ours are the ones named
    /// with a task id (`V`, `E` or `M` followed by two digits).
    #[test]
    fn every_porto_switch_in_the_tree_has_a_registry_file() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let dir = root.join("docs/fork/switches");
        // Our switches are named for a task: V/E/M plus two digits.
        let ours = |name: &str| {
            name.strip_prefix("LARP_")
                .and_then(|rest| {
                    let (kind, tail) = rest.split_at_checked(1)?;
                    let (digits, _) = tail.split_at_checked(2)?;
                    Some(
                        matches!(kind, "V" | "E" | "M")
                            && digits.chars().all(|c| c.is_ascii_digit()),
                    )
                })
                .unwrap_or(false)
        };
        let mut found: Vec<String> = Vec::new();
        let mut stack = vec![root.join("crates"), root.join("apps")];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if path.file_name().is_some_and(|n| n != "target") {
                        stack.push(path);
                    }
                    continue;
                }
                if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&path) else {
                    continue;
                };
                for word in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
                    // A prefix used to build a name (`"LARP_{}_PROBE"`) is not
                    // a switch on its own: the body must follow the task id.
                    if !ours(word) || word.ends_with('_') {
                        continue;
                    }
                    if !found.iter().any(|f| f == word) {
                        found.push(word.to_owned());
                    }
                }
            }
        }
        // The page's own switch is a real `LARP_` name and has its file too;
        // no exception is needed, which is the point -- an exclusion here
        // would be a hole a later switch could fall through.
        let unregistered: Vec<&String> = found
            .iter()
            .filter(|name| !dir.join(format!("{name}.md")).is_file())
            .collect();
        assert!(
            unregistered.is_empty(),
            "these Porto switches have no docs/fork/switches/<name>.md: {unregistered:?}"
        );
    }

    #[test]
    fn porto_section_lines_matches_only_lines_under_porto() {
        let text = "\u{FEFF}[picture]\nframe_rate = 60\n[porto]\nfg_pacing = 1\n; comment\n[untested]\nfg_pacing = 1\n[PORTO] ; inline comment\nanti_lag_2 = 1\n";
        let lines = porto_section_lines(text);
        assert!(!lines.contains(&0));
        assert!(!lines.contains(&1)); // [picture]
        assert!(!lines.contains(&2)); // frame_rate = 60
        assert!(!lines.contains(&3)); // [porto] header
        assert!(lines.contains(&4)); // fg_pacing = 1 in [porto]
        assert!(lines.contains(&5)); // comment in [porto]
        assert!(!lines.contains(&6)); // [untested] header
        assert!(!lines.contains(&7)); // fg_pacing = 1 in [untested]
        assert!(!lines.contains(&8)); // [PORTO] header with comment
        assert!(lines.contains(&9)); // anti_lag_2 = 1 in [PORTO]
        assert!(!lines.contains(&10)); // past EOF
    }
}
