//! Memory for what one request needs. An answer stays in it until whoever asked has read the last byte,
//! and that can be never. So whatever can be large has a place here, and gives it back only then.

use std::{sync::Arc, time::Duration};

use axum::body::Bytes;
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::timeout,
};

use crate::connection::{self, Stay};

/// What one permit is, in bytes.
pub const UNIT: usize = 1024;

/// So much memory, for [`Place::memory`].
pub fn memory(bytes: usize) -> Arc<Semaphore> {
    Arc::new(Semaphore::new(bytes / UNIT))
}

/// A part of everything that it was taken from, for example of what one address may have and of what there
/// is for all.
pub struct Place {
    permits: Vec<OwnedSemaphorePermit>,
    _stay: Option<Stay>,
}

impl Place {
    fn of(permits: Vec<OwnedSemaphorePermit>) -> Self {
        Self {
            permits,
            _stay: None,
        }
    }

    /// Waits until each of `from` has so many permits, one after the other. So whoever waits for their own
    /// keeps nothing that others need. `None` if that takes longer than `patience`.
    pub async fn take(
        from: impl IntoIterator<Item = Arc<Semaphore>>,
        permits: usize,
        patience: Duration,
    ) -> Option<Self> {
        let permits = u32::try_from(permits).ok()?;
        let mut taken = Vec::new();
        let all = async {
            for semaphore in from {
                taken.push(semaphore.acquire_many_owned(permits).await.ok()?);
            }
            Some(Self::of(taken))
        };
        timeout(patience, all).await.ok()?
    }

    /// The same for so many bytes, if each is from [`memory`]. None may be too small for that.
    pub async fn memory(
        from: impl IntoIterator<Item = Arc<Semaphore>>,
        bytes: usize,
        patience: Duration,
    ) -> Option<Self> {
        Self::take(from, bytes.div_ceil(UNIT), patience).await
    }

    /// One permit of each, if they have one now.
    pub fn take_now(from: impl IntoIterator<Item = Arc<Semaphore>>) -> Option<Self> {
        let permits = from.into_iter().map(|it| it.try_acquire_owned().ok());
        permits.collect::<Option<_>>().map(Self::of)
    }

    /// The connection of this request stays as long too, see [`connection::stay`].
    pub fn staying(mut self) -> Self {
        self._stay = connection::stay();
        self
    }

    /// Both as one.
    pub fn and(mut self, other: Self) -> Self {
        self.permits.extend(other.permits);
        self
    }

    /// Gives back what is more than `bytes`.
    pub fn shrink(&mut self, bytes: usize) {
        for permits in &mut self.permits {
            let rest = permits.num_permits().saturating_sub(bytes.div_ceil(UNIT));
            drop(permits.split(rest));
        }
    }
}

/// Bytes that keep the place until the system has all of them, or nobody wants them any more. The end of a
/// body is not enough for that: up to 4 MB can still wait for the connection then.
pub fn within(place: &Arc<Place>, mut bytes: Vec<u8>) -> Bytes {
    bytes.shrink_to_fit();
    Bytes::from_owner(Kept {
        bytes,
        _place: place.clone(),
    })
}

struct Kept {
    bytes: Vec<u8>,
    _place: Arc<Place>,
}

impl AsRef<[u8]> for Kept {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

#[cfg(test)]
mod tests {
    use tokio::runtime::Runtime;

    use super::*;

    const SOON: Duration = Duration::from_millis(50);

    #[test]
    fn whoever_waits_for_their_own_keeps_nothing_of_others() {
        Runtime::new().unwrap().block_on(async {
            let [own, all] = [memory(8 * UNIT), memory(10 * UNIT)];
            let from = || [own.clone(), all.clone()];
            let first = Place::memory(from(), 6 * UNIT, SOON).await.unwrap();
            assert!(Place::memory(from(), 3 * UNIT, SOON).await.is_none());
            assert_eq!((own.available_permits(), all.available_permits()), (2, 4));
            drop(first);
            assert_eq!((own.available_permits(), all.available_permits()), (8, 10));
        });
    }

    #[test]
    fn bytes_have_a_place_until_the_last_of_them_is_gone() {
        Runtime::new().unwrap().block_on(async {
            let all = memory(10 * UNIT);
            let mut place = Place::memory([all.clone()], 9 * UNIT, SOON).await.unwrap();
            place.shrink(3 * UNIT - 1);
            assert_eq!(all.available_permits(), 7);
            let mut bytes = within(&Arc::new(place), vec![7; 3 * UNIT - 1]);
            let sent = bytes.split_to(2 * UNIT);
            drop(bytes);
            assert_eq!(all.available_permits(), 7);
            assert!(sent.iter().all(|byte| *byte == 7));
            drop(sent);
            assert_eq!(all.available_permits(), 10);
        });
    }
}
