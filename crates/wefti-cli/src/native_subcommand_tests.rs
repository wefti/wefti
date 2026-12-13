//! The hermetic child check must know each native subcommand. A subcommand
//! that it does not know runs as a configure with no checks of its own.

use std::collections::BTreeSet;

/// The names that `run_cmake` dispatches as native subcommands.
fn dispatched_names() -> BTreeSet<String> {
    let (_, body) = include_str!("lib.rs").split_once("fn run_cmake(").unwrap();
    let (dispatch, _) = body
        .split_once("rest.strip_prefix(&[BString::from(\"-E\")])")
        .unwrap();
    dispatch
        .split("b\"")
        .skip(1)
        .filter_map(|part| part.split_once('"').map(|(name, _)| name.to_owned()))
        .collect()
}

#[test]
fn the_hermetic_child_check_knows_each_native_subcommand() {
    let mut dispatched = dispatched_names();
    assert!(dispatched.contains("build") && dispatched.contains("ctest"));
    // `main` starts the language server for `wefti lsp`.
    assert!(include_str!("main.rs").contains("Some(OsStr::new(\"lsp\"))"));
    dispatched.insert("lsp".to_owned());
    let known: BTreeSet<String> = wefti_commands::NATIVE_SUBCOMMANDS
        .iter()
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect();
    assert_eq!(known, dispatched);
}
