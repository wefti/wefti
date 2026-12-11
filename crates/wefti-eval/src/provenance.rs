//! Bounded histories of variable writes.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, VecDeque};

use wefti_base::BString;
use wefti_diag::Backtrace;
use wefti_model::DirId;

use crate::services::LedgerLevel;

const MAX_EVENTS: usize = 32_768;
const MAX_HISTORY: usize = 64;
const MAX_BYTES: usize = 8 * 1024 * 1024;
const HISTORY_BYTES: usize = 192;
const EVENT_BYTES: usize = 2 * std::mem::size_of::<(VarEvent, usize)>();
const PREVIEW_BYTES: usize = 256;
const RECENT_NAMES: usize = 8;

impl crate::Interp {
    /// Return the names, declaration sites and parameters of user-defined commands.
    pub fn callable_definitions(
        &self,
    ) -> impl Iterator<Item = (crate::UserCommandKind, &BString, &[u8], u32, &[BString])> {
        self.scripted.iter().filter_map(|(key, cmd)| {
            let crate::Command::User(cmd) = cmd else {
                return None;
            };
            // Renamed previous definitions have a separate internal lookup key.
            (key.eq_ignore_ascii_case(&cmd.name)).then_some((
                cmd.kind,
                &cmd.name,
                cmd.body.file.as_ref(),
                cmd.line,
                cmd.params.as_slice(),
            ))
        })
    }
}

/// A change to a normal or cache variable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VarOp {
    /// Set a normal variable.
    Set,
    /// Unset a normal variable.
    Unset,
    /// Set a cache entry.
    CacheSet,
    /// Declare an existing cache entry without replacing its cached value.
    CacheDeclare,
    /// Remove a cache entry.
    CacheUnset,
    /// Set or unset a normal variable in the parent scope.
    ParentScope,
}

/// A bounded preview of a variable value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValuePreview {
    /// First 256 bytes of the value, or all bytes of a shorter value.
    pub prefix: BString,
    /// Length of the full value in bytes.
    pub len: usize,
    /// FNV-1a hash of the full value.
    pub hash: u64,
}

impl ValuePreview {
    fn with_hash(value: &[u8], hash: u64) -> Self {
        Self {
            prefix: value.get(..PREVIEW_BYTES).unwrap_or(value).into(),
            len: value.len(),
            hash,
        }
    }

    /// Check whether these recorded bytes and hash match a full value.
    #[must_use]
    pub fn matches(&self, value: &[u8]) -> bool {
        self.len == value.len()
            && value.starts_with(&self.prefix)
            && (self.len == self.prefix.len() || self.hash == value_hash(value))
    }
}

/// The FNV-1a offset basis and prime for 64-bit hashes.
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

fn value_hash(value: &[u8]) -> u64 {
    continue_hash(FNV_OFFSET, value)
}

fn continue_hash(hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(hash, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(FNV_PRIME)
    })
}

/// Return the bytes that `new` adds after `old`, or `None` if `old` is not a
/// prefix of `new`. Two slices that start at one address share their bytes, so an
/// append in place needs no comparison.
fn appended_bytes<'a>(old: &[u8], new: &'a [u8]) -> Option<&'a [u8]> {
    if std::ptr::eq(old.as_ptr(), new.as_ptr()) {
        new.get(old.len()..)
    } else {
        new.strip_prefix(old)
    }
}

#[derive(Clone, Debug)]
struct RecentValue {
    name: BString,
    value: Vec<u8>,
    hash: u64,
}

/// A recorded variable write.
#[derive(Clone, Debug)]
pub struct VarEvent {
    /// Execution sequence number supplied by the evaluator.
    pub seq: u64,
    /// Operation that changed the variable.
    pub op: VarOp,
    /// Depth of the scope in which the write occurred.
    pub scope_depth: u32,
    /// Stable identity of the scope for this session.
    pub scope_id: u64,
    /// Directory whose variable scope changed, when the write is directory-scoped.
    pub binding_dir: Option<DirId>,
    /// Value before the write, or absence.
    pub old_value: Option<ValuePreview>,
    /// Value after the write, or absence.
    pub new_value: Option<ValuePreview>,
    /// Call stack at the write.
    pub backtrace: Backtrace,
}

