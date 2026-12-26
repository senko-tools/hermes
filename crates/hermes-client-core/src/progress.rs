//! How far an upload or download is, for whoever shows it.
//!
//! The one who starts it runs it inside [`Progress::watch`]; `rest` counts the bytes of whatever
//! files go up or down in there, so nothing in between has to pass a counter on.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

tokio::task_local! {
    static WATCHED: Arc<Progress>;
}

/// The bytes done and in all; 0 in all until the first file starts.
#[derive(Debug, Default)]
pub struct Progress {
    done: AtomicU64,
    total: AtomicU64,
}

impl Progress {
    /// Runs `work`, counting its file bytes here.
    pub async fn watch<T>(self: Arc<Self>, work: impl Future<Output = T>) -> T {
        WATCHED.scope(self, work).await
    }

    /// How much is done, 0 to 1. `None` before anything is sent (it is still being encrypted).
    pub fn part(&self) -> Option<f32> {
        let total = self.total.load(Ordering::Relaxed);
        let done = self.done.load(Ordering::Relaxed);
        (total > 0).then(|| (done as f64 / total as f64).min(1.) as f32)
    }

    pub(crate) fn watched() -> Option<Arc<Progress>> {
        WATCHED.try_with(Arc::clone).ok()
    }

    pub(crate) fn expect(&self, bytes: u64) {
        self.total.fetch_add(bytes, Ordering::Relaxed);
    }

    pub(crate) fn add(&self, bytes: usize) {
        self.done.fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn it_counts_only_what_is_watched() {
        assert!(Progress::watched().is_none());
        let progress = Arc::new(Progress::default());
        assert_eq!(progress.part(), None);
        let inner = progress.clone();
        progress
            .clone()
            .watch(async {
                let now = Progress::watched().unwrap();
                now.expect(200);
                now.add(50);
                assert_eq!(inner.part(), Some(0.25));
                now.add(1000);
            })
            .await;
        assert_eq!(progress.part(), Some(1.));
        assert!(Progress::watched().is_none());
    }
}
