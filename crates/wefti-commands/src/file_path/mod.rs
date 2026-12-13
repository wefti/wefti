//! The `file()` and `cmake_path()` commands.

#![forbid(unsafe_code)]

use wefti_base::{BString, ByteSlice};
use wefti_eval::{CmdError, CmdFlags, Cx, Flow, Registry};

#[cfg(feature = "archive")]
mod archive;
mod configure;
mod copy;
mod download;
mod elf_rpath;
mod file;
mod generate;
mod glob;
mod install_cmd;
mod lock;
mod macho;
mod macho_rpath;
mod mutation;
mod path_cmd;
mod path_hash;
mod reading;
mod runtime_dependencies;
mod strings;
mod upload;

pub(crate) use mutation::permission;

#[cfg(test)]
mod tests;

pub(crate) fn register(registry: &mut Registry) {
    let flags = CmdFlags { scriptable: true };
    registry.add("file", file::run, flags);
    registry.add("cmake_path", path_cmd::run, flags);
}

type Result<T = Flow> = core::result::Result<T, CmdError>;

fn error(message: impl Into<BString>) -> CmdError {
    CmdError::Status(message.into())
}

fn warning(cx: &mut Cx<'_>, message: impl Into<BString>) {
    crate::author_warning(cx, message);
}

fn arg<'a>(args: &mut impl Iterator<Item = &'a [u8]>, option: &[u8]) -> Result<&'a [u8]> {
    args.next().ok_or_else(|| {
        error(format!(
            "{} requires a value",
            String::from_utf8_lossy(option)
        ))
    })
}

fn unknown(subcommand: &[u8]) -> CmdError {
    error([b"does not recognize sub-command ", subcommand].concat())
}

fn set(cx: &mut Cx<'_>, name: &[u8], value: impl Into<BString>) -> Result {
    let value = value.into();
    if value.len() > cx.limits().max_value_bytes {
        return Err(error("output exceeds the variable size limit"));
    }
    cx.set_var(name, value);
    Ok(Flow::Normal)
}

fn status(cx: &Cx<'_>, message: &[u8]) {
    if cx.log_level() >= wefti_eval::LogLevel::Status {
        cx.host().write_out(
            wefti_host::Stream::Stdout,
            &[b"-- ".as_slice(), message, b"\n"].concat(),
        );
    }
}

/// Return the curl options that limit a transfer and its redirects to safe
/// protocols for `url`.
///
/// Only `http`, `https`, `ftp`, `ftps`, and `file` URLs can use a protocol.
/// CMake 4.5.1 lets a network URL, or a URL without a scheme, redirect to
/// each of `http`, `https`, `ftp`, and `ftps`. For example, an `https` URL can
/// redirect to `http`. A `file` URL stays on `file`. A different scheme,
/// which includes the curl keywords `all` and `default`, disables each
/// protocol, so curl stops with code 1. No network URL can redirect to `file`.
///
/// When `hermetic` is `true`, the hermetic checks examined only `url`. Then a
/// network transfer keeps its scheme, and an `http` URL can go only to `https`.
fn curl_protocol_flags(url: &[u8], hermetic: bool) -> Vec<BString> {
    // Without `://`, curl reads `host:port/path` as an address and guesses the protocol.
    let scheme = url
        .find(b"://")
        .and_then(|end| url.get(..end))
        .filter(|scheme| {
            !scheme.is_empty()
                && scheme
                    .iter()
                    .all(|&byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
        })
        .map(<[u8]>::to_ascii_lowercase);
    let protocols = match (scheme.as_deref(), hermetic) {
        (None | Some(b"http" | b"https" | b"ftp" | b"ftps"), false) => "=http,https,ftp,ftps",
        (None | Some(b"http"), true) => "=http,https",
        (Some(b"https"), true) => "=https",
        (Some(b"ftp"), true) => "=ftp",
        (Some(b"ftps"), true) => "=ftps",
        (Some(b"file"), _) => "=file",
        (Some(_), _) => "-all",
    };
    vec![
        "--proto".into(),
        protocols.into(),
        "--proto-redir".into(),
        protocols.into(),
    ]
}

fn curl_compat_file_url(url: &[u8]) -> BString {
    if !url.starts_with(b"file://") {
        return url.into();
    }
    let mut encoded = BString::default();
    for &byte in url {
        if byte == b' ' {
            encoded.extend_from_slice(b"%20");
        } else {
            encoded.push(byte);
        }
    }
    encoded
}

#[cfg(test)]
mod protocol_tests {
    fn flags(url: &str, hermetic: bool) -> Vec<String> {
        super::curl_protocol_flags(url.as_bytes(), hermetic)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn network_transfers_redirect_across_network_protocols() {
        const NETWORK: [&str; 4] = [
            "--proto",
            "=http,https,ftp,ftps",
            "--proto-redir",
            "=http,https,ftp,ftps",
        ];
        for url in [
            "HTTP://example.invalid/a",
            "https://example.invalid/a",
            "FTP://example.invalid/a",
            "ftps://example.invalid/a",
            "example.invalid/a",
            "example.invalid:8080/a",
            "example.invalid/a?next=file:///etc/passwd",
        ] {
            assert_eq!(flags(url, false), NETWORK, "{url}");
        }
    }

    #[test]
    fn hermetic_transfers_keep_the_protocol_of_the_url() {
        for (url, protocols) in [
            ("HTTP://example.invalid/a", "=http,https"),
            ("example.invalid/a", "=http,https"),
            ("example.invalid:8080/a", "=http,https"),
            ("https://example.invalid/a", "=https"),
            ("FTP://example.invalid/a", "=ftp"),
            ("ftps://example.invalid/a", "=ftps"),
        ] {
            assert_eq!(
                flags(url, true),
                ["--proto", protocols, "--proto-redir", protocols],
                "{url}"
            );
        }
    }

    #[test]
    fn file_transfers_stay_on_file() {
        for hermetic in [false, true] {
            assert_eq!(
                flags("file:///tmp/a", hermetic),
                ["--proto", "=file", "--proto-redir", "=file"]
            );
        }
    }

    #[test]
    fn curl_transfers_reject_other_schemes_and_protocol_keywords() {
        for url in [
            "all://example.invalid/a",
            "ALL://example.invalid/a",
            "default://example.invalid/a",
            "gopher://127.0.0.1:6379/_FLUSHALL",
            "smb://example.invalid/share/a",
            "dict://example.invalid:11211/stat",
            "tftp://example.invalid/a",
            "ldap://example.invalid/a",
            "scp://example.invalid/a",
        ] {
            for hermetic in [false, true] {
                assert_eq!(
                    flags(url, hermetic),
                    ["--proto", "-all", "--proto-redir", "-all"],
                    "{url}"
                );
            }
        }
    }
}
