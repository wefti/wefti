//! Argument and error helpers shared by the command families.

use wefti_base::BString;
use wefti_diag::{Effect, MessageKind};
use wefti_eval::{CmdError, Cx, CxEnv};
use wefti_expr::{
    ExpandError, ExpandedArg,
    configure::{ConfigureOptions, configure},
};
use wefti_model::ModelError;

/// Expanded value bytes of one argument.
pub(crate) fn bytes(arg: &ExpandedArg) -> &[u8] {
    arg.value.as_slice()
}

/// Expanded value bytes of every argument, in order.
pub(crate) fn values(args: &[ExpandedArg]) -> Vec<&[u8]> {
    args.iter().map(bytes).collect()
}

/// Concatenate byte slices into one owned string.
pub(crate) fn cat(parts: &[&[u8]]) -> BString {
    BString::from(parts.concat())
}

/// Report a project model error as the command's status message.
pub(crate) fn model_error(error: ModelError) -> CmdError {
    CmdError::status(error.to_string())
}

/// Expand one template line for `configure_file` or `file(CONFIGURE)`. Report a
/// syntax error, and then return the line without expansion, as CMake keeps it.
pub(crate) fn configure_line(
    cx: &mut Cx<'_>,
    line: &[u8],
    options: ConfigureOptions,
    warn_missing: bool,
) -> Result<BString, ExpandError> {
    let mut env = CxEnv {
        cx: &mut *cx,
        line: None,
        warn_missing,
    };
    match configure(line, &mut env, options) {
        Err(error) if !error.is_resource_limit() => {
            let mut kept = directive_only_line(line, &mut env, options);
            report_template_error(cx, &kept, &error.message);
            kept.push(b'\n');
            Ok(kept)
        }
        result => result,
    }
}

fn directive_only_line(line: &[u8], env: &mut CxEnv<'_, '_>, options: ConfigureOptions) -> BString {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let Some(mask) = (1..=0x1f)
        .filter(|byte| !matches!(byte, b'\t' | b'\n' | b'\r'))
        .find(|byte| !line.contains(byte))
    else {
        return line.into();
    };
    let masked: Vec<u8> = line
        .iter()
        .map(|&byte| if byte == b'@' { mask } else { byte })
        .collect();
    let at_only = ConfigureOptions {
        at_only: true,
        ..options
    };
    let Ok(rewritten) = configure(&masked, env, at_only) else {
        return line.into();
    };
    let rewritten = rewritten.strip_suffix(b"\n").unwrap_or(&rewritten);
    rewritten
        .iter()
        .map(|&byte| if byte == mask { b'@' } else { byte })
        .collect::<Vec<u8>>()
        .into()
}

fn report_template_error(cx: &mut Cx<'_>, line: &[u8], message: &[u8]) {
    let mut body = b"Syntax error in cmake code ".to_vec();
    if let Some(top) = cx.backtrace().top() {
        body.extend_from_slice(b"at\n  ");
        body.extend_from_slice(&top.file);
        body.push(b':');
        body.extend_from_slice(top.line.to_string().as_bytes());
        body.push(b'\n');
    }
    body.extend_from_slice(b"when parsing string\n  ");
    body.extend_from_slice(line);
    body.push(b'\n');
    body.extend_from_slice(message);
    cx.issue(MessageKind::Error, Effect::Fatal, None, body.into());
}
