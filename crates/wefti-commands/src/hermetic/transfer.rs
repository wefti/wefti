//! Check direct and FetchContent transfers before they use network or file input.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use wefti_base::{BString, ByteSlice};
use wefti_eval::hermetic::{AuditDecision, HermeticSite, ViolationKind};
use wefti_eval::{CmdError, Cx};
use wefti_host::{HostResult, Input, path};

use super::{HermeticHost, Pin, Spawn, require_allowed};

pub(super) fn check(
    cx: &Cx<'_>,
    url: &str,
    pin: Pin,
    dependency: Option<&str>,
) -> Result<(), CmdError> {
    let Some(host) = cx.session_data::<Arc<HermeticHost>>() else {
        return Ok(());
    };
    let pinned = pin.authorizes(host.mode);
    let site = if dependency.is_some() {
        let state = host.state();
        cx.backtrace()
            .frames()
            .filter(|frame| frame.line > 0)
            .find_map(|frame| {
                let file = path::to_native(&frame.file);
                state
                    .inputs
                    .project_file(&file)
                    .then(|| HermeticSite::new(&file, frame.line))
            })
            .unwrap_or_else(|| host.context.site())
    } else {
        host.context.site()
    };
    check_url(host, &site, url, pinned, dependency).map_err(|_| CmdError::Reported)
}

#[derive(Clone, Copy)]
enum CurlValue {
    Ignored,
    Read,
    Upload,
    /// curl reads the file after a leading `@`.
    ReadAt,
    /// curl reads the file after `@` or `name@`.
    ReadEncoded,
    /// curl reads the file after `name=@` or `name=<`.
    ReadForm,
    /// curl reads the file if the value has no `=`.
    ReadCookie,
    Write,
    ReadWrite,
    OutputDir,
    /// curl reads more options, and possibly URLs, from the file.
    Config,
    /// The value is a URL, or `@file` for a file of URLs.
    Url,
}

