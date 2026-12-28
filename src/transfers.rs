use crate::ctx::TileId;
use crate::skymaps::TileKey;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Item {
    Ctx(TileId),
    Sky(TileKey),
}

#[derive(Default)]
struct State {
    active: Option<Item>,
    paused: bool,
    waiting: usize,
}

#[derive(Default)]
pub(crate) struct Transfers(Mutex<State>);

pub(crate) struct Permit(Arc<Transfers>);
pub(crate) struct Waiting<'a>(&'a Transfers);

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

    pub fn waiting_for_ctx(&self) -> Waiting<'_> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).waiting += 1;
        Waiting(self)
    }

    pub fn try_start(self: &Arc<Self>, item: Item) -> Option<Permit> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.paused || state.active.is_some() || (state.waiting > 0 && matches!(item, Item::Sky(_))) {
            return None;
        }
        state.active = Some(item);
        Some(Permit(self.clone()))
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.0.lock().unwrap_or_else(|e| e.into_inner()).waiting -= 1;
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.0.lock().unwrap_or_else(|e| e.into_inner()).active = None;
    }
}
