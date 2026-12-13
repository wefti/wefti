//! The built-in help strings of command-line and preset cache entries.
//!
//! CMake 4.5.1 gives a `-D` or preset `cacheVariables` entry a built-in help
//! string when it knows the entry name. `tools/gen/gen_cache_help.py` learns
//! the table from the oracle.

#[path = "generated_cache_help.rs"]
mod generated_cache_help;

use generated_cache_help::{EXACT_HELP, PATTERN_HELP, SLOTS};
use wefti_base::ByteSlice;

/// The help string of an entry name that CMake does not know.
const NO_HELP: &str = "No help, variable specified on the command line.";

/// The text that one `<placeholder>` of a help pattern can match.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    /// An ASCII letter, then ASCII letters, digits, and underscores.
    Ident,
    /// An ASCII letter, then ASCII letters, digits, underscores, and hyphens.
    Name,
    /// From `min` to `max` ASCII digits.
    Digits {
        /// The smallest number of digits.
        min: usize,
        /// The largest number of digits.
        max: usize,
    },
}

impl Slot {
    fn accepts(self, text: &[u8]) -> bool {
        match self {
            Self::Ident | Self::Name => {
                text.first().is_some_and(u8::is_ascii_alphabetic)
                    && text.iter().all(|&byte| {
                        byte.is_ascii_alphanumeric()
                            || byte == b'_'
                            || (self == Self::Name && byte == b'-')
                    })
            }
            Self::Digits { min, max } => {
                (min..=max).contains(&text.len()) && text.iter().all(u8::is_ascii_digit)
            }
        }
    }
}

/// Return the help string that CMake 4.5.1 gives a `-D` or preset entry `name`.
///
/// An exact name has priority. Then the first pattern that matches gives the
/// help string.
pub(crate) fn builtin_help(name: &[u8]) -> &'static str {
    if let Ok(index) = EXACT_HELP.binary_search_by(|(entry, _)| entry.as_bytes().cmp(name))
        && let Some((_, help)) = EXACT_HELP.get(index)
    {
        return help;
    }
    PATTERN_HELP
        .iter()
        .find(|(pattern, _)| matches(pattern, name))
        .map_or(NO_HELP, |(_, help)| help)
}

/// Split `text` at its first `<`.
fn split_slot(text: &str) -> (&str, Option<&str>) {
    text.split_once('<')
        .map_or((text, None), |(literal, rest)| (literal, Some(rest)))
}