const CURL_LONG_VALUE_OPTIONS: &[(&[u8], CurlValue)] = &[
    (b"abstract-unix-socket", CurlValue::Ignored),
    (b"alt-svc", CurlValue::ReadWrite),
    (b"aws-sigv4", CurlValue::Ignored),
    (b"cacert", CurlValue::Read),
    (b"capath", CurlValue::Read),
    (b"cert", CurlValue::Read),
    (b"cert-type", CurlValue::Ignored),
    (b"ciphers", CurlValue::Ignored),
    (b"config", CurlValue::Config),
    (b"connect-timeout", CurlValue::Ignored),
    (b"connect-to", CurlValue::Ignored),
    (b"continue-at", CurlValue::Ignored),
    (b"cookie", CurlValue::ReadCookie),
    (b"cookie-jar", CurlValue::Write),
    (b"create-file-mode", CurlValue::Ignored),
    (b"crlfile", CurlValue::Read),
    (b"curves", CurlValue::Ignored),
    (b"data", CurlValue::ReadAt),
    (b"data-ascii", CurlValue::ReadAt),
    (b"data-binary", CurlValue::ReadAt),
    (b"data-raw", CurlValue::Ignored),
    (b"data-urlencode", CurlValue::ReadEncoded),
    (b"delegation", CurlValue::Ignored),
    (b"dns-interface", CurlValue::Ignored),
    (b"dns-ipv4-addr", CurlValue::Ignored),
    (b"dns-ipv6-addr", CurlValue::Ignored),
    (b"dns-servers", CurlValue::Ignored),
    (b"doh-url", CurlValue::Url),
    (b"dump-header", CurlValue::Write),
    (b"ech", CurlValue::Ignored),
    (b"egd-file", CurlValue::Read),
    (b"engine", CurlValue::Ignored),
    (b"etag-compare", CurlValue::Read),
    (b"etag-save", CurlValue::Write),
    (b"expect100-timeout", CurlValue::Ignored),
    (b"form", CurlValue::ReadForm),
    (b"form-string", CurlValue::Ignored),
    (b"ftp-account", CurlValue::Ignored),
    (b"ftp-alternative-to-user", CurlValue::Ignored),
    (b"ftp-method", CurlValue::Ignored),
    (b"ftp-port", CurlValue::Ignored),
    (b"ftp-ssl-ccc-mode", CurlValue::Ignored),
    (b"happy-eyeballs-timeout-ms", CurlValue::Ignored),
    (b"haproxy-clientip", CurlValue::Ignored),
    (b"header", CurlValue::ReadAt),
    (b"hostpubmd5", CurlValue::Ignored),
    (b"hostpubsha256", CurlValue::Ignored),
    (b"hsts", CurlValue::ReadWrite),
    (b"interface", CurlValue::Ignored),
    (b"ip-tos", CurlValue::Ignored),
    (b"ipfs-gateway", CurlValue::Url),
    (b"json", CurlValue::ReadAt),
    (b"keepalive-cnt", CurlValue::Ignored),
    (b"keepalive-time", CurlValue::Ignored),
    (b"key", CurlValue::Read),
    (b"key-type", CurlValue::Ignored),
    (b"krb", CurlValue::Ignored),
    (b"libcurl", CurlValue::Write),
    (b"limit-rate", CurlValue::Ignored),
    (b"local-port", CurlValue::Ignored),
    (b"login-options", CurlValue::Ignored),
    (b"mail-auth", CurlValue::Ignored),
    (b"mail-from", CurlValue::Ignored),
    (b"mail-rcpt", CurlValue::Ignored),
    (b"max-filesize", CurlValue::Ignored),
    (b"max-redirs", CurlValue::Ignored),
    (b"max-time", CurlValue::Ignored),
    (b"netrc-file", CurlValue::Read),
    (b"noproxy", CurlValue::Ignored),
    (b"oauth2-bearer", CurlValue::Ignored),
    (b"output", CurlValue::Write),
    (b"output-dir", CurlValue::OutputDir),
    (b"parallel-max", CurlValue::Ignored),
    (b"pass", CurlValue::Ignored),
    (b"pinnedpubkey", CurlValue::Ignored),
    (b"preproxy", CurlValue::Url),
    (b"proto", CurlValue::Ignored),
    (b"proto-default", CurlValue::Ignored),
    (b"proto-redir", CurlValue::Ignored),
    (b"proxy", CurlValue::Url),
    (b"proxy-cacert", CurlValue::Read),
    (b"proxy-capath", CurlValue::Read),
    (b"proxy-cert", CurlValue::Read),
    (b"proxy-cert-type", CurlValue::Ignored),
    (b"proxy-ciphers", CurlValue::Ignored),
    (b"proxy-crlfile", CurlValue::Read),
    (b"proxy-header", CurlValue::ReadAt),
    (b"proxy-key", CurlValue::Read),
    (b"proxy-key-type", CurlValue::Ignored),
    (b"proxy-pass", CurlValue::Ignored),
    (b"proxy-pinnedpubkey", CurlValue::Ignored),
    (b"proxy-service-name", CurlValue::Ignored),
    (b"proxy-tls13-ciphers", CurlValue::Ignored),
    (b"proxy-tlsauthtype", CurlValue::Ignored),
    (b"proxy-tlspassword", CurlValue::Ignored),
    (b"proxy-tlsuser", CurlValue::Ignored),
    (b"proxy-user", CurlValue::Ignored),
    (b"proxy1.0", CurlValue::Url),
    (b"pubkey", CurlValue::Read),
    (b"quote", CurlValue::Ignored),
    (b"random-file", CurlValue::Read),
    (b"range", CurlValue::Ignored),
    (b"rate", CurlValue::Ignored),
    (b"referer", CurlValue::Ignored),
    (b"request", CurlValue::Ignored),
    (b"request-target", CurlValue::Ignored),
    (b"resolve", CurlValue::Ignored),
    (b"retry", CurlValue::Ignored),
    (b"retry-delay", CurlValue::Ignored),
    (b"retry-max-time", CurlValue::Ignored),
    (b"sasl-authzid", CurlValue::Ignored),
    (b"service-name", CurlValue::Ignored),
    (b"sigalgs", CurlValue::Ignored),
    (b"socks4", CurlValue::Url),
    (b"socks4a", CurlValue::Url),
    (b"socks5", CurlValue::Url),
    (b"socks5-gssapi-service", CurlValue::Ignored),
    (b"socks5-hostname", CurlValue::Url),
    (b"speed-limit", CurlValue::Ignored),
    (b"speed-time", CurlValue::Ignored),
    (b"ssl-sessions", CurlValue::ReadWrite),
    (b"stderr", CurlValue::Write),
    (b"telnet-option", CurlValue::Ignored),
    (b"tftp-blksize", CurlValue::Ignored),
    (b"time-cond", CurlValue::Ignored),
    (b"tls-max", CurlValue::Ignored),
    (b"tls13-ciphers", CurlValue::Ignored),
    (b"tlsauthtype", CurlValue::Ignored),
    (b"tlspassword", CurlValue::Ignored),
    (b"tlsuser", CurlValue::Ignored),
    (b"trace", CurlValue::Write),
    (b"trace-ascii", CurlValue::Write),
    (b"trace-config", CurlValue::Ignored),
    (b"unix-socket", CurlValue::Ignored),
    (b"upload-file", CurlValue::Upload),
    (b"url", CurlValue::Url),
    (b"url-query", CurlValue::Ignored),
    (b"user", CurlValue::Ignored),
    (b"user-agent", CurlValue::Ignored),
    (b"variable", CurlValue::ReadEncoded),
    (b"vlan-priority", CurlValue::Ignored),
    (b"write-out", CurlValue::ReadAt),
];

