use std::sync::{Arc, Mutex};

/// Indices `0..slots` handed to coder runs for the duration of the run.
#[derive(Clone)]
pub struct SlotPool {
    free: Arc<Mutex<Vec<u32>>>,
}

/// Holds one slot index and returns it to the pool on drop, including during
/// unwinding or when the run is cancelled.
pub struct SlotGuard {
    index: u32,
    free: Arc<Mutex<Vec<u32>>>,
}

impl SlotPool {
    pub fn new(slots: u32) -> Self {
        let free: Vec<u32> = (0..slots).rev().collect();
        Self {
            free: Arc::new(Mutex::new(free)),
        }
    }

    pub fn acquire(&self) -> SlotGuard {
        let index = self
            .free
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop()
            .expect("slot pool exhausted: more runs than slots");
        SlotGuard {
            index,
            free: self.free.clone(),
        }
    }
}

impl SlotGuard {
    pub fn index(&self) -> u32 {
        self.index
    }
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        self.free
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(self.index);
    }
}

#[cfg(test)]
mod tests {
    use super::SlotPool;
    use std::panic::AssertUnwindSafe;
    use std::time::Duration;

    #[test]
    fn indices_are_unique_bounded_and_returned_on_drop() {
        let pool = SlotPool::new(3);
        let a = pool.acquire();
        let b = pool.acquire();
        let c = pool.acquire();
        let mut held = [a.index(), b.index(), c.index()];
        held.sort_unstable();
        assert_eq!(held, [0, 1, 2]);
        let first = a.index();
        drop(a);
        let d = pool.acquire();
        assert_eq!(d.index(), first);
        assert!(d.index() < 3);
    }

    #[test]
    fn slot_is_returned_on_panic() {
        let pool = SlotPool::new(1);
        let res = std::panic::catch_unwind(AssertUnwindSafe(|| {
            let guard = pool.acquire();
            assert_eq!(guard.index(), 0);
            panic!("boom");
        }));
        assert!(res.is_err());
        let again = pool.acquire();
        assert_eq!(again.index(), 0);
    }

    #[tokio::test]
    async fn slot_is_returned_on_error_and_cancel() {
        let pool = SlotPool::new(1);
        let p = pool.clone();
        let task = tokio::spawn(async move {
            let _guard = p.acquire();
            Err::<(), &'static str>("failed")
        });
        assert!(task.await.unwrap().is_err());
        let again = pool.acquire();
        assert_eq!(again.index(), 0);
        drop(again);

        let p = pool.clone();
        let (acquired_tx, acquired_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let _guard = p.acquire();
            let _ = acquired_tx.send(());
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        acquired_rx.await.unwrap();
        task.abort();
        let join = task.await;
        assert!(join.unwrap_err().is_cancelled());
        let again = pool.acquire();
        assert_eq!(again.index(), 0);
    }
}
