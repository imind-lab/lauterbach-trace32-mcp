// SPDX-License-Identifier: Apache-2.0

//! Skill directory discovery, script containment, and manifest rendering.
//!
//! Every test builds real directories under a self-cleaning temporary root;
//! no debugger connection is involved.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lauterbach_trace32_mcp::error::Error;
#[cfg(unix)]
use lauterbach_trace32_mcp::skills::Skill;
use lauterbach_trace32_mcp::skills::{
    SCRIPT_EXTENSION, SCRIPTS_DIR, SKILL_FILE, SkillCatalog, t32_path_text, valid_name,
};

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

/// Self-cleaning temporary directory; the project deliberately avoids adding a
/// temp-file dependency for tests.
struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let unique = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "lauterbach-trace32-mcp-{label}-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Create `<root>/<name>/SKILL.md` plus one `.cmm` script per entry under
/// `<root>/<name>/scripts/`.
fn make_skill(root: &Path, name: &str, scripts: &[&str]) -> PathBuf {
    let dir = root.join(name);
    fs::create_dir_all(dir.join(SCRIPTS_DIR)).expect("create skill directory");
    fs::write(dir.join(SKILL_FILE), format!("# {name}\n")).expect("write SKILL.md");
    for script in scripts {
        fs::write(
            dir.join(SCRIPTS_DIR)
                .join(format!("{script}.{SCRIPT_EXTENSION}")),
            "PRINT \"ok\"\n",
        )
        .expect("write script");
    }
    dir
}

#[test]
fn valid_name_is_ascii_alnum_underscore_dash_only() {
    for ok in ["a", "A-1_2", "0"] {
        assert!(valid_name(ok), "{ok}");
    }
    for bad in ["", "../x", "a/b", "a.b", "a b", "a\\b", "/abs", "é"] {
        assert!(!valid_name(bad), "{bad}");
    }
}

#[test]
fn t32_path_text_strips_windows_extended_length_prefixes() {
    assert_eq!(
        t32_path_text(r"\\?\C:\skills\demo\scripts\echo.cmm"),
        r"C:\skills\demo\scripts\echo.cmm"
    );
    assert_eq!(
        t32_path_text(r"\\?\UNC\server\share\demo\echo.cmm"),
        r"\\server\share\demo\echo.cmm"
    );
}

#[test]
fn t32_path_text_leaves_ordinary_paths_unchanged() {
    for path in [
        r"/home/user/skills/demo/echo.cmm",
        r"C:\skills\demo\echo.cmm",
        r"\\server\share\demo\echo.cmm",
    ] {
        assert_eq!(t32_path_text(path), path);
    }
}

#[test]
fn discovery_keeps_the_first_valid_definition_and_sorts_by_name() {
    let dir = TempDir::new("skills-order");
    let root_a = dir.path().join("root-a");
    let root_b = dir.path().join("root-b");
    make_skill(&root_a, "beta", &[]);
    make_skill(&root_b, "beta", &["ignored"]);
    make_skill(&root_b, "alpha", &["two", "one"]);

    let catalog = SkillCatalog::new(vec![root_a, root_b]);
    let skills = catalog.skills();
    let names: Vec<&str> = skills.iter().map(|skill| skill.name.as_str()).collect();
    assert_eq!(names, vec!["alpha", "beta"]);
    assert_eq!(
        skills[0].scripts,
        vec!["one", "two"],
        "scripts are sorted by name"
    );
    assert_eq!(
        skills[1].scripts,
        Vec::<String>::new(),
        "the first valid definition of a name wins"
    );

    assert_eq!(
        catalog.find("beta").expect("beta").scripts,
        Vec::<String>::new()
    );
    assert!(catalog.find("gamma").is_none());
}

#[test]
fn the_first_root_without_a_skill_file_falls_through_to_the_next() {
    let dir = TempDir::new("skills-fallthrough");
    let root_a = dir.path().join("root-a");
    fs::create_dir_all(root_a.join("alpha")).expect("create bare directory");
    let root_b = dir.path().join("root-b");
    make_skill(&root_b, "alpha", &["ok"]);

    let catalog = SkillCatalog::new(vec![root_a, root_b]);
    let skills = catalog.skills();
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].name, "alpha");
    assert_eq!(skills[0].scripts, vec!["ok"]);
}

