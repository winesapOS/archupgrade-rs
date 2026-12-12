use std::path::PathBuf;

use archupgrade::error::EXIT_USAGE_OR_SPEC;
use archupgrade::spec::loader::load_local_spec;

fn fixture_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/includes")
        .join(rel)
}

#[test]
fn deduplicates_diamond_includes_in_first_import_order() {
    let graph = load_local_spec(&fixture_path("diamond/main.yml")).expect("diamond graph should load");
    let ids: Vec<&str> = graph.specs.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec!["shared", "a", "b", "main"]);
}

#[test]
fn resolves_nested_relative_paths_without_mutating_cwd() {
    let cwd_before = std::env::current_dir().expect("cwd readable");
    let graph = load_local_spec(&fixture_path("nested/root.yml")).expect("nested graph should load");
    let cwd_after = std::env::current_dir().expect("cwd readable");

    assert_eq!(cwd_before, cwd_after);
    let ids: Vec<&str> = graph.specs.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec!["leaf", "child", "root"]);
}

#[test]
fn aborts_on_circular_includes_with_cycle_trace() {
    let err = load_local_spec(&fixture_path("cycle/cycle_a.yml")).expect_err("cycle must fail");
    assert_eq!(err.exit_code(), EXIT_USAGE_OR_SPEC);
    let msg = err.to_string();
    assert!(msg.contains("circular include detected"), "unexpected error: {msg}");
    assert!(msg.contains("cycle_a.yml"), "missing cycle_a.yml in trace: {msg}");
    assert!(msg.contains("cycle_b.yml"), "missing cycle_b.yml in trace: {msg}");
}

#[test]
fn reports_missing_spec_file_as_io_error() {
    let err = load_local_spec(&fixture_path("does_not_exist.yml")).expect_err("missing file must fail");
    assert!(err.to_string().contains("does_not_exist.yml"));
}
