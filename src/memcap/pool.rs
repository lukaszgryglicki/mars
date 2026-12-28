use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, LazyLock, Mutex, Weak};

static CLOCK: AtomicU64 = AtomicU64::new(1);
static LEDGER: LazyLock<Mutex<Ledger>> = LazyLock::new(Default::default);
static RELEASED: Condvar = Condvar::new();
static HITS: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub resident: u64,
    pub pinned: u64,
    pub frames: u64,
    pub codecs: u64,
    pub conversions: u64,
    pub working: u64,
    pub peak: u64,
    pub hits: u64,
    pub loads: u64,
    pub admitted: u64,
    pub decodes: u64,
    pub decoding: u64,
    pub waits: u64,
    pub peak_workers: u64,
    pub evictions: u64,
    pub workers: u64,
}

impl Stats {
    pub fn total(&self) -> u64 {
        self.resident + self.working + self.frames + self.codecs + self.conversions
    }
}

struct Slot<T: ?Sized> {
    value: Mutex<Option<Arc<T>>>,
    touched: AtomicU64,
}

pub(crate) struct Cached<T: ?Sized> {
    slot: Arc<Slot<T>>,
    bytes: usize,
}

trait Record: Send {
    fn alive(&self) -> bool;
    fn pinned(&self) -> bool;
    fn age(&self) -> u64;
    fn evict(&self) -> bool;
}

struct Stored<T: ?Sized> {
    slot: Weak<Slot<T>>,
    value: Weak<T>,
}

impl<T: Send + Sync + ?Sized> Record for Stored<T> {
    fn alive(&self) -> bool {
        self.value.strong_count() > 0
    }

    fn pinned(&self) -> bool {
        self.value.strong_count() > usize::from(self.slot.strong_count() > 0)
    }

    fn age(&self) -> u64 {
        self.slot.upgrade().map_or(0, |s| s.touched.load(Relaxed))
    }

    fn evict(&self) -> bool {
        if let Some(slot) = self.slot.upgrade() {
            if let Ok(mut guard) = slot.value.try_lock() {
                if guard.as_ref().is_some_and(|v| Arc::strong_count(v) == 1) {
                    guard.take();
                    return true;
                }
            }
        }
        false
    }
}

#[derive(Default)]
struct Ledger {
    entries: Vec<(u64, Box<dyn Record>)>,
    stats: Stats,
    admissions: u32,
}

impl Ledger {
    fn sweep(&mut self) {
        let mut pinned = 0;
        self.entries.retain(|(n, r)| {
            if !r.alive() {
                self.stats.resident -= n;
                return false;
            }
            if r.pinned() { pinned += n; }
            true
        });
        self.stats.pinned = pinned;
    }

    fn room(&mut self, n: u64, limit: u64) {
        self.admissions = self.admissions.wrapping_add(1);
        if self.admissions % 128 == 0 || self.stats.total() + n > limit {
            self.sweep();
        }
        if self.stats.total() + n <= limit { return; }
        self.entries.sort_by_cached_key(|(_, r)| r.age());
        self.entries.retain(|(bytes, r)| {
            if self.stats.total() + n <= limit || r.pinned() || !r.evict() {
                return true;
            }
            self.stats.resident -= bytes;
            self.stats.evictions += 1;
            false
        });
    }

    fn peak(&mut self) {
        if self.stats.total() > self.stats.peak {
            self.sweep();
            self.stats.peak = self.stats.peak.max(self.stats.total());
        }
        self.stats.peak_workers = self.stats.peak_workers.max(self.stats.workers);
    }

    fn insert<T: ?Sized + Send + Sync + 'static>(&mut self, value: &Arc<T>, bytes: usize, limit: u64) -> Cached<T> {
        let n = bytes as u64;
        self.room(n, limit);
        let slot = Arc::new(Slot { value: Mutex::new(Some(value.clone())), touched: AtomicU64::new(CLOCK.fetch_add(1, Relaxed)) });
        self.entries.push((n, Box::new(Stored { slot: Arc::downgrade(&slot), value: Arc::downgrade(value) })));
        self.stats.resident += n;
        self.stats.loads += 1;
        self.stats.admitted += n;
        self.peak();
        Cached { slot, bytes }
    }
}

