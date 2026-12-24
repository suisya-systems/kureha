//! The order of the replies sent past the outbox (kureha#275): to stop and resume, at a closed
//! gate, and to a page word. A layout that Discord does not take goes again as plain text, seconds
//! later. Without an order, "stopped" could so come after "resumed", or a link after the newer one
//! that ended its token: the last reply the person reads is to be the last that was true.

use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::Instant;

/// How long a reply waits for the ones before it: longer than one layout may take. After that it
/// goes all the same, so that a reply Discord never answers for silences no stop.
const WAIT: Duration = Duration::from_secs(5);

/// Tells that a reply is over; one given up while it still waited passes on what it waited for.
struct Before {
    over: oneshot::Receiver<Option<Before>>,
    /// Until when the line is held by a reply that may take longer than [`WAIT`]: every reply
    /// behind it waits at least until then.
    held: Option<Instant>,
}

/// The line the replies stand in.
#[derive(Default)]
pub(super) struct Replies(Mutex<Option<Before>>);

/// A place in the line; the next reply's turn comes when it is dropped.
pub(super) struct Turn {
    before: Option<Before>,
    done: Option<oneshot::Sender<Option<Before>>>,
}

impl Replies {
    /// Takes the next place. To be called where what the reply says is decided, and not later.
    pub(super) fn turn(&self) -> Turn {
        let mut last = self.0.lock().unwrap();
        next(&mut last, None)
    }

    /// [`Replies::turn`] for a reply that may take up to `longest`: the replies behind it, the
    /// next one and those after it, wait that long for it.
    pub(super) fn turn_held(&self, longest: Duration) -> Turn {
        let mut last = self.0.lock().unwrap();
        next(&mut last, Some(Instant::now() + longest))
    }

    /// Runs `decide` and takes the next place for what it answers, if anything: no other reply
    /// is decided in between.
    pub(super) fn turn_for<T>(&self, decide: impl FnOnce() -> Option<T>) -> Option<(Turn, T)> {
        let mut last = self.0.lock().unwrap();
        let decided = decide()?;
        Some((next(&mut last, None), decided))
    }
}

fn next(last: &mut Option<Before>, own: Option<Instant>) -> Turn {
    let (done, over) = oneshot::channel();
    // A hold passes down the line, so that no reply passes another on its way past it.
    let held = own.max(last.as_ref().and_then(|b| b.held));
    Turn {
        before: last.replace(Before { over, held }),
        done: Some(done),
    }
}

impl Turn {
    /// Waits until the replies before this one are over, or have taken too long.
    pub(super) async fn come(&mut self) {
        let mut until = Instant::now() + WAIT;
        while let Some(before) = &mut self.before {
            until = before.held.map_or(until, |held| until.max(held));
            let over = tokio::time::timeout_at(until, &mut before.over).await;
            self.before = over.ok().and_then(Result::ok).flatten();
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        if let Some(done) = self.done.take() {
            let _ = done.send(self.before.take());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn over_in(turn: Turn, seconds: u64) {
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(seconds)).await;
            drop(turn);
        });
    }

    #[tokio::test(start_paused = true)]
    async fn a_reply_waits_for_the_one_before_it_and_not_for_good() {
        let replies = Replies::default();
        let mut first = replies.turn();
        let mut second = replies.turn();
        let mut third = replies.turn();
        let start = Instant::now();
        first.come().await;
        assert_eq!(start.elapsed().as_secs(), 0);
        over_in(first, 2);
        second.come().await;
        assert_eq!(start.elapsed().as_secs(), 2);
        // The second is never over.
        third.come().await;
        assert_eq!(start.elapsed().as_secs(), 7);
    }

    #[tokio::test(start_paused = true)]
    async fn a_reply_given_up_while_it_waits_lets_no_later_one_past_the_first() {
        let replies = Replies::default();
        let first = replies.turn();
        let second = replies.turn();
        let mut third = replies.turn();
        assert!(replies.turn_for(|| None::<()>).is_none());
        let start = Instant::now();
        over_in(first, 2);
        drop(second);
        third.come().await;
        assert_eq!(start.elapsed().as_secs(), 2);
    }
}
