// SPDX-License-Identifier: MIT OR Apache-2.0

//! Run the built-in Ninja executor on the native host, as `wefti ninja` does.
//!
//! Usage: `ninja [-C dir] [-n] [-j N] [-t tool [args...]] [targets...]`

use std::path::PathBuf;
use std::process::ExitCode;

use wefti_host::{Host, NativeHost};
use wefti_ninja::{BuildOptions, run_build, run_tool};

fn main() -> ExitCode {
    let host = match NativeHost::new() {
        Ok(host) => host,
        Err(error) => {
            let message = format!("ninja: {error}\n");
            let _ = std::io::Write::write_all(&mut std::io::stderr(), message.as_bytes());
            return ExitCode::FAILURE;
        }
    };
    let mut options = BuildOptions::default();
    let mut args = std::env::args().skip(1);
    let mut tool = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-C" => options.dir = PathBuf::from(args.next().unwrap_or_default()),
            "-n" => options.dry_run = true,
            "-j" => options.jobs = args.next().and_then(|jobs| jobs.parse().ok()),
            "-t" => {
                tool = args.next();
                break;
            }
            _ => options.targets.push(arg),
        }
    }
    let rest = args.collect::<Vec<_>>();
    let result = match tool {
        Some(name) => run_tool(&options.dir, None, &name, &rest, &host),
        None => run_build(&options, &host).map(|outcome| {
            if outcome.failed == 0 {
                0
            } else {
                outcome.exit_code.max(1)
            }
        }),
    };
    match result {
        Ok(0) => ExitCode::SUCCESS,
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(error) => {
            host.write_out(
                wefti_host::Stream::Stderr,
                format!("ninja: {error}\n").as_bytes(),
            );
            ExitCode::FAILURE
        }
    }
}