/// Values and position captured by the evaluator at a variable write.
pub struct VarWrite<'a> {
    /// Execution sequence number.
    pub seq: u64,
    /// Operation that changed the variable.
    pub op: VarOp,
    /// Depth of the destination scope.
    pub scope_depth: u32,
    /// Identity of the destination scope, unique for the session.
    pub scope_id: u64,
    /// Value before the write, or absence.
    pub old_value: Option<&'a [u8]>,
    /// Value after the write, or absence.
    pub new_value: Option<&'a [u8]>,
    /// Call stack at the write.
    pub backtrace: &'a Backtrace,
}

#[derive(Clone, Debug, Default)]
struct History {
    events: VecDeque<(VarEvent, usize)>,
    dropped: u32,
}

/// Variable histories for a single evaluation session.
#[derive(Clone, Debug, Default)]
pub struct VarLedger {
    level: LedgerLevel,
    events: BTreeMap<BString, History>,
    retained: usize,
    max_events: usize,
    incomplete: bool,
    bytes: usize,
    recent: Vec<RecentValue>,
}

impl VarLedger {
    /// Start recording with the session's default total event limit.
    #[must_use]
    pub fn new(level: LedgerLevel) -> Self {
        Self::with_event_limit(level, MAX_EVENTS)
    }

    /// Start recording with a lower total limit on retained events.
    #[must_use]
    pub fn with_event_limit(mut level: LedgerLevel, limit: usize) -> Self {
        let mut bytes = 0usize;
        let mut incomplete = false;
        if let LedgerLevel::Names(names) = &mut level {
            names.retain(|name| {
                let cost = HISTORY_BYTES.saturating_add(name.len());
                if bytes.saturating_add(cost) > MAX_BYTES / 4 {
                    incomplete = true;
                    return false;
                }
                bytes += cost;
                true
            });
        }
        Self {
            level,
            max_events: limit.min(MAX_EVENTS),
            bytes,
            incomplete,
            ..Self::default()
        }
    }

    /// Record one write. Pass the values observed at the mutation point.
    pub fn record(&mut self, name: &[u8], write: VarWrite<'_>) {
        self.record_at(name, write, None, None);
    }

    pub(crate) fn record_at(
        &mut self,
        name: &[u8],
        write: VarWrite<'_>,
        binding_dir: Option<DirId>,
        previous_append: Option<u64>,
    ) {
        let cap = match &self.level {
            LedgerLevel::Off => return,
            LedgerLevel::Names(names) if names.contains(name) => MAX_HISTORY,
            LedgerLevel::Names(_) => return,
            LedgerLevel::Full { per_name_cap } => (*per_name_cap as usize).min(MAX_HISTORY),
        };
        if cap == 0 || self.max_events == 0 {
            self.incomplete = true;
            return;
        }
        let event_bytes = write
            .backtrace
            .frames()
            .fold(EVENT_BYTES, |bytes, frame| {
                bytes
                    .saturating_add(96)
                    .saturating_add(frame.file.len())
                    .saturating_add(frame.name.as_ref().map_or(0, |name| name.len()))
            })
            .saturating_add(
                write
                    .old_value
                    .map_or(0, |value| value.len().min(PREVIEW_BYTES)),
            )
            .saturating_add(
                write
                    .new_value
                    .map_or(0, |value| value.len().min(PREVIEW_BYTES)),
            );

        if !self.events.contains_key(name) {
            let key_bytes = HISTORY_BYTES.saturating_add(name.len());
            if self.events.len() >= MAX_EVENTS || self.bytes.saturating_add(key_bytes) > MAX_BYTES {
                self.incomplete = true;
                return;
            }
            self.bytes += key_bytes;
            self.events.insert(
                name.into(),
                History {
                    events: VecDeque::with_capacity(1),
                    dropped: 0,
                },
            );
        }
        let Some(history) = self.events.get_mut(name) else {
            return;
        };
        if event_bytes > MAX_BYTES {
            history.dropped = history.dropped.saturating_add(1);
            self.incomplete = true;
            return;
        }
        // Read the hash before eviction, including when only one event fits.
        let prior_hash = previous_append.and_then(|seq| {
            let last = &history.events.back()?.0;
            let preview = last.new_value.as_ref()?;
            (last.seq == seq
                && seq < write.seq
                && last.scope_id == write.scope_id
                && preview.len == write.old_value?.len())
            .then_some(preview.hash)
        });
        while history.events.len() >= cap
            || self.retained >= self.max_events
            || self.bytes.saturating_add(event_bytes) > MAX_BYTES
        {
            history.dropped = history.dropped.saturating_add(1);
            self.incomplete = true;
            let Some((_, bytes)) = history.events.pop_front() else {
                history.events.shrink_to_fit();
                return;
            };
            self.retained -= 1;
            self.bytes -= bytes;
        }
        if history.events.capacity() > 2 * (history.events.len() + 1) {
            history.events.shrink_to_fit();
        }
        self.retained += 1;
        self.bytes += event_bytes;
        let (old_value, new_value) = match (prior_hash, write.old_value, write.new_value) {
            (Some(hash), Some(old), Some(new)) if let Some(suffix) = new.get(old.len()..) => (
                Some(ValuePreview::with_hash(old, hash)),
                Some(ValuePreview::with_hash(new, continue_hash(hash, suffix))),
            ),
            _ => self.previews(name, write.old_value, write.new_value),
        };
        let Some(history) = self.events.get_mut(name) else {
            return;
        };
        history.events.push_back((
            VarEvent {
                seq: write.seq,
                op: write.op,
                scope_depth: write.scope_depth,
                scope_id: write.scope_id,
                binding_dir,
                old_value,
                new_value,
                backtrace: write.backtrace.clone(),
            },
            event_bytes,
        ));
    }