/// Tell if `name` matches `pattern`.
///
/// A placeholder ends at the first place where the literal text after it
/// starts. CMake does not try a longer placeholder value, so
/// `CMAKE_C_COMPILER_COMPILER` does not match `CMAKE_<LANG>_COMPILER`.
fn matches(pattern: &str, name: &[u8]) -> bool {
    let (mut literal, mut slot_rest) = split_slot(pattern);
    let mut rest = name;
    loop {
        let Some(after) = rest.strip_prefix(literal.as_bytes()) else {
            return false;
        };
        rest = after;
        let Some(slot_text) = slot_rest else {
            return rest.is_empty();
        };
        let Some((slot, after_slot)) = slot_text.split_once('>') else {
            return false;
        };
        let (next, next_rest) = split_slot(after_slot);
        let end = if next.is_empty() {
            if next_rest.is_some() {
                return false;
            }
            rest.len()
        } else {
            match rest.find(next) {
                Some(end) => end,
                None => return false,
            }
        };
        let Some((value, after_value)) = rest.split_at_checked(end) else {
            return false;
        };
        let class = SLOTS.iter().find(|(key, _)| {
            key.strip_prefix('<').and_then(|key| key.strip_suffix('>')) == Some(slot)
        });
        if !class.is_some_and(|(_, class)| class.accepts(value)) {
            return false;
        }
        rest = after_value;
        literal = next;
        slot_rest = next_rest;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn help_of(pattern: &str) -> &'static str {
        PATTERN_HELP
            .iter()
            .find(|(entry, _)| *entry == pattern)
            .map(|(_, help)| *help)
            .unwrap_or_else(|| panic!("no pattern {pattern}"))
    }

    #[test]
    fn exact_names_have_their_own_help() {
        assert_eq!(
            builtin_help(b"CMAKE_BUILD_TYPE"),
            "Build type for single-configuration generators (Makefile Generators, Ninja, etc.). Typical values: Debug, Release, RelWithDebInfo, MinSizeRel; custom build types may also be defined."
        );
        assert!(builtin_help(b"CMAKE_INSTALL_PREFIX").starts_with("Install directory prepended"));
        assert!(builtin_help(b"BUILD_TESTING").starts_with("Control whether the CTest module"));
        assert_eq!(builtin_help(b"FOO"), NO_HELP);
        assert_eq!(builtin_help(b"Foo_DIR"), NO_HELP);
        assert_eq!(builtin_help(b"cmake_build_type"), NO_HELP);
    }

    #[test]
    fn patterns_match_like_the_oracle() {
        let compiler = help_of("CMAKE_<LANG>_COMPILER");
        assert_eq!(builtin_help(b"CMAKE_Zz9_COMPILER"), compiler);
        assert_eq!(builtin_help(b"CMAKE_a_b_COMPILER"), compiler);
        assert_eq!(builtin_help(b"CMAKE_a__COMPILER"), compiler);
        // A placeholder starts with a letter and has no other characters.
        for name in [
            "CMAKE__COMPILER",
            "CMAKE_9a_COMPILER",
            "CMAKE_a-b_COMPILER",
            "CMAKE_X.Y_COMPILER",
        ] {
            assert_eq!(builtin_help(name.as_bytes()), NO_HELP, "{name}");
        }
        // A placeholder ends where the next literal text first occurs.
        assert_eq!(builtin_help(b"CMAKE_Qz_COMPILER_COMPILER"), NO_HELP);
        assert_eq!(builtin_help(b"A_ROOTB_ROOT"), NO_HELP);
        assert_eq!(builtin_help(b"foo_ROOT"), help_of("<PackageName>_ROOT"));
        assert_eq!(
            builtin_help(b"CMAKE_Qz_FLAGS_A_FLAGS_B"),
            help_of("CMAKE_<LANG>_FLAGS_<CONFIG>")
        );
        // Digit placeholders.
        let policy = help_of("CMAKE_POLICY_DEFAULT_CMP<NNNN>");
        assert_eq!(builtin_help(b"CMAKE_POLICY_DEFAULT_CMP0042"), policy);
        assert_eq!(builtin_help(b"CMAKE_POLICY_DEFAULT_CMP12345"), NO_HELP);
        assert_eq!(builtin_help(b"CMAKE_POLICY_DEFAULT_CMPabcd"), NO_HELP);
        assert_eq!(builtin_help(b"CMAKE_MATCH_7"), help_of("CMAKE_MATCH_<n>"));
        assert_eq!(builtin_help(b"CMAKE_MATCH_10"), NO_HELP);
        // A hyphen is valid only in some placeholders.
        assert_eq!(
            builtin_help(b"my-proj_VERSION"),
            help_of("<PROJECT-NAME>_VERSION")
        );
    }

    #[test]
    fn the_first_matching_pattern_wins() {
        assert_eq!(
            builtin_help(b"CMAKE_C_FLAGS_INIT"),
            help_of("CMAKE_<LANG>_FLAGS_INIT")
        );
        assert_eq!(
            builtin_help(b"CMAKE_C_FLAGS_Qz_INIT"),
            help_of("CMAKE_<LANG>_FLAGS_<CONFIG>_INIT")
        );
        assert_eq!(
            builtin_help(b"CMAKE_Q_LINK_FLAGS_POSTFIX"),
            help_of("CMAKE_<CONFIG>_POSTFIX")
        );
    }

    #[test]
    fn the_generated_tables_are_consistent() {
        assert!(EXACT_HELP.windows(2).all(|pair| pair[0].0 < pair[1].0));
        for (pattern, _) in PATTERN_HELP {
            let mut rest = *pattern;
            while let Some((_, after)) = rest.split_once('<') {
                let (slot, after) = after.split_once('>').expect("closed placeholder");
                let key = format!("<{slot}>");
                assert!(SLOTS.iter().any(|(entry, _)| *entry == key), "{pattern}");
                rest = after;
            }
        }
    }
}
