// SPDX-License-Identifier: MIT OR Apache-2.0

use std::path::PathBuf;
use std::sync::{Arc, PoisonError};

use wefti_host::{FileKind, FileTime, Host};

use super::persistent::{Reader, put_path, replace_file};
use super::tree::{DirStamp, MAX_DIR_STAMPS, SdkLink};
use super::{SdkListing, TraceMemo};
use crate::Digest;

pub(super) const SDK_LISTINGS: &str = "sdk-listings-v1.bin";

const MAGIC: &[u8] = b"wefti-sdk-listings.v1\n";

const MAX_LISTINGS: usize = 64;

const MAX_LINKS: usize = 512;

const MAX_FILE_BYTES: u64 = 32 << 20;

pub(super) struct ListingFile {
    path: PathBuf,
    loaded: Option<Digest>,
}

impl TraceMemo {
    pub(super) fn load_sdk_listings(&self, host: &dyn Host, file: PathBuf) {
        let bytes = host.read_regular(&file, MAX_FILE_BYTES).ok();
        let loaded = bytes.as_deref().map(Digest::hash);
        let listings = bytes
            .as_deref()
            .zip(host.effective_uid())
            .and_then(|(bytes, uid)| decode(bytes, uid))
            .unwrap_or_default();
        {
            let mut sdk = self.sdk.lock().unwrap_or_else(PoisonError::into_inner);
            for (canonical, listing) in listings {
                if sdk.done.len() < 128 {
                    sdk.done
                        .entry(canonical)
                        .or_insert_with(|| Arc::new(listing));
                }
            }
        }
        let _ = self.sdk_file.set(ListingFile { path: file, loaded });
    }

    pub(super) fn save_sdk_listings(&self, host: &dyn Host) {
        let (Some(file), Some(uid)) = (self.sdk_file.get(), host.effective_uid()) else {
            return;
        };
        let listings: Vec<(PathBuf, Arc<SdkListing>)> = self
            .sdk
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .done
            .iter()
            .filter(|(_, listing)| listing.stat_revalidatable())
            .map(|(canonical, listing)| (canonical.clone(), Arc::clone(listing)))
            .collect();
        let current: Vec<_> = listings
            .iter()
            .filter(|(canonical, listing)| {
                listing
                    .dirs
                    .iter()
                    .find(|stamp| stamp.path == *canonical)
                    .is_some_and(|root| root.matches(host))
            })
            .take(MAX_LISTINGS)
            .collect();
        let bytes = encode(uid, &current);
        if Some(Digest::hash(&bytes)) != file.loaded {
            replace_file(host, &file.path, &bytes);
        }
    }
}

fn encode(uid: u32, listings: &[&(PathBuf, Arc<SdkListing>)]) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&uid.to_le_bytes());
    out.extend_from_slice(&(listings.len() as u64).to_le_bytes());
    for (canonical, listing) in listings {
        put_path(&mut out, canonical);
        out.extend_from_slice(listing.digest.as_bytes());
        out.push(u8::from(listing.write_denied));
        out.extend_from_slice(&(listing.dirs.len() as u64).to_le_bytes());
        for stamp in &listing.dirs {
            put_stamp(&mut out, stamp);
        }
        out.extend_from_slice(&(listing.links.len() as u64).to_le_bytes());
        for link in &listing.links {
            put_path(&mut out, &link.path);
            match &link.resolved {
                None => out.push(0),
                Some((target, kind)) => {
                    out.push(if *kind == FileKind::Dir { 2 } else { 1 });
                    put_path(&mut out, target);
                }
            }
        }
    }
    out
}

fn put_stamp(out: &mut Vec<u8>, stamp: &DirStamp) {
    put_path(out, &stamp.path);
    out.extend_from_slice(&stamp.dev.to_le_bytes());
    out.extend_from_slice(&stamp.ino.to_le_bytes());
    put_time(out, Some(stamp.mtime));
    put_time(out, stamp.ctime);
    out.extend_from_slice(&stamp.mode.to_le_bytes());
    out.push(u8::from(stamp.owner.is_some()));
    out.extend_from_slice(&stamp.owner.unwrap_or_default().to_le_bytes());
}

fn put_time(out: &mut Vec<u8>, time: Option<FileTime>) {
    out.push(u8::from(time.is_some()));
    let time = time.unwrap_or(FileTime { secs: 0, nanos: 0 });
    out.extend_from_slice(&time.secs.to_le_bytes());
    out.extend_from_slice(&time.nanos.to_le_bytes());
}

fn decode(bytes: &[u8], uid: u32) -> Option<Vec<(PathBuf, SdkListing)>> {
    let mut input = Reader(bytes.strip_prefix(MAGIC)?);
    if input.u32()? != uid {
        return None;
    }
    let count = usize::try_from(input.u64()?).ok()?;
    if count > MAX_LISTINGS {
        return None;
    }
    let mut listings = Vec::with_capacity(count);
    for _ in 0..count {
        let canonical = input.absolute_path()?;
        let digest = Digest::from_bytes(input.array()?);
        // The file can change between processes, so a saved write denial is
        // not evidence. Each loaded listing checks write access again before
        // it skips the stamps of the protected directories.
        let _saved_write_denied = flag(&mut input)?;
        let dirs = (0..bounded(&mut input, MAX_DIR_STAMPS)?)
            .map(|_| stamp(&mut input))
            .collect::<Option<Vec<_>>>()?;
        if !dirs.iter().any(|stamp| stamp.path == canonical) {
            return None;
        }
        let links = (0..bounded(&mut input, MAX_LINKS)?)
            .map(|_| link(&mut input))
            .collect::<Option<Vec<_>>>()?;
        let listing = SdkListing::new(&canonical, digest, links, dirs, false);
        listings.push((canonical, listing));
    }
    input.0.is_empty().then_some(listings)
}

