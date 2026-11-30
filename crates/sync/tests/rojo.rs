//! Hangar's builds against `rojo build`: both read back with rbx_binary and compared as trees. Skips
//! when `rojo` is not on PATH.

mod common;

use std::path::PathBuf;

/// Fixtures written to be valid Rojo projects; the others use Hangar-only file names.
const ROJO_FIXTURES: &[&str] = &["place", "model"];

#[test]
fn fixtures_build_the_same_tree_as_rojo() {
    let Some(rojo) = common::rojo() else {
        eprintln!("rojo is not installed; skipping");
        return;
    };
    for name in ROJO_FIXTURES {
        let project = common::fixture(name).join("default.project.json");
        let diff = common::compare_with_rojo(&rojo, &project).unwrap();
        assert!(diff.is_empty(), "{name} differs from rojo build:\n{}", diff.join("\n"));
    }
}

/// Compares real projects listed in `HANGAR_SYNC_PROJECTS` (project files separated by the
/// platform's path separator). Run with `--ignored --nocapture`; prints a summary.
#[test]
#[ignore]
fn listed_projects_build_the_same_tree_as_rojo() {
    let Some(rojo) = common::rojo() else { return };
    let Some(list) = std::env::var_os("HANGAR_SYNC_PROJECTS") else { return };
    let projects: Vec<PathBuf> = std::env::split_paths(&list).collect();
    let mut failed = 0;
    for (i, project) in projects.iter().enumerate() {
        match common::compare_with_rojo(&rojo, project) {
            Ok(diff) if diff.is_empty() => println!("project {i}: same"),
            Ok(diff) => {
                failed += 1;
                println!("project {i}: {} differing lines", diff.len());
                for line in &diff {
                    println!("  {line}");
                }
            }
            Err(e) => {
                failed += 1;
                println!("project {i}: {e}");
            }
        }
    }
    assert_eq!(failed, 0, "{failed} of {} projects differ", projects.len());
}
