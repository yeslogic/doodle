use super::*;

std::thread_local! {
    /// How many `Decoder::Recursive` decoders are running on this thread.
    static RECURSION_DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// Counts one running `Decoder::Recursive` decoder in [`RECURSION_DEPTH`] for as long as it lives,
/// so the count is restored however the decoder returns.
pub(crate) struct RecursionGuard;

impl RecursionGuard {
    /// Counts one more running recursive decoder, or returns `None` if `limit` are already running.
    pub(crate) fn enter(limit: usize) -> Option<Self> {
        RECURSION_DEPTH.with(|depth| {
            let current = depth.get();
            (current < limit).then(|| {
                depth.set(current + 1);
                RecursionGuard
            })
        })
    }
}

/// How many `Decoder::Recursive` decoders are running on this thread.
pub(crate) fn recursion_depth() -> usize {
    RECURSION_DEPTH.with(Cell::get)
}

impl Drop for RecursionGuard {
    fn drop(&mut self) {
        RECURSION_DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}