#[test]
fn discovery_requires_a_valid_directory_name_and_a_regular_skill_file() {
    let dir = TempDir::new("skills-filter");
    let root = dir.path().join("root");
    make_skill(&root, "good", &[]);
    fs::create_dir_all(root.join("no_skill_file")).expect("create bare directory");
    fs::write(root.join("plain_file"), "not a directory").expect("write plain file");
    let dotted = root.join("bad.name");
    fs::create_dir_all(&dotted).expect("create dotted directory");
    fs::write(dotted.join(SKILL_FILE), "ignored").expect("write SKILL.md");
    let directory_named_like_the_file = root.join("directory_named_skill");
    fs::create_dir_all(directory_named_like_the_file.join(SKILL_FILE))
        .expect("create a directory named SKILL.md");

    let catalog = SkillCatalog::new(vec![root, dir.path().join("missing-root")]);
    let skills = catalog.skills();
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].name, "good");
}

#[test]
fn scripts_are_regular_cmm_files_with_valid_utf8_names() {
    let dir = TempDir::new("skills-scripts");
    let root = dir.path().join("root");
    let skill_dir = make_skill(&root, "demo", &["one"]);
    let scripts = skill_dir.join(SCRIPTS_DIR);
    fs::write(scripts.join("Two.CMM"), "PRINT \"upper\"\n").expect("write upper-case extension");
    fs::write(scripts.join("readme.txt"), "not a script").expect("write non-cmm file");
    fs::write(scripts.join("bad.name.cmm"), "PRINT \"dot\"\n").expect("write invalid stem");
    fs::write(scripts.join(".cmm"), "PRINT \"empty\"\n").expect("write empty stem");
    fs::create_dir_all(scripts.join("nested.cmm")).expect("create directory with cmm name");

    let catalog = SkillCatalog::new(vec![root]);
    let skill = catalog.find("demo").expect("demo");
    assert_eq!(skill.scripts, vec!["Two", "one"]);
}

#[cfg(unix)]
#[test]
fn symlinked_skills_and_scripts_pointing_outside_the_root_are_ignored() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new("skills-escape");
    let root = dir.path().join("root");
    fs::create_dir_all(&root).expect("create root");
    let outside = dir.path().join("outside");
    make_skill(&outside, "evil", &["run"]);
    symlink(outside.join("evil"), root.join("evil")).expect("link skill directory");

    let demo = make_skill(&root, "demo", &[]);
    let outside_script = dir.path().join("outside.cmm");
    fs::write(&outside_script, "PRINT \"outside\"\n").expect("write outside script");
    symlink(&outside_script, demo.join(SCRIPTS_DIR).join("escape.cmm")).expect("link script");

    let catalog = SkillCatalog::new(vec![root]);
    let skills = catalog.skills();
    let names: Vec<&str> = skills.iter().map(|skill| skill.name.as_str()).collect();
    assert_eq!(names, vec!["demo"]);
    assert!(
        skills[0].scripts.is_empty(),
        "an escaping script symlink must not be listed"
    );
}

