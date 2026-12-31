//! Bounded cancellable image work; the owner only joins after a result arrives.
use rolling_pin_core::{
    EventNotifier, ImageMemoryBudget, ImageMemoryReservation, stored_png_encoded_bytes,
};
use rolling_pin_render::{Image, encode_png_cancellable};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[derive(Debug)]
pub struct BudgetedPng {
    pub bytes: Arc<[u8]>,
    pub memory: ImageMemoryReservation,
}

#[derive(Debug)]
pub struct Job<T> {
    result: Receiver<Result<T, String>>,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    started: Instant,
}
impl<T: Send + 'static> Job<T> {
    pub fn spawn(
        name: &str,
        wake: EventNotifier,
        work: impl FnOnce(&AtomicBool) -> Result<T, String> + Send + 'static,
    ) -> Result<Self, String> {
        let (sender, result) = mpsc::sync_channel(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let thread = thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&worker_cancel)))
                        .unwrap_or_else(|_| Err("image worker panicked".into()));
                let _ = sender.send(result);
                wake.notify();
            })
            .map_err(|error| error.to_string())?;
        Ok(Self {
            result,
            cancel,
            thread: Some(thread),
            started: Instant::now(),
        })
    }
    pub fn poll(&mut self) -> Option<Result<T, String>> {
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("image worker disconnected".into()),
        };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        Some(result)
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
    pub fn expired(&self, limit: Duration) -> bool {
        self.started.elapsed() >= limit
    }
}
impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

pub fn encode_copy(
    source: &Image,
    budget: &ImageMemoryBudget,
    cancel: &AtomicBool,
) -> Result<BudgetedPng, String> {
    let bytes =
        stored_png_encoded_bytes(source.width(), source.height()).map_err(|e| e.to_string())?;
    let overlap_bytes = bytes.checked_mul(2).ok_or("PNG conversion size overflow")?;
    let mut overlap = budget
        .try_reserve(overlap_bytes)
        .map_err(|e| e.to_string())?;
    let encoded = encode_png_cancellable(source, cancel).map_err(|e| e.to_string())?;
    if encoded.len() as u64 != bytes {
        return Err("PNG encoder size mismatch".into());
    }
    let bytes = Arc::<[u8]>::from(encoded);
    let memory = overlap
        .try_split_off(bytes.len() as u64)
        .map_err(|e| e.to_string())?;
    drop(overlap);
    Ok(BudgetedPng { bytes, memory })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rolling_pin_core::stored_png_encoded_bytes;
    use std::sync::mpsc;
    #[test]
    fn stalled_job_does_not_block_owner_and_observes_cancellation() {
        let (release, gate) = mpsc::channel();
        let mut job = Job::spawn("test", EventNotifier::default(), move |cancel| {
            gate.recv().unwrap();
            Ok(cancel.load(Ordering::Acquire))
        })
        .unwrap();
        assert!(job.poll().is_none());
        job.cancel();
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let result = loop {
            if let Some(result) = job.poll() {
                break result;
            }
            assert!(Instant::now() < deadline);
            thread::yield_now();
        };
        assert!(result.unwrap());
    }
    #[test]
    fn clipboard_conversion_accounts_for_both_allocations_then_releases_overlap() {
        let image = Image::transparent(10, 10).unwrap();
        let bytes = stored_png_encoded_bytes(10, 10).unwrap();
        let budget = ImageMemoryBudget::new(bytes);
        assert!(encode_copy(&image, &budget, &AtomicBool::new(false)).is_err());
        assert_eq!(budget.in_use(), 0);
        budget.try_set_limit(2 * bytes).unwrap();
        let png = encode_copy(&image, &budget, &AtomicBool::new(false)).unwrap();
        assert_eq!(png.bytes.len() as u64, bytes);
        assert_eq!(budget.in_use(), bytes);
        assert_eq!(budget.high_water(), 2 * bytes);
        drop(png);
        assert_eq!(budget.in_use(), 0);
    }
}
