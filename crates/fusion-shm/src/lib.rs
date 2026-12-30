//! Real shared-memory image slots for the FusionDesk data plane.
//!
//! A slot is a named OS shared-memory object laid out as
//! `[ShmImageHeader][pixels...]`. The producer creates it, publishes the
//! name over the IPC control channel, and consumers open the same name —
//! pixels never cross the control channel and are never copied through a
//! temp file or Base64.
//!
//! Three mechanisms keep slots from leaking or tearing:
//!
//! * **Refcount** — `header.ref_count` is manipulated atomically through the
//!   mapping itself, so it works across processes. The slot may be destroyed
//!   when it reaches zero.
//! * **Leases** — a consumer holds a [`Lease`] with an expiry; if it crashes
//!   without releasing, [`LeaseRegistry::sweep_expired`] decrements the
//!   refcount on its behalf.
//! * **Sequence** — a seqlock-style counter in the header: odd while the
//!   writer is mid-frame, even when stable. Readers validate with
//!   [`ShmSlot::read_frame`] and retry instead of showing a torn frame.

mod sys;

use fusion_proto::ShmImageHeader;
use std::collections::HashMap;
use std::sync::atomic::{fence, AtomicU32, AtomicU64, Ordering};

/// Sanity cap for a slot read back from a header written by another process:
/// an 8K BGRA frame is ~132 MiB, so anything past this is a corrupt header,
/// not a real image.
pub const MAX_SLOT_LEN: usize = 512 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShmError {
    /// Name must be 1..=64 chars of `[A-Za-z0-9._-]` (a single leading `/`
    /// is accepted and stripped). Keep it <= 30 chars for macOS.
    InvalidName(String),
    AlreadyExists(String),
    NotFound(String),
    /// Header read from an existing slot does not describe a sane image.
    CorruptHeader {
        width: u32,
        height: u32,
        stride: u32,
    },
    /// Only the creating handle may destroy (unlink) a slot.
    NotOwner(String),
    UnsupportedPlatform,
    Os {
        op: &'static str,
        code: i32,
    },
}

impl std::fmt::Display for ShmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ShmError::InvalidName(n) => write!(f, "invalid shm slot name: {n:?}"),
            ShmError::AlreadyExists(n) => write!(f, "shm slot already exists: {n}"),
            ShmError::NotFound(n) => write!(f, "shm slot not found: {n}"),
            ShmError::CorruptHeader {
                width,
                height,
                stride,
            } => {
                write!(f, "corrupt shm header: {width}x{height} stride {stride}")
            }
            ShmError::NotOwner(n) => write!(f, "only the creator may destroy shm slot: {n}"),
            ShmError::UnsupportedPlatform => {
                write!(f, "shared memory unsupported on this platform")
            }
            ShmError::Os { op, code } => write!(f, "{op} failed: OS error {code}"),
        }
    }
}
impl std::error::Error for ShmError {}

/// Collision-proof slot name: embeds the process id plus a per-process
/// counter, so a crashed producer's leftover slot can never be mistaken for
/// a new one and two producers never pick the same name. `base` is truncated
/// to keep the whole name within macOS's 31-char shm limit.
pub fn unique_slot_name(base: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let base: String = base
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(8)
        .collect();
    if base.is_empty() {
        format!("fusiondesk-{}-{n}", std::process::id())
    } else {
        format!("fd-{base}-{}-{n}", std::process::id())
    }
}

fn normalize_name(name: &str) -> Result<String, ShmError> {
    let logical = name.strip_prefix('/').unwrap_or(name);
    let valid = !logical.is_empty()
        && logical.len() <= 64
        && logical
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if valid {
        Ok(logical.to_string())
    } else {
        Err(ShmError::InvalidName(name.to_string()))
    }
}

/// Wall-clock milliseconds since the Unix epoch, for lease deadlines.
pub fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// One handle on a shared-memory image slot. Dropping the handle unmaps it;
/// it does **not** unlink the name — call [`ShmSlot::destroy`] (creator only)
/// when the refcount reaches zero, so a consumer that has not opened the
/// slot yet is never cut off by the producer dropping its handle early.
pub struct ShmSlot {
    name: String,
    mapping: sys::Mapping,
    owner: bool,
}

