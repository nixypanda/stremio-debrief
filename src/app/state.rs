use super::*;

#[derive(Default)]
pub(super) struct Slot {
    pub(super) entry: Option<TorrentEntry>,
    pub(super) readers: u32,
    pub(super) pending: u32,
    pub(super) live_access: Option<Timestamp>,
    pub(super) direct_access: Option<Timestamp>,
    pub(super) ensure: Option<Arc<Ensure>>,
    pub(super) eviction: Option<Arc<Notify>>,
    pub(super) phase: SlotPhase,
    pub(super) files: HashMap<FileIdx, u32>,
}

#[derive(Default)]
pub(super) enum SlotPhase {
    #[default]
    Unknown,
    Verifying(TorrentLayout),
    Ready(TorrentLayout),
}

impl SlotPhase {
    pub(super) fn layout(&self) -> Option<&TorrentLayout> {
        match self {
            Self::Unknown => None,
            Self::Verifying(layout) | Self::Ready(layout) => Some(layout),
        }
    }

    pub(super) fn phase(&self) -> Option<TorrentPhase> {
        match self {
            Self::Unknown => None,
            Self::Verifying(_) => Some(TorrentPhase::Verifying),
            Self::Ready(_) => Some(TorrentPhase::Ready),
        }
    }
}

impl Slot {
    pub(super) fn tracked(&self) -> bool {
        self.entry.is_some()
            || self.ensure.is_some()
            || self.eviction.is_some()
            || self.readers > 0
            || self.pending > 0
    }

    pub(super) fn access(&self) -> Option<Timestamp> {
        self.live_access.max(self.direct_access)
    }

    pub(super) fn release_file(&mut self, idx: FileIdx) {
        if let Some(count) = self.files.get_mut(&idx) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.files.remove(&idx);
            }
        }
    }

    pub(super) fn forget_ready(&mut self) {
        self.phase = SlotPhase::Unknown;
        self.live_access = None;
    }

    pub(super) fn forget_access(&mut self) {
        self.live_access = None;
        self.direct_access = None;
    }

    pub(super) fn is_empty(&self) -> bool {
        !self.tracked()
            && self.live_access.is_none()
            && self.direct_access.is_none()
            && matches!(self.phase, SlotPhase::Unknown)
            && self.files.is_empty()
    }
}

#[derive(Default)]
pub(super) struct LiveState {
    pub(super) slots: HashMap<InfoHash, Slot>,
    pub(super) order: Vec<InfoHash>,
    pub(super) prefetch_generation: u64,
    pub(super) prefetch: Option<Prefetch>,
}

impl LiveState {
    pub(super) fn slot(&self, hash: InfoHash) -> Option<&Slot> {
        self.slots.get(&hash)
    }

    pub(super) fn slot_mut(&mut self, hash: InfoHash) -> &mut Slot {
        self.slots.entry(hash).or_default()
    }

    pub(super) fn entry(&self, hash: InfoHash) -> Option<&TorrentEntry> {
        self.slot(hash)?.entry.as_ref()
    }

    pub(super) fn entries(&self) -> impl Iterator<Item = &TorrentEntry> {
        self.slots.values().filter_map(|slot| slot.entry.as_ref())
    }

    pub(super) fn paused(&self, hash: InfoHash) -> bool {
        self.entry(hash)
            .is_some_and(|entry| entry.run() == RunState::Paused)
    }

    pub(super) fn busy(&self, hash: InfoHash) -> bool {
        self.slot(hash)
            .is_some_and(|slot| slot.readers > 0 || slot.pending > 0)
    }

    pub(super) fn tracked(&self, hash: InfoHash) -> bool {
        self.slot(hash).is_some_and(Slot::tracked)
    }

    pub(super) fn access(&self, hash: InfoHash) -> Option<Timestamp> {
        self.slot(hash).and_then(Slot::access)
    }
}

pub(super) struct Ensure {
    pub(super) tx: watch::Sender<Option<EnsureOutcome>>,
    pub(super) live: Arc<Mutex<LiveState>>,
    pub(super) hash: InfoHash,
}

pub(super) type EnsureOutcome = Result<Ready, EnsureFailure>;

#[derive(Clone, Debug)]
pub(super) enum EnsureFailure {
    Backend(BackendError),
    MetadataTimeout,
    Io {
        kind: std::io::ErrorKind,
        message: String,
    },
}

#[derive(Clone)]
pub(super) struct Ready {
    pub(super) reference: BackendRef,
    pub(super) layout: TorrentLayout,
}

impl Ensure {
    pub(super) fn new(live: Arc<Mutex<LiveState>>, hash: InfoHash) -> Arc<Self> {
        let (tx, _) = watch::channel::<Option<EnsureOutcome>>(None);
        Arc::new(Self { tx, live, hash })
    }

    pub(super) fn subscribe(&self) -> watch::Receiver<Option<EnsureOutcome>> {
        self.tx.subscribe()
    }

    pub(super) fn finish(&self, outcome: EnsureOutcome) {
        self.release();
        self.tx.send_replace(Some(outcome));
    }

