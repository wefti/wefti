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

/// Return the curl options that limit a transfer and its redirects to the
/// protocol of `url`.
///
/// Only `http`, `https`, `ftp`, `ftps`, and `file` URLs can use a protocol. An
/// `http` URL can go to `https`. A URL without a scheme can use `http` or
/// `https`. A different scheme, which includes the curl keywords `all` and
/// `default`, disables each protocol, so curl stops with code 1.
fn curl_protocol_flags(url: &[u8]) -> Vec<BString> {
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
    let protocols = match scheme.as_deref() {
        None | Some(b"http") => "=http,https",
        Some(b"https") => "=https",
        Some(b"ftp") => "=ftp",
        Some(b"ftps") => "=ftps",
        Some(b"file") => "=file",
        Some(_) => "-all",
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
    #[test]
    fn curl_transfers_keep_the_protocol_of_the_url() {
        let flags = |url: &str| {
            super::curl_protocol_flags(url.as_bytes())
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            flags("HTTP://example.invalid/a"),
            ["--proto", "=http,https", "--proto-redir", "=http,https"]
        );
        assert_eq!(
            flags("file:///tmp/a"),
            ["--proto", "=file", "--proto-redir", "=file"]
        );
        for url in [
            "example.invalid/a",
            "example.invalid:8080/a",
            "example.invalid/a?next=file:///etc/passwd",
        ] {
            assert_eq!(
                flags(url),
                ["--proto", "=http,https", "--proto-redir", "=http,https"],
                "{url}"
            );
        }
        for (url, protocols) in [
            ("https://example.invalid/a", "=https"),
            ("FTP://example.invalid/a", "=ftp"),
            ("ftps://example.invalid/a", "=ftps"),
        ] {
            assert_eq!(
                flags(url),
                ["--proto", protocols, "--proto-redir", protocols],
                "{url}"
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
            "ldap://example.invalid/a",
            "scp://example.invalid/a",
        ] {
            let flags: Vec<_> = super::curl_protocol_flags(url.as_bytes())
                .iter()
                .map(ToString::to_string)
                .collect();
            assert_eq!(flags, ["--proto", "-all", "--proto-redir", "-all"], "{url}");
        }
    }
}
