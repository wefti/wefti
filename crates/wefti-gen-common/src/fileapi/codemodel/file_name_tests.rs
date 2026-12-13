//! Reply file names, as CMake 4.5.1 writes them.

use super::super::reply_file_name;
use super::{directory_file_name, file_prefix};

/// The directory reply that CMake 4.5.1 writes for a directory with the
/// build and source path `path`.
fn directory_reply(path: &str) -> String {
    format!(
        "{{\n\t\"backtraceGraph\" : \n\t{{\n\t\t\"commands\" : [],\n\t\t\"files\" : [],\n\t\t\"nodes\" : []\n\t}},\n\t\"codemodelVersion\" : \n\t{{\n\t\t\"major\" : 2,\n\t\t\"minor\" : 12\n\t}},\n\t\"installers\" : [],\n\t\"paths\" : \n\t{{\n\t\t\"build\" : \"{path}\",\n\t\t\"source\" : \"{path}\"\n\t}}\n}}\n"
    )
}

#[test]
fn prefix_keeps_punctuation_and_omits_empty_parts() {
    assert_eq!(
        file_prefix("target", b"weird+name.x-y_z", b"Rel:With#Odd@x+y"),
        "target-weird+name.x-y_z-Rel:With#Odd@x+y"
    );
    assert_eq!(file_prefix("directory", b".", b""), "directory-.");
    assert_eq!(file_prefix("directory", b"", b"Debug"), "directory-Debug");
    assert_eq!(file_prefix("directory", b"", b""), "directory");
}

#[test]
fn reply_name_hashes_the_content_with_sha3() {
    // The name that the CMake 4.5.1 oracle gave this reply.
    assert_eq!(
        reply_file_name("directory-.-Debug", directory_reply(".").as_bytes()),
        "directory-.-Debug-c0864588125d49672f2a.json"
    );
}

#[test]
fn long_reply_name_replaces_its_tail_with_a_hash_of_the_tail() {
    // The names that the CMake 4.5.1 oracle gave the two configurations of
    // one directory. The content is the same, but the removed tail holds the
    // configuration name, so the names differ.
    let path = format!("{}/x", "d".repeat(120));
    let content = directory_reply(&path);
    let kept = format!("directory-{}", "d".repeat(104));
    for (config, hash) in [
        ("Debug", "f517ab1f5532b199ab9d"),
        ("Rel:With#Odd@x+y", "e06f1cefb3daa306e3ba"),
    ] {
        let prefix = file_prefix(
            "directory",
            &directory_file_name(path.as_bytes(), b""),
            config.as_bytes(),
        );
        let name = reply_file_name(&prefix, content.as_bytes());
        assert_eq!(name, format!("{kept}-{hash}.json"));
        assert_eq!(name.len(), 140);
    }

    // A multibyte character at the cut is not cut in two.
    let prefix = format!("directory-{}é-Debug", "d".repeat(103));
    let name = reply_file_name(&prefix, b"{}");
    assert!(name.starts_with(&format!("directory-{}-", "d".repeat(103))));
    assert_eq!(name.len(), 139);
}

#[test]
fn directory_name_prefers_the_build_path_then_the_source_path() {
    assert_eq!(
        directory_file_name(b"q*?<>|\"/x/y.z", b"s"),
        "q*?<>|\".x.y.z"
    );
    assert_eq!(directory_file_name(b"/elsewhere/out", b"s/t"), "s.t");
    assert_eq!(directory_file_name(b"C:/elsewhere/out", b"s/t"), "s.t");
    assert_eq!(directory_file_name(b"/elsewhere/out", b"/other"), "");
    assert_eq!(directory_file_name(b"C:/elsewhere/out", b"D:/other"), "");
    assert_eq!(directory_file_name(b".", b"."), ".");
}