const CURL_SHORT_VALUE_OPTIONS: &[(u8, CurlValue)] = &[
    (b'A', CurlValue::Ignored),
    (b'b', CurlValue::ReadCookie),
    (b'c', CurlValue::Write),
    (b'C', CurlValue::Ignored),
    (b'd', CurlValue::ReadAt),
    (b'D', CurlValue::Write),
    (b'e', CurlValue::Ignored),
    (b'E', CurlValue::Read),
    (b'F', CurlValue::ReadForm),
    (b'H', CurlValue::ReadAt),
    (b'K', CurlValue::Config),
    (b'm', CurlValue::Ignored),
    (b'o', CurlValue::Write),
    (b'P', CurlValue::Ignored),
    (b'Q', CurlValue::Ignored),
    (b'r', CurlValue::Ignored),
    (b'T', CurlValue::Upload),
    (b't', CurlValue::Ignored),
    (b'u', CurlValue::Ignored),
    (b'U', CurlValue::Ignored),
    (b'w', CurlValue::ReadAt),
    (b'x', CurlValue::Url),
    (b'X', CurlValue::Ignored),
    (b'y', CurlValue::Ignored),
    (b'Y', CurlValue::Ignored),
    (b'z', CurlValue::Ignored),
];

#[derive(Default)]
struct CurlUse<'a> {
    reads: Vec<&'a [u8]>,
    writes: Vec<&'a [u8]>,
    urls: Vec<&'a [u8]>,
    upload: bool,
    netrc: bool,
    netrc_file: bool,
    remote_name: bool,
    output_dir: Option<&'a [u8]>,
    config: Option<&'a [u8]>,
}

