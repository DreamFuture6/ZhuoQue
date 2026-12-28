use super::{Manager, kvm};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

static SELECTING: AtomicUsize = AtomicUsize::new(0);
pub(crate) struct Selection {
    _lock: Option<kvm::ScreenLock>,
}
impl Selection {
    pub fn begin() -> Self {
        SELECTING.fetch_add(1, Relaxed);
        Self {
            _lock: kvm::ScreenLock::acquire(),
        }
    }
    pub fn active() -> bool {
        SELECTING.load(Relaxed) != 0
    }
}
impl Drop for Selection {
    fn drop(&mut self) {
        SELECTING.fetch_sub(1, Relaxed);
    }
}
impl Manager {
    pub(crate) fn stop_input(&self) {
        kvm::RECEIVING.set(false);
        if let Some(s) = self.kvm.take() {
            s.close();
        }
        self.listener.take();
        self.keys.borrow_mut().suspend();
    }
}
