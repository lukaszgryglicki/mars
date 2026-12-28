use super::*;
use crate::transfers::{Item, Permit, Priority};

pub(super) struct Pending {
    tile: TileId,
    url: String,
    progress: Arc<Progress>,
    retry: Instant,
}

impl Progress {
    pub(super) fn priority(&self) -> Priority {
        if self.urgent.load(Ordering::Relaxed) {
            Priority::Focus
        } else {
            match self.view_priority.load(Ordering::Relaxed) {
                v if v == Priority::Focus as u8 => Priority::Focus,
                v if v == Priority::View as u8 => Priority::View,
                _ => Priority::Ahead,
            }
        }
    }

    fn end(&self, result: io::Result<()>) {
        self.queued.store(false, Ordering::Relaxed);
        if let Err(e) = result {
            self.set_message(&e.to_string());
            self.stage.store(Stage::Failed as u8, Ordering::Release);
        }
        self.ended.store(true, Ordering::Release);
    }
}

impl CtxStore {
    pub(super) fn enqueue(self: &Arc<Self>, tile: TileId, url: &str, progress: Arc<Progress>) {
        progress.set_message("waiting for another download to finish");
        progress.queued.store(true, Ordering::Relaxed);
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let start = pending.is_none();
        pending.get_or_insert_with(Vec::new).push(Pending { tile, url: url.into(), progress, retry: Instant::now() });
        if start {
            let store = self.clone();
            if let Err(e) = std::thread::Builder::new().name("ctx queue".into()).spawn(move || store.dispatch()) {
                for job in pending.take().unwrap() {
                    job.progress.end(Err(io::Error::other(e.to_string())));
                }
            }
        }
    }

    fn dispatch(self: Arc<Self>) {
        let mut jobs = Vec::new();
        let mut check = Instant::now();
        let mut waiting = None;
        loop {
            {
                let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                jobs.append(pending.as_mut().unwrap());
                if jobs.is_empty() {
                    *pending = None;
                    return;
                }
            }
            let now = Instant::now();
            let check_files = now >= check;
            if check_files { check = now + Duration::from_millis(500); }
            jobs.retain(|job| {
                let p = &job.progress;
                if let Err(e) = p.check() {
                    p.end(Err(e));
                } else if check_files && self.is_ready(job.tile) {
                    self.forget(job.tile);
                    p.set_stage(Stage::Done, 1);
                    p.end(Ok(()));
                } else {
                    return true;
                }
                false
            });
            if jobs.is_empty() { continue; }
            let next = jobs.iter().enumerate().rev().filter(|(_, job)| job.retry <= now)
                .map(|(i, job)| (i, job.progress.priority())).max_by_key(|&(_, priority)| priority);
            if let Some((i, priority)) = next {
                let job = &mut jobs[i];
                if let Some(permit) = self.transfers.try_start(Item::Ctx(job.tile), priority, &mut waiting) {
                    match self.can_fetch().and_then(|_| self.try_lock_tile(job.tile)) {
                        Ok(Some(lock)) => self.launch(jobs.remove(i), lock, permit),
                        Ok(None) => {
                            job.retry = now + Duration::from_millis(500);
                            job.progress.set_message("another program is preparing this tile");
                        }
                        Err(e) => jobs.remove(i).progress.end(Err(e)),
                    }
                    continue;
                }
                for job in &jobs {
                    if job.retry <= now {
                        job.progress.set_message(if priority == Priority::Focus && job.progress.priority() < priority {
                            "waiting: the tile under the rover goes first"
                        } else {
                            "waiting for another download to finish"
                        });
                    }
                }
            } else {
                waiting = None;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn launch(self: &Arc<Self>, job: Pending, lock: TileLock, permit: Permit) {
        let store = self.clone();
        let p = job.progress.clone();
        p.queued.store(false, Ordering::Relaxed);
        if let Err(e) = std::thread::Builder::new().name("ctx tile".into()).spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                store.fetch_locked(job.tile, &job.url, &job.progress, lock)
            })).unwrap_or_else(|_| Err(io::Error::other("internal error while preparing the tile")));
            job.progress.end(result);
            drop(permit);
        }) {
            p.end(Err(e));
        }
    }
}
