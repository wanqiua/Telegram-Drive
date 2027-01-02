//! Keep large Telegram futures out of Tauri's by-value IPC/spawn wrappers.
use std::{future::Future, pin::Pin};

// Construct in a separate frame so callers don't reserve space for the
// unboxed temporary as well as each subsequent runtime wrapper.
#[inline(never)]
pub(crate) fn boxed<F: Future>(make: impl FnOnce() -> F) -> Pin<Box<F>> {
    Box::pin(make())
}

#[inline(never)]
pub(crate) fn spawn<F>(make: impl FnOnce() -> F) -> tauri::async_runtime::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    tauri::async_runtime::spawn(boxed(make))
}