// The mapping is shared memory by design; header fields that change after
// publication (ref_count, sequence, lease expiry) are only touched through
// atomics, and pixel access follows the seqlock protocol.
unsafe impl Send for ShmSlot {}
unsafe impl Sync for ShmSlot {}

impl std::fmt::Debug for ShmSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShmSlot")
            .field("name", &self.name)
            .field("len", &self.mapping.len)
            .field("owner", &self.owner)
            .field("ref_count", &self.ref_count())
            .field("sequence", &self.sequence())
            .finish()
    }
}

impl ShmSlot {
    /// Create a new slot and write `header` into it. Fails with
    /// [`ShmError::AlreadyExists`] if the name is taken — use
    /// [`unique_slot_name`] to avoid collisions. The header's `ref_count`
    /// is stored as given (`ShmImageHeader::new` sets it to 1, the
    /// creator's reference).
    pub fn create(name: &str, header: ShmImageHeader) -> Result<Self, ShmError> {
        let logical = normalize_name(name)?;
        let len = header.slot_len();
        if len > MAX_SLOT_LEN || header.width == 0 || header.height == 0 {
            return Err(ShmError::CorruptHeader {
                width: header.width,
                height: header.height,
                stride: header.stride,
            });
        }
        let mapping = sys::create_mapping(&logical, len)?;
        // Fresh POSIX shm / file-mapping memory is zero-filled; write the
        // header before publishing the name so openers never see a blank one.
        unsafe { std::ptr::write(mapping.ptr as *mut ShmImageHeader, header) };
        Ok(Self {
            name: logical,
            mapping,
            owner: true,
        })
    }

