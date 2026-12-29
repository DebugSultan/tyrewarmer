//! The order in which writes go to the hard drive.
//!
//! The initiator sends many at a time. Left to themselves they would reach the drive in pieces,
//! one from each, and it would jump back and forth between them.

use std::{
    collections::BTreeMap,
    sync::{Condvar, Mutex},
    time::{Duration, Instant},
};

/// Nobody waits longer than this for others that are nearer.
const TOO_LONG: Duration = Duration::from_millis(200);

#[derive(Default)]
struct Queue {
    /// Those that wait, by place on the drive and then by arrival.
    waiting: BTreeMap<(u64, u64), Instant>,
    arrivals: u64,
    /// Whose turn it is. One at a time: two or four were measured to be slower. It is decided
    /// once, by who leaves: if everyone judged alone, two could wait for each other.
    turn: Option<(u64, u64)>,
    /// Where the last one that went ends.
    last: u64,
}

impl Queue {
    fn choose(&mut self) {
        self.turn = self.next();
    }

    fn next(&self) -> Option<(u64, u64)> {
        let late = self.waiting.iter().filter(|(_, since)| since.elapsed() > TOO_LONG).min_by_key(|((_, n), _)| *n);
        let ahead = || self.waiting.range((self.last, 0)..).next();
        late.or_else(ahead).or_else(|| self.waiting.first_key_value()).map(|(k, _)| *k)
    }
}

#[derive(Default)]
pub struct Turns {
    queue: Mutex<Queue>,
    changed: Condvar,
}

impl Turns {
    /// Does the work when its turn comes: always onwards, then again from the start of the drive.
    pub fn wait<T>(&self, offset: u64, len: usize, work: impl FnOnce() -> T) -> T {
        let mut q = self.queue.lock().unwrap();
        let me = (offset, q.arrivals);
        q.arrivals += 1;
        q.waiting.insert(me, Instant::now());
        if q.turn.is_none() {
            q.choose();
        }
        while q.turn != Some(me) {
            q = self.changed.wait(q).unwrap();
        }
        q.waiting.remove(&me);
        q.last = offset + len as u64;
        drop(q);
        let done = work();
        self.queue.lock().unwrap().choose();
        self.changed.notify_all();
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Order in which the offsets go, if they all arrive while another one is busy at `first`.
    fn order(first: u64, offsets: &[u64], busy: Duration) -> Vec<u64> {
        let (turns, done) = (Turns::default(), Mutex::new(vec![]));
        let waiting = |n| {
            while turns.queue.lock().unwrap().waiting.len() < n {
                std::thread::yield_now();
            }
        };
        std::thread::scope(|s| {
            turns.wait(first, 1, || {
                for (i, o) in offsets.iter().enumerate() {
                    let (turns, done) = (&turns, &done);
                    s.spawn(move || turns.wait(*o, 1, || done.lock().unwrap().push(*o)));
                    waiting(i + 1);
                }
                std::thread::sleep(busy);
            });
        });
        done.into_inner().unwrap()
    }

    #[test]
    fn goes_onwards_and_then_again_from_the_start() {
        assert_eq!(order(40, &[50, 10, 90, 30, 41], Duration::ZERO), [41, 50, 90, 10, 30]);
    }

    #[test]
    fn nobody_waits_forever() {
        assert_eq!(order(40, &[50, 10, 90, 30], TOO_LONG + Duration::from_millis(50)), [50, 10, 90, 30]);
    }
}
