// XIVLegacy Server — FINAL FANTASY XIV v1.23b server (lobby/world/map)
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU Affero General Public License as published
// by the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Keeping big futures out of the command dispatchers' stack frames (#857).
//!
//! A dispatcher is one `match` over many commands, each arm awaiting its
//! own async fn. Unoptimized, its poll function reserves a stack slot for
//! every arm's future at once, so the frame is the sum over all arms, not
//! the largest one, and every poll pays for it whatever command runs.
//! `Box::pin(f(..))` written in the arm doesn't help: the future is still
//! built in the arm's slot first. [`boxed`] builds it in its own short
//! frame instead, and the arm keeps only the box.

use std::future::Future;
use std::pin::Pin;

/// Calls `call` and returns the future it makes, on the heap. Write
/// `boxed(|| f(args)).await` where an arm would write `f(args).await`.
/// Not async and never inlined, so the future is built here and not in
/// the caller's frame.
#[inline(never)]
pub fn boxed<F, Fut>(call: F) -> Pin<Box<Fut>>
where
    F: FnOnce() -> Fut,
    Fut: Future,
{
    Box::pin(call())
}