    /// Open an existing slot by name. The header is read first to learn the
    /// slot size, then the full slot is mapped. Opening does **not** change
    /// the refcount; call [`ShmSlot::add_ref`] to claim a reference (or hand
    /// the slot to a [`LeaseRegistry`], which does it for you).
    pub fn open(name: &str) -> Result<Self, ShmError> {
        let logical = normalize_name(name)?;
        let header_len = std::mem::size_of::<ShmImageHeader>();
        let probe = sys::open_mapping(&logical, header_len)?;
        let header = unsafe { std::ptr::read(probe.ptr as *const ShmImageHeader) };
        drop(probe);
        let len = header.slot_len();
        if header.width == 0
            || header.height == 0
            || header.stride < header.width
            || len <= header_len
            || len > MAX_SLOT_LEN
        {
            return Err(ShmError::CorruptHeader {
                width: header.width,
                height: header.height,
                stride: header.stride,
            });
        }
        let mapping = sys::open_mapping(&logical, len)?;
        Ok(Self {
            name: logical,
            mapping,
            owner: false,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Total mapped bytes: header + pixels.
    pub fn len(&self) -> usize {
        self.mapping.len
    }

    pub fn is_empty(&self) -> bool {
        self.mapping.len == 0
    }

    pub fn is_owner(&self) -> bool {
        self.owner
    }

    fn header_ptr(&self) -> *mut ShmImageHeader {
        self.mapping.ptr as *mut ShmImageHeader
    }

    /// The shared header. Fields that change after publication
    /// (`ref_count`, `sequence`, `lease_expiry_unix_ms`) must be read via
    /// the atomic accessors, not through this reference, when another
    /// process may be writing them.
    pub fn header(&self) -> &ShmImageHeader {
        unsafe { &*self.header_ptr() }
    }

    pub fn header_mut(&mut self) -> &mut ShmImageHeader {
        unsafe { &mut *self.header_ptr() }
    }

    /// Pixel bytes after the header (`stride * height` of them).
    pub fn pixels(&self) -> &[u8] {
        let offset = std::mem::size_of::<ShmImageHeader>();
        unsafe {
            std::slice::from_raw_parts(self.mapping.ptr.add(offset), self.mapping.len - offset)
        }
    }

    pub fn pixels_mut(&mut self) -> &mut [u8] {
        let offset = std::mem::size_of::<ShmImageHeader>();
        unsafe {
            std::slice::from_raw_parts_mut(self.mapping.ptr.add(offset), self.mapping.len - offset)
        }
    }

    // -- refcount (atomic, in shared memory) -------------------------------

    fn ref_count_atomic(&self) -> &AtomicU32 {
        // AtomicU32 is layout-identical to u32; the field is 4-byte aligned
        // inside the repr(C) header at a page-aligned mapping base.
        unsafe { &*(std::ptr::addr_of!((*self.header_ptr()).ref_count) as *const AtomicU32) }
    }

    pub fn ref_count(&self) -> u32 {
        self.ref_count_atomic().load(Ordering::Acquire)
    }

    /// Claim a reference; returns the new count.
    pub fn add_ref(&self) -> u32 {
        self.ref_count_atomic().fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Drop a reference; returns the new count. Saturates at zero instead of
    /// wrapping, so a double-release bug cannot resurrect a dead slot.
    /// A return of 0 means the slot is destroyable.
    pub fn release_ref(&self) -> u32 {
        let atomic = self.ref_count_atomic();
        let mut current = atomic.load(Ordering::Acquire);
        loop {
            if current == 0 {
                return 0;
            }
            match atomic.compare_exchange_weak(
                current,
                current - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return current - 1,
                Err(actual) => current = actual,
            }
        }
    }

    // -- sequence (seqlock frame counter) ----------------------------------

    fn sequence_atomic(&self) -> &AtomicU64 {
        unsafe { &*(std::ptr::addr_of!((*self.header_ptr()).sequence) as *const AtomicU64) }
    }

    pub fn sequence(&self) -> u64 {
        self.sequence_atomic().load(Ordering::Acquire)
    }

    /// Mark a frame write as in progress (sequence becomes odd). Pair every
    /// call with [`ShmSlot::end_write`]; a single writer per slot is assumed.
    pub fn begin_write(&self) -> u64 {
        let seq = self.sequence_atomic().fetch_add(1, Ordering::AcqRel) + 1;
        debug_assert!(seq % 2 == 1, "begin_write on an already-odd sequence {seq}");
        fence(Ordering::SeqCst);
        seq
    }

    /// Mark the frame complete and stable (sequence becomes even).
    pub fn end_write(&self) -> u64 {
        fence(Ordering::SeqCst);
        let seq = self.sequence_atomic().fetch_add(1, Ordering::AcqRel) + 1;
        debug_assert!(
            seq % 2 == 0,
            "end_write without begin_write (sequence {seq})"
        );
        seq
    }

    /// Reader validation: true iff the frame that had sequence
    /// `seq_before` is still the current, complete frame.
    pub fn frame_is_stable(&self, seq_before: u64) -> bool {
        seq_before % 2 == 0 && self.sequence() == seq_before
    }

    /// Run `read` over the pixels only if no write is in progress, and
    /// return `None` if the frame changed underneath the read (torn frame —
    /// caller should retry). This is the reader half of the seqlock.
    pub fn read_frame<R>(&self, read: impl FnOnce(&[u8]) -> R) -> Option<R> {
        let before = self.sequence();
        if before % 2 == 1 {
            return None;
        }
        let result = read(self.pixels());
        fence(Ordering::Acquire);
        if self.sequence() == before {
            Some(result)
        } else {
            None
        }
    }

    // -- lease expiry (mirrored into the header) ---------------------------

    fn lease_expiry_atomic(&self) -> &AtomicU64 {
        unsafe {
            &*(std::ptr::addr_of!((*self.header_ptr()).lease_expiry_unix_ms) as *const AtomicU64)
        }
    }

    pub fn lease_expiry_unix_ms(&self) -> u64 {
        self.lease_expiry_atomic().load(Ordering::Acquire)
    }

    pub fn set_lease_expiry_unix_ms(&self, expiry_unix_ms: u64) {
        self.lease_expiry_atomic()
            .store(expiry_unix_ms, Ordering::Release);
    }

    // -- destruction ---------------------------------------------------------

    /// Unlink the slot name so no new process can open it. Creator only.
    /// Existing mappings (including this handle) stay valid until dropped.
    /// On Windows this is a no-op: the name dies with the last handle, so
    /// just drop every handle.
    pub fn destroy(&self) -> Result<(), ShmError> {
        if !self.owner {
            return Err(ShmError::NotOwner(self.name.clone()));
        }
        sys::unlink_name(&self.name)
    }

    /// Unlink a slot by name without holding a handle — cleanup for slots
    /// leaked by a crashed producer.
    pub fn unlink(name: &str) -> Result<(), ShmError> {
        sys::unlink_name(&normalize_name(name)?)
    }
}

/// A consumer's time-boxed claim on one slot. While the lease is live the
/// slot's refcount includes the lease's reference; after `expiry_unix_ms`
/// the registry reclaims that reference even if the consumer never released.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lease {
    pub slot_id: u64,
    pub expiry_unix_ms: u64,
}

impl Lease {
    pub fn is_expired(&self, now_unix_ms: u64) -> bool {
        now_unix_ms >= self.expiry_unix_ms
    }
}

/// Outcome of one [`LeaseRegistry::sweep_expired`] pass.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SweepOutcome {
    /// Slots whose lease expired in this pass (reference reclaimed).
    pub expired: Vec<u64>,
    /// Subset of `expired` whose refcount reached zero: safe to destroy.
    pub destroyable: Vec<u64>,
}

struct Entry {
    slot: ShmSlot,
    lease: Option<Lease>,
    destroyable: bool,
}

/// Owns slots and their leases, reclaiming references from expired leases.
///
/// One lease per slot (the header carries a single expiry). Registering a
/// lease claims a fresh reference (`add_ref`); expiry or explicit release
/// drops exactly that reference. When a drop brings the refcount to zero
/// the entry is marked destroyable and can be taken out with
/// [`LeaseRegistry::take_destroyable`] for `destroy()` + drop.
///
/// All times are injected (`now_unix_ms`) so the logic is testable without
/// sleeping; production callers pass [`unix_now_ms`].
#[derive(Default)]
pub struct LeaseRegistry {
    entries: HashMap<u64, Entry>,
    next_id: u64,
}

impl LeaseRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, slot_id: u64) -> Option<&ShmSlot> {
        self.entries.get(&slot_id).map(|e| &e.slot)
    }

