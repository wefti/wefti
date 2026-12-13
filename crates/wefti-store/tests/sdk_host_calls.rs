//! Count the host calls that SDK listings make on the real macOS SDK.

#![cfg(target_os = "macos")]
#![allow(clippy::print_stdout, reason = "The measurement prints its result.")]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use wefti_host::{Follow, Host, HostResult, MemoHost, Metadata, NativeHost};
use wefti_store::TraceMemo;

const SDK: &str = "/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk";
const ROOTS: [&str; 4] = [
    "usr/include",
    "System/Library/Frameworks",
    "System/Library/SubFrameworks",
    "usr/include/c++/v1",
];

#[derive(Default)]
struct Counts {
    read_dir: AtomicU64,
    lstat: AtomicU64,
    stat: AtomicU64,
    realpath: AtomicU64,
    read_link: AtomicU64,
    write_check: AtomicU64,
}

impl Counts {
    fn take(&self) -> [u64; 6] {
        [
            &self.read_dir,
            &self.lstat,
            &self.stat,
            &self.realpath,
            &self.read_link,
            &self.write_check,
        ]
        .map(|count| count.swap(0, Ordering::Relaxed))
    }
}

struct Counting {
    base: NativeHost,
    counts: Arc<Counts>,
}

impl Counting {
    fn stat(&self, follow: Follow) {
        let count = match follow {
            Follow::Yes => &self.counts.stat,
            Follow::No => &self.counts.lstat,
        };
        count.fetch_add(1, Ordering::Relaxed);
    }
}

impl Host for Counting {
    fn metadata(&self, p: &Path, follow: Follow) -> HostResult<Metadata> {
        self.stat(follow);
        self.base.metadata(p, follow)
    }

    fn metadata_fresh(&self, p: &Path, follow: Follow) -> HostResult<Metadata> {
        self.stat(follow);
        self.base.metadata_fresh(p, follow)
    }

    fn read_dir(&self, p: &Path) -> HostResult<Vec<wefti_host::DirEntry>> {
        self.counts.read_dir.fetch_add(1, Ordering::Relaxed);
        self.base.read_dir(p)
    }

    fn read_link(&self, p: &Path) -> HostResult<PathBuf> {
        self.counts.read_link.fetch_add(1, Ordering::Relaxed);
        self.base.read_link(p)
    }

    fn canonicalize(&self, p: &Path) -> HostResult<PathBuf> {
        self.counts.realpath.fetch_add(1, Ordering::Relaxed);
        self.base.canonicalize(p)
    }

    fn canonicalize_fresh(&self, p: &Path) -> HostResult<PathBuf> {
        self.counts.realpath.fetch_add(1, Ordering::Relaxed);
        self.base.canonicalize_fresh(p)
    }

    fn write_access_denied(&self, p: &Path) -> bool {
        self.counts.write_check.fetch_add(1, Ordering::Relaxed);
        self.base.write_access_denied(p)
    }

    fn directory_times_track_names(&self) -> bool {
        self.base.directory_times_track_names()
    }