impl<'a> CurlUse<'a> {
    fn parse(args: &'a [BString]) -> Self {
        let mut found = Self::default();
        let mut args = args.iter().map(|arg| arg.as_slice());
        while let Some(arg) = args.next() {
            if arg == b"--" {
                found.urls.extend(args.by_ref());
                break;
            }
            if let Some(long) = arg.strip_prefix(b"--") {
                let (name, attached) = match long.split_once_str("=") {
                    Some((name, value)) => (name, Some(value)),
                    None => (long, None),
                };
                if let Some((_, kind)) = CURL_LONG_VALUE_OPTIONS
                    .iter()
                    .find(|(known, _)| *known == name)
                {
                    if let Some(value) = attached.or_else(|| args.next()) {
                        found.value(*kind, name == b"netrc-file", value);
                    }
                    continue;
                }
                match name {
                    b"netrc" | b"netrc-optional" => found.netrc = true,
                    b"remote-name" | b"remote-name-all" | b"remote-header-name" => {
                        found.remote_name = true;
                    }
                    _ => {}
                }
                continue;
            }
            let Some(flags) = arg.strip_prefix(b"-").filter(|flags| !flags.is_empty()) else {
                found.urls.push(arg);
                continue;
            };
            for (index, flag) in flags.iter().enumerate() {
                if let Some((_, kind)) = CURL_SHORT_VALUE_OPTIONS
                    .iter()
                    .find(|(known, _)| *known == *flag)
                {
                    let rest = flags.get(index + 1..).filter(|rest| !rest.is_empty());
                    if let Some(value) = rest.or_else(|| args.next()) {
                        found.value(*kind, false, value);
                    }
                    break;
                }
                match flag {
                    b'n' => found.netrc = true,
                    b'O' | b'J' => found.remote_name = true,
                    _ => {}
                }
            }
        }
        found
    }

    fn value(&mut self, kind: CurlValue, netrc_file: bool, value: &'a [u8]) {
        let file = |value: &'a [u8]| Some(value).filter(|value| *value != b"-");
        match kind {
            CurlValue::Ignored => {}
            CurlValue::Read => {
                self.netrc_file |= netrc_file;
                self.reads.extend(file(value));
            }
            CurlValue::Upload => {
                self.upload = true;
                self.reads
                    .extend(file(value).filter(|value| *value != b"."));
            }
            CurlValue::ReadAt => self.reads.extend(value.strip_prefix(b"@").and_then(file)),
            CurlValue::ReadEncoded => {
                if let Some((name, path)) = value.split_once_str("@")
                    && !name.contains(&b'=')
                {
                    self.reads.extend(file(path));
                }
            }
            CurlValue::ReadForm => {
                if let Some((_, content)) = value.split_once_str("=")
                    && let Some(path) = content
                        .strip_prefix(b"@")
                        .or_else(|| content.strip_prefix(b"<"))
                {
                    let path = path.split_str(";").next().unwrap_or_default();
                    self.reads.extend(file(path));
                }
            }
            CurlValue::ReadCookie => {
                if !value.contains(&b'=') {
                    self.reads.extend(file(value));
                }
            }
            CurlValue::Write => self.writes.extend(file(value)),
            CurlValue::ReadWrite => {
                self.reads.extend(file(value));
                self.writes.extend(file(value));
            }
            CurlValue::OutputDir => {
                self.output_dir = Some(value);
                self.writes.push(value);
            }
            CurlValue::Config => self.config = Some(value),
            CurlValue::Url => match value.strip_prefix(b"@") {
                Some(path) => self.config = Some(path),
                None => self.urls.push(value),
            },
        }
    }
}

