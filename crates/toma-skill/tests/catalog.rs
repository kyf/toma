use std::fs;
use tempfile::{TempDir, tempdir};
use toma_core::Error;
use toma_skill::SkillCatalog;

fn fixture(name: &str, body: &str) -> TempDir {
    let root = tempdir().unwrap();
    let dir = root.path().join("report");
    fs::create_dir_all(dir.join("references/guides")).unwrap();
    fs::write(
        dir.join("SKILL.md"),
        format!("---\r\nname: {name}\r\ndescription: Reports\r\n---\r\n{body}"),
    )
    .unwrap();
    root
}
#[test]
fn catalog_loads_only_explicitly_selected_skills() {
    let root = fixture("report", "body");
    let path = root.path().join("report/references/guides/example");
    fs::write(&path, "example").unwrap();
    let catalog = SkillCatalog::discover(root.path()).unwrap();
    assert_eq!(
        catalog.descriptions().collect::<Vec<_>>(),
        [("report", "Reports")]
    );
    assert_eq!(catalog.load("report").unwrap().activate(), "body");
    assert_eq!(
        catalog
            .read_resource("report", "references/guides/example")
            .unwrap(),
        b"example"
    );
    assert!(matches!(catalog.load("other"), Err(Error::Unknown(_))));
    fs::write(
        root.path().join("report/SKILL.md"),
        "---\nname: report\ndescription: changed\n---\nupdated",
    )
    .unwrap();
    assert!(catalog.load("report").is_err());
}
#[test]
fn checks_body_only_on_activation() {
    let root = fixture("report", "");
    let catalog = SkillCatalog::discover(root.path()).unwrap();
    assert_eq!(catalog.descriptions().count(), 1);
    assert!(catalog.load("report").is_err());
}
#[test]
fn bad_names_and_unbounded_headers_fail() {
    let root = fixture("other", "body");
    assert!(SkillCatalog::discover(root.path()).is_err());
    fs::write(
        root.path().join("report/SKILL.md"),
        format!(
            "---\nname: report\ndescription: ok\n#{}\n---\nbody",
            "x".repeat(16384)
        ),
    )
    .unwrap();
    assert!(SkillCatalog::discover(root.path()).is_err());
}

#[test]
fn resource_access_rejects_traversal_scripts_and_oversized_files() {
    let root = fixture("report", "body");
    let catalog = SkillCatalog::discover(root.path()).unwrap();
    fs::write(
        root.path().join("report/references/large"),
        vec![0; 1024 * 1024 + 1],
    )
    .unwrap();
    for path in [
        "../outside",
        "/etc/passwd",
        "references/../SKILL.md",
        "references/./x",
        "references//x",
        "references/large",
        "scripts/run.sh",
        "assets/C:/x",
        "assets/..\\file",
        "SKILL.md",
    ] {
        assert_eq!(catalog.read_resource("report", path), Err(Error::Denied));
    }
}
#[cfg(unix)]
#[test]
fn denies_linked_files_and_directories() {
    use std::os::unix::fs::symlink;
    let root = fixture("report", "body");
    let dir = root.path().join("report");
    let outside = tempdir().unwrap();
    fs::write(outside.path().join("file"), "secret").unwrap();
    symlink(outside.path(), dir.join("references/linked")).unwrap();
    symlink(outside.path().join("file"), dir.join("references/file")).unwrap();
    let catalog = SkillCatalog::discover(root.path()).unwrap();
    assert_eq!(
        catalog.read_resource("report", "references/linked/file"),
        Err(Error::Denied)
    );
    assert_eq!(
        catalog.read_resource("report", "references/file"),
        Err(Error::Denied)
    );
    symlink(outside.path(), root.path().join("linked-skill")).unwrap();
    assert!(matches!(
        SkillCatalog::discover(root.path()),
        Err(Error::Denied)
    ));
}

#[test]
fn host_script_bytes_are_separate_from_model_resources() {
    let root = fixture("report", "body");
    let dir = root.path().join("report/scripts");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("demo.wat"), "guest").unwrap();
    let catalog = SkillCatalog::discover(root.path()).unwrap();
    assert_eq!(
        catalog.script_bytes("report", "scripts/demo.wat").unwrap(),
        b"guest"
    );
    assert_eq!(
        catalog.read_resource("report", "scripts/demo.wat"),
        Err(Error::Denied)
    );
    for relative in [
        "references/demo.wat",
        "assets/demo.wat",
        "scripts/../SKILL.md",
        "/scripts/demo.wat",
        "scripts//demo.wat",
        "scripts/demo.wat/..",
    ] {
        assert_eq!(catalog.script_bytes("report", relative), Err(Error::Denied));
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.join("demo.wat"), dir.join("indirect")).unwrap();
        assert_eq!(
            catalog.script_bytes("report", "scripts/indirect"),
            Err(Error::Denied)
        );
    }
}