    wefti_host::forward_host!(@method base, entry_kind(p: &Path, follow: Follow) -> HostResult<wefti_host::FileKind>);
    wefti_host::forward_host!(@ base, read);
    wefti_host::forward_host!(@ base, read_with_origin);
    wefti_host::forward_host!(@ base, read_chunks);
    wefti_host::forward_host!(@method base, read_regular(p: &Path, limit: u64) -> HostResult<Vec<u8>>);
    wefti_host::forward_host!(@method base, write(p: &Path, data: &[u8], mode: wefti_host::WriteMode) -> HostResult<()>);
    wefti_host::forward_host!(@method base, create_dir_all(p: &Path) -> HostResult<()>);
    wefti_host::forward_host!(@method base, create_private_dir(p: &Path) -> HostResult<()>);
    wefti_host::forward_host!(@method base, remove_file(p: &Path) -> HostResult<()>);
    wefti_host::forward_host!(@method base, remove_dir(p: &Path) -> HostResult<()>);
    wefti_host::forward_host!(@method base, remove_dir_all(p: &Path) -> HostResult<()>);
    wefti_host::forward_host!(@method base, rename(from: &Path, to: &Path) -> HostResult<()>);
    wefti_host::forward_host!(@method base, rename_noreplace(from: &Path, to: &Path) -> HostResult<()>);
    wefti_host::forward_host!(@method base, lock_file(path: &Path, timeout: Option<std::time::Duration>) -> HostResult<Box<dyn wefti_host::FileLockGuard>>);
    wefti_host::forward_host!(@method base, copy_file(from: &Path, to: &Path, opts: wefti_host::CopyOptions) -> HostResult<()>);
    wefti_host::forward_host!(@method base, symlink(target: &Path, link: &Path) -> HostResult<()>);
    wefti_host::forward_host!(@method base, hard_link(src: &Path, dst: &Path) -> HostResult<()>);
    wefti_host::forward_host!(@method base, set_permissions(p: &Path, mode: u32) -> HostResult<()>);
    wefti_host::forward_host!(@method base, set_times(p: &Path, atime: Option<wefti_host::FileTime>, mtime: Option<wefti_host::FileTime>) -> HostResult<()>);
    wefti_host::forward_host!(@method base, set_symlink_times(path: &Path, atime: Option<wefti_host::FileTime>, mtime: Option<wefti_host::FileTime>) -> HostResult<()>);
    wefti_host::forward_host!(@ base, open_read);
    wefti_host::forward_host!(@ base, scratch_file);
    wefti_host::forward_host!(@ base, scratch_file_in);
    wefti_host::forward_host!(@method base, write_from(path: &Path, mode: wefti_host::WriteMode, input: &mut dyn std::io::Read, len: u64) -> HostResult<()>);
    wefti_host::forward_host!(base, env, process, services);
}

fn global_change(host: &dyn Host, lock: &Path) -> HostResult<()> {
    host.lock_file(lock, None).map(drop)
}

fn session(cache: &Path, roots: &[PathBuf]) -> HostResult<()> {
    let counts = Arc::new(Counts::default());
    let base: Arc<dyn Host> = Arc::new(Counting {
        base: NativeHost::new()?,
        counts: Arc::clone(&counts),
    });
    let host = Arc::new(MemoHost::from_shared(Arc::clone(&base)));
    let memo = TraceMemo::with_generation(Arc::clone(&host));
    memo.attach_persistent_digests(host.as_ref(), cache.join("file-digests-v1.bin"));
    let lock = cache.join("lock");
    let report = |phase: &str| {
        let [read_dir, lstat, stat, realpath, read_link, write_check] = counts.take();
        println!(
            "{phase:>40}: read_dir={read_dir} lstat={lstat} stat={stat} realpath={realpath} \
             read_link={read_link} write_check={write_check}"
        );
    };
    counts.take();
    let never = AtomicBool::new(false);
    for root in roots {
        memo.prefetch_sdk_digest(base.as_ref(), root, &never);
    }
    report("prefetch");
    let mut digests = Vec::new();
    for root in roots {
        digests.push(memo.sdk_digest(host.as_ref(), root)?);
    }
    report("first probe");
    for (root, digest) in roots.iter().zip(&digests) {
        counts.take();
        for _ in 0..10 {
            global_change(host.as_ref(), &lock)?;
            assert_eq!(memo.sdk_digest(host.as_ref(), root)?, *digest);
        }
        let name = root.strip_prefix(SDK).unwrap_or(root).display().to_string();
        report(&format!("10 probes {name}"));
    }
    memo.save_persistent_digests(host.as_ref());
    for (root, digest) in roots.iter().zip(&digests) {
        assert_eq!(
            wefti_store::sdk_tree_listing_digest(&NativeHost::new()?, root)?,
            *digest
        );
    }
    Ok(())
}

#[test]
#[ignore = "reads the real macOS SDK; run with `-- --ignored --nocapture`"]
fn count_sdk_host_calls() -> HostResult<()> {
    if !Path::new(SDK).is_dir() {
        return Ok(());
    }
    let cache = tempfile::tempdir().map_err(|error| wefti_host::HostError::from_io(error, None))?;
    let roots: Vec<PathBuf> = ROOTS.iter().map(|root| Path::new(SDK).join(root)).collect();
    println!("process 1");
    session(cache.path(), &roots)?;
    println!("process 2");
    session(cache.path(), &roots)?;
    Ok(())
}