    pub fn lease(&self, slot_id: u64) -> Option<Lease> {
        self.entries.get(&slot_id).and_then(|e| e.lease)
    }

    /// Take ownership of `slot` and lease it for `ttl_ms` from `now_unix_ms`.
    /// Claims one reference for the lease and mirrors the expiry into the
    /// shared header so other processes can see it. Returns the slot id.
    pub fn register(&mut self, slot: ShmSlot, ttl_ms: u64, now_unix_ms: u64) -> u64 {
        self.next_id += 1;
        let slot_id = self.next_id;
        slot.add_ref();
        let expiry = now_unix_ms.saturating_add(ttl_ms);
        slot.set_lease_expiry_unix_ms(expiry);
        self.entries.insert(
            slot_id,
            Entry {
                slot,
                lease: Some(Lease {
                    slot_id,
                    expiry_unix_ms: expiry,
                }),
                destroyable: false,
            },
        );
        slot_id
    }

    /// Extend a live lease. Returns false if the slot is unknown or has no
    /// lease (already expired/released — register a fresh one instead).
    pub fn renew(&mut self, slot_id: u64, ttl_ms: u64, now_unix_ms: u64) -> bool {
        match self.entries.get_mut(&slot_id) {
            Some(entry) if entry.lease.is_some() => {
                let expiry = now_unix_ms.saturating_add(ttl_ms);
                entry.lease = Some(Lease {
                    slot_id,
                    expiry_unix_ms: expiry,
                });
                entry.slot.set_lease_expiry_unix_ms(expiry);
                true
            }
            _ => false,
        }
    }

    /// Release a lease early (consumer finished cleanly). Drops the lease's
    /// reference and returns the slot's new refcount, or `None` if there was
    /// no live lease for `slot_id`.
    pub fn release(&mut self, slot_id: u64) -> Option<u32> {
        let entry = self.entries.get_mut(&slot_id)?;
        entry.lease.take()?;
        entry.slot.set_lease_expiry_unix_ms(0);
        let count = entry.slot.release_ref();
        if count == 0 {
            entry.destroyable = true;
        }
        Some(count)
    }