    /// Make the previews of one write. Keep the new value of `name` for a later
    /// append.
    fn previews(
        &mut self,
        name: &[u8],
        old: Option<&[u8]>,
        new: Option<&[u8]>,
    ) -> (Option<ValuePreview>, Option<ValuePreview>) {
        let recent = self.take_recent(name, old);
        let old_hash = old.map(|old| recent.as_ref().map_or_else(|| value_hash(old), |r| r.hash));
        let appended = old.zip(new).and_then(|(old, new)| appended_bytes(old, new));
        let new_hash = match (appended, old_hash) {
            (Some(suffix), Some(hash)) => Some(continue_hash(hash, suffix)),
            _ => new.map(value_hash),
        };
        if let (Some(new), Some(hash)) = (new, new_hash) {
            self.remember(name, recent, new, appended, hash);
        }
        (
            old.zip(old_hash)
                .map(|(old, hash)| ValuePreview::with_hash(old, hash)),
            new.zip(new_hash)
                .map(|(new, hash)| ValuePreview::with_hash(new, hash)),
        )
    }

    /// Take the kept value of `name`. Return it only if it is still `old`.
    fn take_recent(&mut self, name: &[u8], old: Option<&[u8]>) -> Option<RecentValue> {
        let index = self.recent.iter().position(|recent| recent.name == name)?;
        Some(self.recent.remove(index)).filter(|recent| old == Some(recent.value.as_slice()))
    }

    /// Keep `new`, the value of `name` with the hash `hash`. `recent` is the kept old
    /// value, and `appended` is the part of `new` after the old value.
    fn remember(
        &mut self,
        name: &[u8],
        recent: Option<RecentValue>,
        new: &[u8],
        appended: Option<&[u8]>,
        hash: u64,
    ) {
        if new.len() > MAX_BYTES / RECENT_NAMES {
            return;
        }
        let kept = match (recent, appended) {
            (Some(mut kept), Some(suffix)) => {
                kept.value.extend_from_slice(suffix);
                kept.hash = hash;
                kept
            }
            _ => RecentValue {
                name: name.into(),
                value: new.to_vec(),
                hash,
            },
        };
        if self.recent.len() >= RECENT_NAMES {
            self.recent.remove(0);
        }
        self.recent.push(kept);
    }