    pub(super) fn release(&self) {
        let mut state = lock(&self.live);
        if state
            .slot(self.hash)
            .and_then(|slot| slot.ensure.as_ref())
            .is_some_and(|current| std::ptr::eq(current.as_ref(), self))
        {
            state.slot_mut(self.hash).ensure = None;
        }
    }
}

impl Drop for Ensure {
    fn drop(&mut self) {
        self.release();
        if self.tx.borrow().is_none() {
            self.tx.send_replace(Some(Err(EnsureFailure::Backend(
                BackendError::Unavailable("ensure cancelled".to_string()),
            ))));
        }
    }
}

pub(super) enum Lease {
    Read(FileIdx),
    Direct,
    Pending,
}

pub(super) struct LeaseGuard {
    pub(super) live: Arc<Mutex<LiveState>>,
    pub(super) hash: InfoHash,
    pub(super) lease: Lease,
}

impl LeaseGuard {
    pub(super) fn read(live: Arc<Mutex<LiveState>>, key: FileKey) -> Self {
        {
            let mut state = lock(&live);
            let slot = state.slot_mut(key.hash);
            slot.readers += 1;
            *slot.files.entry(key.idx).or_insert(0) += 1;
        }
        Self {
            live,
            hash: key.hash,
            lease: Lease::Read(key.idx),
        }
    }

    pub(super) fn direct_reserved(live: Arc<Mutex<LiveState>>, hash: InfoHash) -> Self {
        Self {
            live,
            hash,
            lease: Lease::Direct,
        }
    }

    pub(super) fn pending_reserved(live: Arc<Mutex<LiveState>>, hash: InfoHash) -> Self {
        Self {
            live,
            hash,
            lease: Lease::Pending,
        }
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        let stamp = now();
        let mut state = lock(&self.live);
        let slot = state.slot_mut(self.hash);
        match self.lease {
            Lease::Read(idx) => {
                slot.readers = slot.readers.saturating_sub(1);
                slot.release_file(idx);
                slot.live_access = Some(stamp);
            }
            Lease::Direct => {
                slot.readers = slot.readers.saturating_sub(1);
                slot.direct_access = Some(stamp);
            }
            Lease::Pending => slot.pending = slot.pending.saturating_sub(1),
        }
    }
}

pub(super) struct EvictionGate {
    pub(super) live: Arc<Mutex<LiveState>>,
    pub(super) hash: InfoHash,
    pub(super) gate: Arc<Notify>,
}

impl EvictionGate {
    pub(super) fn close(live: Arc<Mutex<LiveState>>, hash: InfoHash) -> Option<Self> {
        let gate = {
            let mut state = lock(&live);
            if state.slot(hash).is_some_and(|slot| {
                slot.eviction.is_some()
                    || slot.ensure.is_some()
                    || slot.readers > 0
                    || slot.pending > 0
            }) {
                return None;
            }
            let gate = Arc::new(Notify::new());
            state.slot_mut(hash).eviction = Some(gate.clone());
            gate
        };
        Some(Self { live, hash, gate })
    }
}

impl Drop for EvictionGate {
    fn drop(&mut self) {
        if let Some(slot) = lock(&self.live).slots.get_mut(&self.hash) {
            slot.eviction = None;
        }
        self.gate.notify_waiters();
    }
}

pub(super) fn lock(live: &Mutex<LiveState>) -> std::sync::MutexGuard<'_, LiveState> {
    live.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn now() -> Timestamp {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0);
    Timestamp::from_millis(i64::try_from(millis).unwrap_or(i64::MAX))
}

pub(super) fn entries_snapshot(state: &LiveState) -> Vec<TorrentEntry> {
    let mut seen = HashSet::new();
    let mut entries = Vec::with_capacity(state.slots.len());
    for hash in &state.order {
        if seen.insert(*hash)
            && let Some(entry) = state.entry(*hash)
        {
            entries.push(entry.clone());
        }
    }
    let mut leftover: Vec<InfoHash> = state
        .entries()
        .map(TorrentEntry::hash)
        .filter(|hash| !seen.contains(hash))
        .collect();
    leftover.sort();
    entries.extend(
        leftover
            .into_iter()
            .filter_map(|hash| state.entry(hash).cloned()),
    );
    entries
}

pub(super) fn live_snapshot(state: &LiveState) -> Live {
    let mut live = Live::default();
    for (hash, slot) in &state.slots {
        if slot.readers > 0 {
            live.readers.insert(*hash, slot.readers);
        }
        if slot.pending > 0 {
            live.pending.insert(*hash, slot.pending);
        }
        if let Some(stamp) = slot.live_access {
            live.live_access.insert(*hash, stamp);
        }
        if let Some(stamp) = slot.direct_access {
            live.direct_access.insert(*hash, stamp);
        }
        if slot.eviction.is_some() {
            live.evicting.insert(*hash);
        }
    }
    live
}

pub(super) fn protect(state: &LiveState) -> Protected {
    match &state.prefetch {
        None => Protected::empty(),
        Some(prefetch) => Protected::from_cursor(prefetch.cursor(), prefetch.window()),
    }
}

pub(super) fn put_entry(state: &mut LiveState, entry: TorrentEntry) {
    let hash = entry.hash();
    if !state.order.contains(&hash) {
        state.order.push(hash);
    }
    state.slot_mut(hash).entry = Some(entry);
}