fn bounded(input: &mut Reader<'_>, max: usize) -> Option<usize> {
    usize::try_from(input.u64()?)
        .ok()
        .filter(|&count| count <= max)
}

fn flag(input: &mut Reader<'_>) -> Option<bool> {
    match input.u8()? {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

fn time(input: &mut Reader<'_>) -> Option<Option<FileTime>> {
    let present = flag(input)?;
    let time = FileTime {
        secs: input.i64()?,
        nanos: input.u32()?,
    };
    Some(present.then_some(time))
}

fn stamp(input: &mut Reader<'_>) -> Option<DirStamp> {
    Some(DirStamp {
        path: input.absolute_path()?,
        dev: input.u64()?,
        ino: input.u64()?,
        mtime: time(input)??,
        ctime: time(input)?,
        mode: input.u32()?,
        owner: {
            let present = flag(input)?;
            let owner = input.u32()?;
            present.then_some(owner)
        },
    })
}

fn link(input: &mut Reader<'_>) -> Option<SdkLink> {
    let path = input.absolute_path()?;
    let resolved = match input.u8()? {
        0 => None,
        1 => Some((input.absolute_path()?, FileKind::File)),
        2 => Some((input.absolute_path()?, FileKind::Dir)),
        _ => return None,
    };
    Some(SdkLink { path, resolved })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = if cfg!(windows) {
        "C:/sdk/usr/include"
    } else {
        "/sdk/usr/include"
    };

    fn stamp(path: PathBuf, owner: Option<u32>) -> DirStamp {
        DirStamp {
            path,
            dev: 1,
            ino: 2,
            mtime: FileTime { secs: 3, nanos: 4 },
            ctime: Some(FileTime { secs: 5, nanos: 6 }),
            mode: 0o755,
            owner,
        }
    }

    fn listing() -> (PathBuf, Arc<SdkListing>) {
        let root = PathBuf::from(ROOT);
        let dirs = vec![stamp(root.clone(), Some(0)), stamp(root.join("sub"), None)];
        let links = vec![
            SdkLink {
                path: root.join("missing"),
                resolved: None,
            },
            SdkLink {
                path: root.join("ext"),
                resolved: Some((root.join("sub"), FileKind::Dir)),
            },
        ];
        let listing = SdkListing::new(&root, Digest::from_bytes([7; 32]), links, dirs, true);
        (root, Arc::new(listing))
    }

    #[test]
    fn listings_round_trip_and_damage_gives_none() {
        let entry = listing();
        let bytes = encode(501, &[&entry]);
        let decoded: Vec<_> = decode(&bytes, 501)
            .unwrap_or_default()
            .into_iter()
            .map(|(canonical, listing)| (canonical, Arc::new(listing)))
            .collect();
        assert_eq!(decoded.len(), 1);
        // A saved write denial is not trusted. The rest of the listing round-trips.
        assert!(decoded.iter().all(|(_, listing)| !listing.write_denied));
        let (root, saved) = listing();
        let unchecked = SdkListing::new(
            &root,
            saved.digest,
            saved.links.clone(),
            saved.dirs.clone(),
            false,
        );
        assert_eq!(
            encode(501, &decoded.iter().collect::<Vec<_>>()),
            encode(501, &[&(root, Arc::new(unchecked))])
        );
        for len in 0..bytes.len() {
            assert!(decode(bytes.get(..len).unwrap_or_default(), 501).is_none());
        }
        assert!(decode(&bytes, 502).is_none());
        let mut longer = bytes.clone();
        longer.push(0);
        assert!(decode(&longer, 501).is_none());
    }

    #[test]
    fn a_listing_must_hold_the_stamp_of_its_root() {
        let (root, listing) = listing();
        let mut dirs = listing.dirs.clone();
        dirs.reverse();
        let reversed = SdkListing::new(&root, listing.digest, Vec::new(), dirs.clone(), false);
        assert!(decode(&encode(501, &[&(root.clone(), Arc::new(reversed))]), 501).is_some());
        dirs.retain(|stamp| stamp.path != root);
        let rootless = SdkListing::new(&root, listing.digest, Vec::new(), dirs, false);
        assert!(decode(&encode(501, &[&(root, Arc::new(rootless))]), 501).is_none());
    }

    #[test]
    fn load_does_not_follow_a_link_at_the_listing_file() -> wefti_host::HostResult<()> {
        let host = wefti_host::PureHost::default();
        let uid = 501;
        host.set_effective_uid(Some(uid))?;
        let cache = PathBuf::from(if cfg!(windows) { "C:/cache" } else { "/cache" });
        host.create_dir_all(&cache)?;
        let entry = listing();
        let bytes = encode(uid, &[&entry]);
        let planted = cache.join("planted");
        host.write(&planted, &bytes, wefti_host::WriteMode::Truncate)?;
        let file = cache.join(SDK_LISTINGS);
        host.symlink(&planted, &file)?;
        let memo = TraceMemo::default();
        memo.load_sdk_listings(&host, file);
        let sdk = memo.sdk.lock().unwrap_or_else(PoisonError::into_inner);
        assert!(sdk.done.is_empty());
        drop(sdk);
        // The same bytes at a regular file load, without the write denial.
        let regular = cache.join("regular");
        host.write(&regular, &bytes, wefti_host::WriteMode::Truncate)?;
        let memo = TraceMemo::default();
        memo.load_sdk_listings(&host, regular);
        let sdk = memo.sdk.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(sdk.done.len(), 1);
        assert!(sdk.done.values().all(|listing| !listing.write_denied));
        Ok(())
    }
}