#[test]
fn script_path_resolves_listed_scripts_and_freezes_its_three_errors() {
    let dir = TempDir::new("skills-path");
    let root = dir.path().join("root");
    make_skill(&root, "demo", &["one", "two"]);
    make_skill(&root, "empty", &[]);
    let upper_dir = make_skill(&root, "upper", &[]);
    fs::write(
        upper_dir.join(SCRIPTS_DIR).join("LOUD.CMM"),
        "PRINT \"loud\"\n",
    )
    .expect("write upper-case script");

    let catalog = SkillCatalog::new(vec![root]);
    let demo = catalog.find("demo").expect("demo");
    let empty = catalog.find("empty").expect("empty");

    let path = catalog
        .script_path(&demo, "one")
        .expect("a listed script resolves");
    assert!(path.is_file());
    assert_eq!(
        path.file_name().and_then(|name| name.to_str()),
        Some("one.cmm")
    );

    let upper = catalog.find("upper").expect("upper");
    let path = catalog
        .script_path(&upper, "LOUD")
        .expect("the extension check is ASCII case-insensitive");
    assert_eq!(
        path.file_name().and_then(|name| name.to_str()),
        Some("LOUD.CMM")
    );

    match catalog.script_path(&demo, "../x") {
        Err(Error::InvalidArgument(message)) => assert_eq!(
            message,
            "script name must contain only letters, digits, '_' and '-': \"../x\""
        ),
        other => panic!("expected an InvalidArgument, got {other:?}"),
    }
    match catalog.script_path(&demo, "missing") {
        Err(Error::InvalidArgument(message)) => assert_eq!(
            message,
            "skill 'demo' has no script 'missing' (available: one, two)"
        ),
        other => panic!("expected an InvalidArgument, got {other:?}"),
    }
    match catalog.script_path(&empty, "missing") {
        Err(Error::InvalidArgument(message)) => assert_eq!(
            message,
            "skill 'empty' has no script 'missing' (available: none)"
        ),
        other => panic!("expected an InvalidArgument, got {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn script_path_rejects_a_script_that_resolves_outside_the_skill() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new("skills-path-escape");
    let root = dir.path().join("root");
    let skill_dir = make_skill(&root, "demo", &["escape"]);
    let catalog = SkillCatalog::new(vec![root]);
    let skill = catalog.find("demo").expect("demo");

    let script = skill_dir.join(SCRIPTS_DIR).join("escape.cmm");
    let outside = dir.path().join("outside.cmm");
    fs::write(&outside, "PRINT \"outside\"\n").expect("write outside script");
    fs::remove_file(&script).expect("remove script");
    symlink(&outside, &script).expect("link script");

    let unsupported = |result: Result<PathBuf, Error>| match result {
        Err(Error::InvalidArgument(message)) => {
            assert_eq!(
                message,
                "skill script path contains an unsupported character"
            );
        }
        other => panic!("expected an InvalidArgument, got {other:?}"),
    };

    // A script that escaped after discovery is rejected, and so is one that
    // disappeared entirely (canonicalization failure).
    unsupported(catalog.script_path(&skill, "escape"));
    fs::remove_file(&script).expect("remove the symlink");
    unsupported(catalog.script_path(&skill, "escape"));
}

#[cfg(unix)]
#[test]
fn skill_md_never_reads_through_a_symlink_outside_the_skill() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new("skills-md-symlink");
    let root = dir.path().join("root");
    let secret = dir.path().join("secret.md");
    fs::write(&secret, "outside secret\n").expect("write secret");

    // A SKILL.md that is a symlink outside the root must count as absent.
    let escaped = root.join("escaped");
    fs::create_dir_all(&escaped).expect("create escaped skill dir");
    symlink(&secret, escaped.join(SKILL_FILE)).expect("link SKILL.md outside");

    let plain = make_skill(&root, "plain", &[]);
    let catalog = SkillCatalog::new(vec![root]);
    let skills = catalog.skills();
    let names: Vec<&str> = skills.iter().map(|skill| skill.name.as_str()).collect();
    assert_eq!(names, vec!["plain"]);
    assert!(catalog.find("escaped").is_none());

    // Even a fabricated Skill cannot read through a SKILL.md that was
    // replaced by an escaping symlink after discovery.
    fs::remove_file(plain.join(SKILL_FILE)).expect("remove SKILL.md");
    symlink(&secret, plain.join(SKILL_FILE)).expect("replace SKILL.md with a symlink");
    let crafted = Skill {
        name: "plain".to_owned(),
        dir: plain.canonicalize().expect("canonicalize skill dir"),
        scripts: Vec::new(),
    };
    let error = catalog
        .skill_md(&crafted)
        .expect_err("a SKILL.md resolving outside must not be served");
    assert!(!error.is_empty());
    assert!(!error.contains("outside secret"), "{error}");
}

#[test]
fn skill_md_returns_lossy_text_and_reports_unreadable_files() {
    let dir = TempDir::new("skills-md");
    let root = dir.path().join("root");
    let skill_dir = make_skill(&root, "demo", &[]);
    fs::write(skill_dir.join(SKILL_FILE), b"# demo \xff\n").expect("write lossy SKILL.md");

    let catalog = SkillCatalog::new(vec![root]);
    let skill = catalog.find("demo").expect("demo");
    assert_eq!(catalog.skill_md(&skill).unwrap(), "# demo \u{FFFD}\n");

    fs::remove_file(skill_dir.join(SKILL_FILE)).expect("remove SKILL.md");
    let error = catalog
        .skill_md(&skill)
        .expect_err("a missing SKILL.md is an error");
    assert!(error.contains("SKILL.md"), "{error}");
}

#[test]
fn manifest_renders_the_frozen_text() {
    let dir = TempDir::new("skills-manifest");
    let missing = SkillCatalog::new(vec![dir.path().join("missing")]);
    assert_eq!(
        missing.manifest(),
        "# TRACE32 skills\n\nNo skills were discovered in the configured directories.\n"
    );

    let root = dir.path().join("root");
    make_skill(&root, "beta", &[]);
    make_skill(&root, "alpha", &["one", "two"]);
    let catalog = SkillCatalog::new(vec![root]);
    assert_eq!(
        catalog.manifest(),
        "# TRACE32 skills\n\n- alpha: scripts: one, two\n- beta: scripts: none\n"
    );
}