    /// Iterate over one variable's retained events, oldest first.
    pub fn history(&self, name: &[u8]) -> impl DoubleEndedIterator<Item = &VarEvent> {
        self.events
            .get(name)
            .into_iter()
            .flat_map(|history| history.events.iter().map(|(event, _)| event))
    }

    /// Get the number of discarded writes for a recorded variable name.
    #[must_use]
    pub fn dropped(&self, name: &[u8]) -> u32 {
        self.events.get(name).map_or(0, |history| history.dropped)
    }

    /// Iterate over the recorded names in byte order.
    pub fn names(&self) -> impl ExactSizeIterator<Item = &BString> {
        self.events.keys()
    }

    /// Return whether an event was discarded because a limit was reached.
    #[must_use]
    pub fn is_incomplete(&self) -> bool {
        self.incomplete
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(ledger: &mut VarLedger, name: &[u8], seq: u64) {
        ledger.record(
            name,
            VarWrite {
                seq,
                op: VarOp::Set,
                scope_depth: 0,
                scope_id: 0,
                old_value: None,
                new_value: Some(b"value"),
                backtrace: &Backtrace::default(),
            },
        );
    }

    #[test]
    fn appends_keep_full_hashes_at_a_one_event_limit_and_after_a_missed_write() {
        let mut ledger = VarLedger::new(LedgerLevel::Full { per_name_cap: 1 });
        let bt = Backtrace::default();
        let mut value = vec![b'a'; PREVIEW_BYTES + 50];
        for (seq, previous) in [(1, None), (2, Some(1)), (4, Some(3)), (5, Some(4))] {
            if seq == 4 {
                value[PREVIEW_BYTES + 10] = b'b';
            }
            let old_len = value.len();
            value.extend_from_slice(b";append");
            ledger.record_at(
                b"L",
                VarWrite {
                    seq,
                    op: VarOp::Set,
                    scope_depth: 1,
                    scope_id: 1,
                    old_value: value.get(..old_len),
                    new_value: Some(&value),
                    backtrace: &bt,
                },
                None,
                previous,
            );
            let entry = ledger.history(b"L").next_back().unwrap();
            assert!(entry.old_value.as_ref().unwrap().matches(&value[..old_len]));
            assert!(entry.new_value.as_ref().unwrap().matches(&value));
        }
    }

    #[test]
    fn each_preview_hash_covers_the_full_value() {
        let long = vec![b'x'; PREVIEW_BYTES * 2];
        let mut grown = long.clone();
        grown.extend_from_slice(b";tail");
        let mut changed = grown.clone();
        if let Some(byte) = changed.get_mut(PREVIEW_BYTES + 10) {
            *byte = b'y';
        }
        type Write<'a> = (&'a [u8], Option<&'a [u8]>, Option<&'a [u8]>);
        let writes: [Write<'_>; 6] = [
            (b"L", None, Some(&long)),
            (b"L", Some(&long), Some(&grown)),
            (b"M", None, Some(b"other")),
            (b"L", Some(&grown), Some(&grown)),
            (b"L", Some(&changed), Some(&grown)),
            (b"L", Some(&grown), None),
        ];
        let mut ledger = VarLedger::new(LedgerLevel::Full { per_name_cap: 64 });
        let backtrace = Backtrace::default();
        for (seq, (name, old_value, new_value)) in (0u64..).zip(writes) {
            ledger.record(
                name,
                VarWrite {
                    seq,
                    op: VarOp::Set,
                    scope_depth: 0,
                    scope_id: 0,
                    old_value,
                    new_value,
                    backtrace: &backtrace,
                },
            );
        }
        let mut checked = 0;
        for (seq, (name, old_value, new_value)) in (0u64..).zip(writes) {
            let event = ledger.history(name).find(|event| event.seq == seq);
            let Some(event) = event else {
                panic!("missing event {seq}");
            };
            for (preview, value) in [(&event.old_value, old_value), (&event.new_value, new_value)] {
                assert_eq!(
                    preview.as_ref().map(|preview| (preview.len, preview.hash)),
                    value.map(|value| (value.len(), value_hash(value))),
                    "event {seq}"
                );
                checked += usize::from(value.is_some());
            }
        }
        assert_eq!(checked, 9);
    }

