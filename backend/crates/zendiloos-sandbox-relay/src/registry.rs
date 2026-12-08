//! The running sandboxes as zendiloosd last named them, by CID, with their
//! keys and openings; and how many connections each has open.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use zendiloos_sandbox_proto::address::Opening;
use zendiloos_sandbox_proto::control::{Keys, Sandbox};

/// A running sandbox: its id, its keys (in memory only) and what is opened
/// to it.
#[derive(Debug)]
pub struct Running {
    pub id: String,
    pub keys: Keys,
    pub open: Vec<Opening>,
}

#[derive(Debug, Default)]
pub struct Registry {
    running: RwLock<HashMap<u32, Arc<Running>>>,
}

impl Registry {
    /// The whole set: a CID not named is no running sandbox any more. Its
    /// open connections go on until the guest is gone; new ones, and its
    /// next request through the gateway, are refused.
    pub fn set(&self, sandboxes: Vec<Sandbox>) {
        let running = sandboxes
            .into_iter()
            .map(|sandbox| {
                let running = Running { id: sandbox.id, keys: sandbox.keys, open: sandbox.open };
                (sandbox.cid, Arc::new(running))
            })
            .collect();
        *self.running.write().unwrap_or_else(PoisonError::into_inner) = running;
    }

    pub fn get(&self, cid: u32) -> Option<Arc<Running>> {
        self.running.read().unwrap_or_else(PoisonError::into_inner).get(&cid).cloned()
    }
}

/// At most so many connections of one service per sandbox at once, so one
/// sandbox cannot take every descriptor the relay has.
#[derive(Debug)]
pub struct Limit {
    per_sandbox: usize,
    open: Mutex<HashMap<u32, usize>>,
}

/// One connection counted against its sandbox, until dropped.
#[derive(Debug)]
pub struct Permit {
    limit: Arc<Limit>,
    cid: u32,
}

impl Limit {
    pub fn new(per_sandbox: usize) -> Arc<Self> {
        Arc::new(Self { per_sandbox, open: Mutex::default() })
    }

    /// A permit, or `None` if the sandbox has as many open as it may.
    pub fn take(self: &Arc<Self>, cid: u32) -> Option<Permit> {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let count = open.entry(cid).or_default();
        if *count >= self.per_sandbox {
            return None;
        }
        *count += 1;
        Some(Permit { limit: Arc::clone(self), cid })
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut open = self.limit.open.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = open.get_mut(&self.cid) {
            *count -= 1;
            if *count == 0 {
                open.remove(&self.cid);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sandbox(cid: u32, id: &str) -> Sandbox {
        Sandbox { cid, id: id.to_owned(), keys: Keys::default(), open: Vec::new() }
    }

    #[test]
    fn the_set_replaces_what_was_there() {
        let registry = Registry::default();
        registry.set(vec![sandbox(42, "0123456789ab"), sandbox(43, "abcdefabcdef")]);
        assert_eq!(registry.get(42).unwrap().id, "0123456789ab");
        registry.set(vec![sandbox(43, "abcdefabcdef")]);
        assert!(registry.get(42).is_none());
        assert!(registry.get(43).is_some());
        assert!(registry.get(1).is_none());
    }

    #[test]
    fn each_sandbox_has_its_own_limit() {
        let limit = Limit::new(2);
        let a = limit.take(42).unwrap();
        let _b = limit.take(42).unwrap();
        assert!(limit.take(42).is_none());
        let other = limit.take(43);
        assert!(other.is_some());
        drop(a);
        assert!(limit.take(42).is_some());
        drop(other);
        assert!(!limit.open.lock().unwrap().contains_key(&43));
    }
}