    /// Reclaim every lease expired at `now_unix_ms`: drop its reference and
    /// mark the slot destroyable if that was the last reference.
    pub fn sweep_expired(&mut self, now_unix_ms: u64) -> SweepOutcome {
        let mut outcome = SweepOutcome::default();
        for (slot_id, entry) in self.entries.iter_mut() {
            let expired = entry
                .lease
                .map(|l| l.is_expired(now_unix_ms))
                .unwrap_or(false);
            if expired {
                entry.lease = None;
                entry.slot.set_lease_expiry_unix_ms(0);
                outcome.expired.push(*slot_id);
                if entry.slot.release_ref() == 0 {
                    entry.destroyable = true;
                    outcome.destroyable.push(*slot_id);
                }
            }
        }
        outcome.expired.sort_unstable();
        outcome.destroyable.sort_unstable();
        outcome
    }

    /// Ids of slots whose refcount reached zero and that await destruction.
    pub fn destroyable(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self
            .entries
            .iter()
            .filter(|(_, e)| e.destroyable)
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Remove and return every destroyable slot so the caller can
    /// `destroy()` (unlink) and drop them.
    pub fn take_destroyable(&mut self) -> Vec<ShmSlot> {
        let ids = self.destroyable();
        ids.iter()
            .filter_map(|id| self.entries.remove(id).map(|e| e.slot))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fusion_proto::PixelFormat;

    fn test_header() -> ShmImageHeader {
        ShmImageHeader::new(4, 2, PixelFormat::Bgra8) // stride 16, 32 pixel bytes
    }

    #[test]
    fn create_write_open_read_back() {
        let name = unique_slot_name("test");
        let mut writer = ShmSlot::create(&name, test_header()).unwrap();
        assert!(writer.is_owner());
        assert_eq!(writer.len(), std::mem::size_of::<ShmImageHeader>() + 32);

        let seq = writer.begin_write();
        assert_eq!(seq % 2, 1);
        for (i, b) in writer.pixels_mut().iter_mut().enumerate() {
            *b = i as u8;
        }
        assert_eq!(writer.end_write() % 2, 0);

        // Second handle on the same name sees the same memory.
        let reader = ShmSlot::open(&name).unwrap();
        assert!(!reader.is_owner());
        assert_eq!(reader.header().width, 4);
        assert_eq!(reader.header().height, 2);
        assert_eq!(reader.sequence(), 2);
        let pixels = reader.read_frame(|p| p.to_vec()).expect("stable frame");
        assert_eq!(pixels, (0u8..32).collect::<Vec<_>>());

        writer.destroy().unwrap();
        drop(reader);
        drop(writer);
        // Name is gone after destroy.
        assert!(matches!(ShmSlot::open(&name), Err(ShmError::NotFound(_))));
    }

    #[test]
    fn refcount_across_handles_and_saturates_at_zero() {
        let name = unique_slot_name("refs");
        let creator = ShmSlot::create(&name, test_header()).unwrap();
        assert_eq!(creator.ref_count(), 1);
        let consumer = ShmSlot::open(&name).unwrap();
        assert_eq!(consumer.add_ref(), 2);
        assert_eq!(creator.ref_count(), 2); // visible through the other mapping
        assert_eq!(consumer.release_ref(), 1);
        assert_eq!(creator.release_ref(), 0);
        assert_eq!(creator.release_ref(), 0); // saturates, never wraps
        creator.destroy().unwrap();
    }

    #[test]
    fn duplicate_create_and_missing_open_fail() {
        let name = unique_slot_name("dup");
        let slot = ShmSlot::create(&name, test_header()).unwrap();
        assert!(matches!(
            ShmSlot::create(&name, test_header()),
            Err(ShmError::AlreadyExists(_))
        ));
        let missing = unique_slot_name("nope");
        assert!(matches!(
            ShmSlot::open(&missing),
            Err(ShmError::NotFound(_))
        ));
        assert!(matches!(
            ShmSlot::create("bad/name", test_header()),
            Err(ShmError::InvalidName(_))
        ));
        slot.destroy().unwrap();
    }

    #[test]
    fn non_owner_cannot_destroy() {
        let name = unique_slot_name("own");
        let creator = ShmSlot::create(&name, test_header()).unwrap();
        let consumer = ShmSlot::open(&name).unwrap();
        assert!(matches!(consumer.destroy(), Err(ShmError::NotOwner(_))));
        creator.destroy().unwrap();
    }

    #[test]
    fn sequence_odd_during_write_blocks_readers() {
        let name = unique_slot_name("seq");
        let mut slot = ShmSlot::create(&name, test_header()).unwrap();
        assert_eq!(slot.sequence(), 0);
        assert!(slot.read_frame(|p| p.len()).is_some());

        slot.begin_write();
        assert_eq!(slot.sequence() % 2, 1);
        assert!(slot.read_frame(|p| p.len()).is_none()); // torn-frame guard
        assert!(!slot.frame_is_stable(0)); // stale sequence rejected
        slot.pixels_mut()[0] = 0xAB;
        slot.end_write();

        assert_eq!(slot.sequence(), 2);
        assert!(slot.frame_is_stable(2));
        assert_eq!(slot.read_frame(|p| p[0]), Some(0xAB));
        slot.destroy().unwrap();
    }

    #[test]
    fn lease_expiry_reclaims_reference_and_marks_destroyable() {
        let name = unique_slot_name("lease");
        let slot = ShmSlot::create(&name, test_header()).unwrap();
        let mut registry = LeaseRegistry::new();
        // Lease claims a second reference; expiry mirrored into the header.
        let id = registry.register(slot, 1_000, 10_000);
        assert_eq!(registry.get(id).unwrap().ref_count(), 2);
        assert_eq!(registry.get(id).unwrap().lease_expiry_unix_ms(), 11_000);
        assert_eq!(registry.lease(id).unwrap().expiry_unix_ms, 11_000);

        // Creator drops its own reference; only the lease keeps it alive.
        assert_eq!(registry.get(id).unwrap().release_ref(), 1);

        // Not yet expired: sweep is a no-op.
        assert_eq!(registry.sweep_expired(10_999), SweepOutcome::default());
        assert_eq!(registry.get(id).unwrap().ref_count(), 1);

        // Expired: reference reclaimed, hits zero, marked destroyable.
        let outcome = registry.sweep_expired(11_000);
        assert_eq!(outcome.expired, vec![id]);
        assert_eq!(outcome.destroyable, vec![id]);
        assert_eq!(registry.destroyable(), vec![id]);
        assert_eq!(registry.get(id).unwrap().lease_expiry_unix_ms(), 0);

        let dead = registry.take_destroyable();
        assert_eq!(dead.len(), 1);
        assert!(registry.is_empty());
        dead[0].destroy().unwrap();
    }

    #[test]
    fn lease_renew_and_early_release() {
        let name = unique_slot_name("renew");
        let slot = ShmSlot::create(&name, test_header()).unwrap();
        let mut registry = LeaseRegistry::new();
        let id = registry.register(slot, 100, 0); // expires at 100
        assert!(registry.renew(id, 100, 90)); // now expires at 190
        assert_eq!(registry.sweep_expired(150).expired, Vec::<u64>::new());
        assert_eq!(registry.get(id).unwrap().ref_count(), 2);

        // Early release drops only the lease reference; creator's remains,
        // so the slot is expired-free but NOT destroyable.
        assert_eq!(registry.release(id), Some(1));
        assert_eq!(registry.release(id), None); // no live lease anymore
        assert!(!registry.renew(id, 100, 200));
        assert!(registry.destroyable().is_empty());

        // Expiry with a surviving creator reference: expired, not destroyable.
        let name2 = unique_slot_name("keep");
        let slot2 = ShmSlot::create(&name2, test_header()).unwrap();
        let id2 = registry.register(slot2, 50, 0);
        let outcome = registry.sweep_expired(100);
        assert_eq!(outcome.expired, vec![id2]);
        assert!(outcome.destroyable.is_empty());
        assert_eq!(registry.get(id2).unwrap().ref_count(), 1);

        registry.get(id).unwrap().destroy().unwrap();
        registry.get(id2).unwrap().destroy().unwrap();
    }

    #[test]
    fn unique_names_embed_pid_and_never_repeat() {
        let a = unique_slot_name("cap");
        let b = unique_slot_name("cap");
        assert_ne!(a, b);
        assert!(a.contains(&std::process::id().to_string()), "{a}");
        assert!(a.len() <= 30, "macOS shm name limit: {a}");
        // Leading slash is accepted and normalized away.
        assert_eq!(normalize_name("/fd-x-1").unwrap(), "fd-x-1");
        assert!(normalize_name("").is_err());
        assert!(normalize_name("a/b").is_err());
    }
}