pub(super) fn check_curl(
    host: &HermeticHost,
    site: &HermeticSite,
    executable: [&Path; 2],
    args: &[BString],
    spawn: &Spawn<'_>,
) -> HostResult<()> {
    let curl = executable.into_iter().any(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.eq_ignore_ascii_case("curl") || name.eq_ignore_ascii_case("curl.exe")
            })
    });
    if !curl {
        return Ok(());
    }
    let cwd = spawn.cwd;
    let local = |value: &[u8]| cwd.join(path::to_native(value));
    let found = CurlUse::parse(args);
    for read in &found.reads {
        host.guard_path(&local(read))?;
    }
    for write in &found.writes {
        host.guard_write_path(&local(write))?;
    }
    if found.remote_name {
        host.guard_write_path(&found.output_dir.map_or_else(|| cwd.to_path_buf(), local))?;
    }
    let unseen_urls = match found.config {
        Some(b"-") => !matches!(spawn.stdin, Input::Bytes(_)),
        Some(path) => {
            host.guard_path(&local(path))?;
            true
        }
        None => false,
    };
    if unseen_urls {
        check_url(host, site, "<curl configuration>", false, None)?;
    }
    for url in &found.urls {
        let url = String::from_utf8_lossy(url);
        match upload_target(&url, host.windows).filter(|_| found.upload) {
            Some(path) => {
                host.guard_write_path(&path)?;
            }
            None => check_url(host, site, &url, false, None)?,
        }
    }
    if found.netrc && !found.netrc_file {
        let home = spawn
            .env
            .iter()
            .rev()
            .find_map(|(name, value)| {
                (name == b"HOME" || (host.windows && name.eq_ignore_ascii_case(b"HOME")))
                    .then(|| path::to_native(value))
            })
            .unwrap_or_default();
        host.guard_path(&home.join(".netrc"))?;
        if host.windows {
            host.guard_path(&home.join("_netrc"))?;
        }
    }
    Ok(())
}

fn upload_target(url: &str, windows: bool) -> Option<PathBuf> {
    url.split_once(':')
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("file"))
        .and_then(|(_, rest)| local_file(rest, windows))
}

pub(super) fn check_upload(cx: &Cx<'_>, url: &str) -> Result<(), CmdError> {
    let Some(host) = cx.session_data::<Arc<HermeticHost>>() else {
        return Ok(());
    };
    match upload_target(url, host.windows) {
        Some(path) => host
            .guard_write_path(&path)
            .map(|_| ())
            .map_err(|_| CmdError::Reported),
        None => check(cx, url, Pin::None, None),
    }
}

fn check_url(
    host: &HermeticHost,
    site: &HermeticSite,
    url: &str,
    pinned: bool,
    dependency: Option<&str>,
) -> HostResult<()> {
    let file_url = url
        .split_once(':')
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("file"));
    let local = file_url
        .and_then(|(_, rest)| local_file(rest, host.windows))
        .or_else(|| {
            let path = path::to_native(url.as_bytes());
            (dependency.is_some() && path.is_absolute()).then_some(path)
        });
    if let Some(path) = local {
        let _scope = host.context.enter(site.clone());
        return host.guard_path(&path).map(|_| ());
    }
    let pinned = pinned && file_url.is_none();
    let decision = host.audit_at(site, |audit| match dependency {
        Some(name) => audit.check_fetch_network(site, url, pinned, name),
        None => audit.check_network(site, url, pinned),
    });
    require_allowed(decision, ViolationKind::NetworkAccess)?;
    if decision == AuditDecision::Allow {
        host.state().inputs.network(url);
    }
    Ok(())
}

pub(crate) fn local_file(rest: &str, windows: bool) -> Option<PathBuf> {
    let rest = rest.strip_prefix("//")?;
    let start = rest.find('/')?;
    let (authority, path) = rest.split_at(start);
    if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
        return None;
    }
    let mut encoded = path.split(['?', '#']).next()?.bytes();
    let mut decoded = Vec::new();
    while let Some(byte) = encoded.next() {
        if byte == b'%' {
            let high = char::from(encoded.next()?).to_digit(16)?;
            let low = char::from(encoded.next()?).to_digit(16)?;
            decoded.push(u8::try_from(high * 16 + low).ok()?);
        } else {
            decoded.push(byte);
        }
    }
    if decoded.contains(&0) {
        return None;
    }
    let bytes = if windows {
        match decoded.as_slice() {
            [b'/', drive, b':', b'/', ..] if drive.is_ascii_alphabetic() => decoded.get(1..)?,
            _ => return None,
        }
    } else {
        decoded.as_slice()
    };
    let path = path::to_native(bytes);
    path.is_absolute().then_some(path)
}