    #[test]
    fn retains_the_latest_events_for_each_name() {
        let mut ledger = VarLedger::new(LedgerLevel::Full { per_name_cap: 2 });
        set(&mut ledger, b"Z", 1);
        set(&mut ledger, b"A", 2);
        set(&mut ledger, b"Z", 3);
        set(&mut ledger, b"Z", 4);
        assert_eq!(
            ledger
                .names()
                .map(|name| name.as_slice())
                .collect::<Vec<_>>(),
            [b"A".as_slice(), b"Z".as_slice()]
        );
        assert_eq!(
            ledger
                .history(b"Z")
                .map(|event| event.seq)
                .collect::<Vec<_>>(),
            [3, 4]
        );
        assert_eq!(ledger.history(b"A").next().map(|event| event.seq), Some(2));
        assert!(ledger.is_incomplete());
    }

    #[test]
    fn filters_names_and_keeps_recording_at_the_total_limit() {
        let names = [BString::from("Z")].into_iter().collect();
        let mut ledger = VarLedger::with_event_limit(LedgerLevel::Names(names), 2);
        set(&mut ledger, b"A", 1);
        set(&mut ledger, b"Z", 2);
        set(&mut ledger, b"Z", 3);
        assert!(!ledger.is_incomplete());
        set(&mut ledger, b"Z", 4);
        assert_eq!(
            ledger
                .history(b"Z")
                .map(|event| event.seq)
                .collect::<Vec<_>>(),
            [3, 4]
        );
        assert!(ledger.history(b"A").next().is_none());
        assert_eq!(ledger.dropped(b"Z"), 1);
        assert!(ledger.is_incomplete());
    }

    #[test]
    fn off_and_zero_capacity_keep_no_history() {
        let mut off = VarLedger::default();
        set(&mut off, b"A", 1);
        assert_eq!(off.names().len(), 0);
        assert!(!off.is_incomplete());

        let mut zero = VarLedger::new(LedgerLevel::Full { per_name_cap: 0 });
        set(&mut zero, b"A", 1);
        assert_eq!(zero.names().len(), 0);
        assert!(zero.is_incomplete());
    }

    #[test]
    fn keeps_raw_value_prefix_and_distinguishes_empty_from_unset() {
        let mut ledger = VarLedger::new(LedgerLevel::Full { per_name_cap: 4 });
        let mut bytes = vec![0xff; PREVIEW_BYTES];
        bytes.push(1);
        let backtrace = Backtrace::default();
        let mut record = |seq, op, old_value: Option<&[u8]>, new_value: Option<&[u8]>| {
            ledger.record(
                b"A",
                VarWrite {
                    seq,
                    op,
                    scope_depth: 3,
                    scope_id: 11,
                    old_value,
                    new_value,
                    backtrace: &backtrace,
                },
            );
        };
        record(1, VarOp::Set, None, Some(&bytes));
        bytes.pop();
        bytes.push(2);
        record(2, VarOp::Set, Some(b"old"), Some(&bytes));
        record(3, VarOp::CacheSet, None, Some(b""));
        record(4, VarOp::ParentScope, Some(b""), None);

        let events: Vec<_> = ledger.history(b"A").collect();
        let previews: Vec<_> = events
            .iter()
            .filter_map(|event| event.new_value.as_ref())
            .collect();
        let [first, second, empty] = previews.as_slice() else {
            assert_eq!(previews.len(), 3);
            return;
        };
        assert_eq!(first.prefix.as_slice(), &[0xff; PREVIEW_BYTES]);
        assert_eq!(first.prefix, second.prefix);
        assert_eq!(first.len, PREVIEW_BYTES + 1);
        assert_ne!(first.hash, second.hash);
        assert!(empty.prefix.is_empty());
        assert_eq!(events.last().map(|event| event.scope_depth), Some(3));
        assert_eq!(events.last().map(|event| event.scope_id), Some(11));
        assert_eq!(
            events
                .get(1)
                .and_then(|event| event.old_value.as_ref())
                .map(|value| value.prefix.as_slice()),
            Some(b"old".as_slice())
        );
        assert!(events.last().is_some_and(|event| event.new_value.is_none()));
    }
}