impl<T: ?Sized + Send + Sync + 'static> Cached<T> {
    pub fn new(value: &Arc<T>, bytes: usize) -> Self {
        LEDGER.lock().unwrap_or_else(|e| e.into_inner()).insert(value, bytes, super::bytes())
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn get(&self) -> Option<Arc<T>> {
        let value = self.slot.value.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
        self.touch();
        Some(value)
    }

    pub fn touch(&self) {
        HITS.fetch_add(1, Relaxed);
        self.slot.touched.store(CLOCK.fetch_add(1, Relaxed), Relaxed);
    }

    pub fn present(&self) -> bool {
        self.slot.value.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Work {
    Frame,
    Codec,
    Conversion,
    Data,
}

impl Work {
    fn counter(self, stats: &mut Stats) -> &mut u64 {
        match self {
            Self::Frame => &mut stats.frames,
            Self::Codec => &mut stats.codecs,
            Self::Conversion => &mut stats.conversions,
            Self::Data => &mut stats.working,
        }
    }
}

pub(crate) struct Hold(Work, u64);

pub(crate) fn reserve(kind: Work, bytes: usize) -> Hold {
    let n = bytes as u64;
    let limit = super::bytes();
    let mut ledger = LEDGER.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        ledger.room(n, limit);
        // Only independent leaf decoders wait. A frame holding live source data can always finish.
        let slot = ledger.stats.decoding < super::background() as u64;
        if kind != Work::Codec || ledger.stats.decoding == 0 || (slot && ledger.stats.total() + n <= limit) {
            break;
        }
        ledger.stats.waits += 1;
        ledger = RELEASED.wait(ledger).unwrap_or_else(|e| e.into_inner());
    }
    *kind.counter(&mut ledger.stats) += n;
    if kind == Work::Codec {
        ledger.stats.decodes += 1;
        ledger.stats.decoding += 1;
    }
    if matches!(kind, Work::Codec | Work::Conversion) { ledger.stats.workers += 1; }
    ledger.peak();
    Hold(kind, n)
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut ledger = LEDGER.lock().unwrap_or_else(|e| e.into_inner());
        *self.0.counter(&mut ledger.stats) -= self.1;
        if self.0 == Work::Codec { ledger.stats.decoding -= 1; }
        if matches!(self.0, Work::Codec | Work::Conversion) { ledger.stats.workers -= 1; }
        RELEASED.notify_all();
    }
}

pub fn stats() -> Stats {
    let mut ledger = LEDGER.lock().unwrap_or_else(|e| e.into_inner());
    ledger.sweep();
    ledger.stats.hits = HITS.load(Relaxed);
    ledger.stats
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_follows_the_active_view_and_live_readers_outlast_their_cache() {
        let mut ledger = Ledger::default();
        let tile = |l: &mut Ledger, size| l.insert(&Arc::new(vec![0u8; size]), size, 1000);
        let a = tile(&mut ledger, 160);
        let b = tile(&mut ledger, 140);
        let c = tile(&mut ledger, 100);
        let reader = a.get().unwrap();
        drop(a);
        b.touch();
        let active = tile(&mut ledger, 660);
        ledger.sweep();
        assert_eq!((ledger.stats.resident, ledger.stats.pinned, ledger.stats.evictions), (960, 160, 1));
        assert!(b.present() && !c.present() && active.present());
        drop(reader);
        ledger.room(330, 1000);
        assert!(active.present() && !b.present());
        assert_eq!(ledger.stats.resident, 660);
        ledger.room(950, 1000);
        assert_eq!(ledger.stats.resident, 0);
        assert!(!active.present());
    }
}
