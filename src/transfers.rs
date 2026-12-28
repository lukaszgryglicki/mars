use crate::ctx::TileId;
use crate::skymaps::TileKey;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Item {
    Ctx(TileId),
    Sky(TileKey),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Priority {
    Ahead,
    View,
    Focus,
}

#[derive(Default)]
struct State {
    active: Option<Item>,
    paused: bool,
    waiting: [[usize; 2]; 3],
    next: usize,
}

#[derive(Default)]
pub(crate) struct Transfers(Mutex<State>);

pub(crate) struct Permit(Arc<Transfers>);
pub(crate) struct Waiting {
    transfers: Arc<Transfers>,
    source: usize,
    priority: Priority,
}

impl Transfers {
    pub fn freeze(&self) -> Option<Item> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.paused = true;
        state.active
    }

    pub fn unfreeze(&self) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).paused = false;
    }

    pub fn frozen(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).paused
    }

    pub fn current(&self) -> Option<Item> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).active
    }

    pub fn try_start(self: &Arc<Self>, item: Item, priority: Priority, waiting: &mut Option<Waiting>) -> Option<Permit> {
        let source = usize::from(matches!(item, Item::Sky(_)));
        let rank = priority as usize;
        if waiting.as_ref().is_some_and(|w| w.priority != priority || w.source != source) {
            *waiting = None;
        }
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let higher = state.waiting[rank + 1..].iter().any(|&v| v != [0, 0]);
        let other = state.next != source && state.waiting[rank][state.next] > 0;
        if state.paused || state.active.is_some() || higher || other {
            waiting.get_or_insert_with(|| {
                state.waiting[rank][source] += 1;
                Waiting { transfers: self.clone(), source, priority }
            });
            return None;
        }
        state.active = Some(item);
        state.next = 1 - source;
        drop(state);
        *waiting = None;
        Some(Permit(self.clone()))
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.transfers.0.lock().unwrap_or_else(|e| e.into_inner()).waiting[self.priority as usize][self.source] -= 1;
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.0.lock().unwrap_or_else(|e| e.into_inner()).active = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Priority::*;

    #[test]
    fn current_work_beats_preloads_and_equal_priorities_take_turns() {
        let queue = Arc::new(Transfers::default());
        let land = Item::Ctx(TileId { lon0: 136, lat0: -8 });
        let sky = Item::Sky(TileKey::Hips { survey: 0, order: 4, npix: 8 });
        let (mut terrain, mut field) = (None, None);
        let current = queue.try_start(land, Focus, &mut terrain).unwrap();
        assert!(queue.try_start(land, Ahead, &mut terrain).is_none());
        assert!(queue.try_start(sky, View, &mut field).is_none());
        drop(current);
        assert!(queue.try_start(land, Ahead, &mut terrain).is_none());
        let current = queue.try_start(sky, View, &mut field).unwrap();
        assert!(queue.try_start(land, View, &mut terrain).is_none());
        drop(current);
        assert!(queue.try_start(sky, View, &mut field).is_none());
        let current = queue.try_start(land, View, &mut terrain).unwrap();
        drop(current);
        assert!(queue.try_start(land, View, &mut terrain).is_none());
        drop(field);
        assert!(queue.try_start(land, View, &mut terrain).is_some());
        assert!(terrain.is_none());
    }
}
