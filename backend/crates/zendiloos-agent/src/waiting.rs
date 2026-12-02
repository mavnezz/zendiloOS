//! Waiting for a turn: for a place to run, or for a lock another operation
//! holds. A request waits only while its client still waits for the answer:
//! not once it hung up, not past half the time it said it would wait (what
//! it asked for needs time left to run and be answered), and not once the
//! agent is stopping. A request that does not get its turn is answered so,
//! and never carried out later behind its client's back.
//!
//! Only waits before anything was changed go through here; a step in the
//! middle of an operation waits as long as it takes.
//!
//! Requests are numbered as they come, so that work ended on something (a
//! VM's backup canceled) also ends what was asked for it before and still
//! waits for its turn: see [`Ends`].

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::watch;
use tokio::time::Instant;

use crate::operations::OperationError;

/// What a request's waits are bound by.
#[derive(Debug, Clone)]
pub(crate) struct Turn {
    /// Set once the client hung up.
    gone: watch::Receiver<bool>,
    /// Set once the agent is asked to stop.
    stopping: watch::Receiver<bool>,
    until: Option<Instant>,
    /// Its number: those that came before it have lower ones.
    number: u64,
}

/// The number the last request got.
static NUMBERED: AtomicU64 = AtomicU64::new(0);

/// The next number of a request, higher than all before.
fn next_number() -> u64 {
    NUMBERED.fetch_add(1, Ordering::Relaxed) + 1
}

tokio::task_local! {
    static TURN: Turn;
}

impl Turn {
    pub(crate) fn new(
        gone: watch::Receiver<bool>,
        stopping: watch::Receiver<bool>,
        until: Option<Instant>,
    ) -> Self {
        Self { gone, stopping, until, number: next_number() }
    }

    /// Runs `work` with its waits bound by this turn.
    pub(crate) async fn scope<F: Future>(self, work: F) -> F::Output {
        TURN.scope(self, work).await
    }
}

/// Waits for `ready` as long as the request may. Outside a request (tests,
/// the agent's own tasks) as long as it takes.
pub(crate) async fn wait<F: Future>(ready: F) -> Result<F::Output, OperationError> {
    let Ok(Turn { mut gone, mut stopping, until, .. }) = TURN.try_with(Clone::clone) else {
        return Ok(ready.await);
    };
    let late = async move {
        match until {
            Some(at) => tokio::time::sleep_until(at).await,
            None => std::future::pending().await,
        }
    };
    let not_now = |why: &str| Err(OperationError::NotNow(why.to_owned()));
    tokio::select! {
        biased;
        () = set(&mut gone) => not_now("the client gave up waiting"),
        () = set(&mut stopping) => not_now("the agent is stopping"),
        out = ready => Ok(out),
        () = late => not_now("another operation took too long"),
    }
}

/// `mutex`'s lock, as long as the request may wait for it.
pub(crate) async fn lock<T>(
    mutex: &tokio::sync::Mutex<T>,
) -> Result<tokio::sync::MutexGuard<'_, T>, OperationError> {
    wait(mutex.lock()).await
}

/// Sets `stop` once the request's client hangs up or the agent is asked
/// to stop, for work that looks at it as it goes (a search); never outside
/// a request. Watches until the guard is dropped.
pub(crate) fn flag_when_given_up(stop: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Option<Watching> {
    let Turn { mut gone, mut stopping, .. } = TURN.try_with(Clone::clone).ok()?;
    let task = tokio::spawn(async move {
        tokio::select! {
            () = set(&mut gone) => {}
            () = set(&mut stopping) => {}
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    Some(Watching(task))
}

/// Resolves once the request's client hung up or the agent is asked to
/// stop, for work that ends itself then (a volume's unit, which would
/// otherwise run on unseen); never outside a request.
pub(crate) async fn given_up() {
    let Ok(Turn { mut gone, mut stopping, .. }) = TURN.try_with(Clone::clone) else {
        return std::future::pending().await;
    };
    tokio::select! {
        () = set(&mut gone) => {}
        () = set(&mut stopping) => {}
    }
}

/// Whether the request's client hung up or the agent is asked to stop;
/// never outside a request.
pub(crate) fn is_given_up() -> bool {
    TURN.try_with(|turn| *turn.gone.borrow() || *turn.stopping.borrow()).unwrap_or(false)
}

/// The request's number; none outside a request.
fn number() -> Option<u64> {
    TURN.try_with(|turn| turn.number).ok()
}

/// What ended the work on each of some things (VMs, volumes): the number of
/// the last request that did. Work asked for on one of them before that
/// request came is not to be done: it was canceled while it waited for its
/// turn, and its client may still wait for the answer.
#[derive(Debug)]
pub(crate) struct Ends<K>(watch::Sender<BTreeMap<K, u64>>);

impl<K> Default for Ends<K> {
    fn default() -> Self {
        Self(watch::Sender::new(BTreeMap::new()))
    }
}

impl<K: Ord + Clone> Ends<K> {
    /// The work on `key` that requests before this one asked for ends.
    pub(crate) fn end(&self, key: &K) {
        let number = number().unwrap_or_else(next_number);
        self.0.send_modify(|ends| {
            let last = ends.entry(key.clone()).or_default();
            *last = (*last).max(number);
        });
    }

    /// Whether the work on `key` this request asks for was ended since it
    /// came; never outside a request.
    pub(crate) fn ended(&self, key: &K) -> bool {
        number().is_some_and(|mine| self.0.borrow().get(key).is_some_and(|last| *last > mine))
    }

    /// Refused, as not carried out, once [`Ends::ended`].
    pub(crate) fn not_ended(&self, key: &K, what: &str) -> Result<(), OperationError> {
        if self.ended(key) {
            return Err(OperationError::NotNow(format!("{what} was canceled before it began")));
        }
        Ok(())
    }

    /// Resolves once the work on `key` this request asks for is ended, for
    /// work that stops itself then; never outside a request.
    pub(crate) async fn until_ended(&self, key: &K) {
        let Some(mine) = number() else { return std::future::pending().await };
        let mut ends = self.0.subscribe();
        if ends.wait_for(|ends| ends.get(key).is_some_and(|last| *last > mine)).await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// Watches as long as it lives.
#[derive(Debug)]
pub(crate) struct Watching(tokio::task::JoinHandle<()>);

impl Drop for Watching {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Resolves once `flag` is set; never if its sender went without.
async fn set(flag: &mut watch::Receiver<bool>) {
    if flag.wait_for(|set| *set).await.is_err() {
        std::future::pending::<()>().await;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn turn(until: Option<Instant>) -> (Turn, watch::Sender<bool>, watch::Sender<bool>) {
        let (gone_tx, gone) = watch::channel(false);
        let (stopping_tx, stopping) = watch::channel(false);
        (Turn::new(gone, stopping, until), gone_tx, stopping_tx)
    }

    #[tokio::test]
    async fn outside_a_request_a_wait_takes_as_long_as_it_takes() {
        let mutex = tokio::sync::Mutex::new(());
        assert!(lock(&mutex).await.is_ok());
    }

    #[tokio::test]
    async fn a_free_lock_is_taken_and_a_held_one_waited_for() {
        let mutex = std::sync::Arc::new(tokio::sync::Mutex::new(()));
        let (turn, _gone, _stopping) = turn(None);
        let held = mutex.clone().lock_owned().await;
        let other = mutex.clone();
        let waiting = tokio::spawn(turn.scope(async move { lock(&other).await.map(drop) }));
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiting.is_finished());
        drop(held);
        assert!(waiting.await.unwrap().is_ok());
    }

    #[tokio::test]
    async fn a_client_that_hung_up_gets_no_turn() {
        let mutex = std::sync::Arc::new(tokio::sync::Mutex::new(()));
        let (turn, gone, _stopping) = turn(None);
        let _held = mutex.clone().lock_owned().await;
        let other = mutex.clone();
        let waiting = tokio::spawn(turn.scope(async move { lock(&other).await.map(drop) }));
        gone.send(true).unwrap();
        let refused = waiting.await.unwrap().unwrap_err();
        assert!(refused.to_string().contains("gave up"), "{refused}");
        // Even with the lock free.
        let (turn, gone, _stopping) = self::turn(None);
        gone.send(true).unwrap();
        let free = tokio::sync::Mutex::new(());
        assert!(turn.scope(async { lock(&free).await.map(drop) }).await.is_err());
    }

    #[tokio::test]
    async fn a_watcher_gone_without_a_word_ends_no_wait() {
        let (gone_tx, gone) = watch::channel(false);
        let (stopping_tx, stopping) = watch::channel(false);
        drop((gone_tx, stopping_tx));
        let turn = Turn::new(gone, stopping, None);
        let free = tokio::sync::Mutex::new(());
        assert!(turn.scope(async { lock(&free).await.map(drop) }).await.is_ok());
    }

    #[tokio::test]
    async fn work_that_looks_hears_when_its_client_hangs_up() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        assert!(flag_when_given_up(Arc::new(AtomicBool::new(false))).is_none(), "outside a request");
        let (turn, gone, _stopping) = turn(None);
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let watching = turn.scope(async move { flag_when_given_up(flag) }).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(!stop.load(Ordering::Relaxed));
        gone.send(true).unwrap();
        for _ in 0..100 {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(stop.load(Ordering::Relaxed));
        drop(watching);

        let (turn, _gone, stopping) = self::turn(None);
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let _watching = turn.scope(async move { flag_when_given_up(flag) }).await.unwrap();
        stopping.send(true).unwrap();
        for _ in 0..100 {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(stop.load(Ordering::Relaxed), "the agent stops");
    }

    #[tokio::test]
    async fn work_that_ends_itself_hears_when_its_client_hangs_up_or_the_agent_stops() {
        assert!(!is_given_up(), "outside a request");
        let outside = tokio::time::timeout(Duration::from_millis(20), given_up()).await;
        assert!(outside.is_err(), "never outside a request");
        for client in [true, false] {
            let (turn, gone, stopping) = turn(None);
            let waiting = tokio::spawn(turn.clone().scope(given_up()));
            assert!(!turn.scope(async { is_given_up() }).await);
            if client {
                gone.send(true).unwrap()
            } else {
                stopping.send(true).unwrap()
            }
            tokio::time::timeout(Duration::from_secs(5), waiting).await.unwrap().unwrap();
            let (turn, gone, stopping) = self::turn(None);
            if client {
                gone.send(true).unwrap()
            } else {
                stopping.send(true).unwrap()
            }
            assert!(turn.scope(async { is_given_up() }).await);
        }
    }

    /// Work ended on a thing ends what was asked for it before, not what
    /// comes after, nor what is asked for another thing.
    #[tokio::test]
    async fn an_end_ends_the_work_asked_for_before_it() {
        let ends = std::sync::Arc::new(Ends::<&str>::default());
        let (before, _gone, _stopping) = turn(None);
        let (end, _gone2, _stopping2) = turn(None);
        let (after, _gone3, _stopping3) = turn(None);
        let watched = std::sync::Arc::clone(&ends);
        let stops = tokio::spawn(before.clone().scope(async move { watched.until_ended(&"a").await }));
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!stops.is_finished(), "nothing ended yet");
        assert!(before.clone().scope(async { ends.not_ended(&"a", "the backup") }).await.is_ok());

        end.scope(async { ends.end(&"a") }).await;

        let refused = before.clone().scope(async { ends.not_ended(&"a", "the backup") }).await.unwrap_err();
        assert!(refused.to_string().contains("the backup was canceled before it began"), "{refused}");
        tokio::time::timeout(Duration::from_secs(5), stops).await.unwrap().unwrap();
        assert!(!before.scope(async { ends.ended(&"b") }).await, "another thing");
        assert!(!after.scope(async { ends.ended(&"a") }).await, "asked for later");
        assert!(!ends.ended(&"a"), "never outside a request");
    }

    #[tokio::test]
    async fn nothing_new_starts_once_the_agent_stops() {
        let (turn, _gone, stopping) = turn(None);
        stopping.send(true).unwrap();
        let free = tokio::sync::Mutex::new(());
        let refused = turn.scope(async { lock(&free).await.map(drop) }).await.unwrap_err();
        assert!(refused.to_string().contains("stopping"), "{refused}");
    }

    #[tokio::test]
    async fn a_wait_ends_when_the_client_would_have_no_time_left() {
        let mutex = std::sync::Arc::new(tokio::sync::Mutex::new(()));
        let (turn, _gone, _stopping) = turn(Some(Instant::now() + Duration::from_millis(50)));
        let _held = mutex.clone().lock_owned().await;
        let refused = turn.scope(async { lock(&mutex).await.map(drop) }).await.unwrap_err();
        assert!(refused.to_string().contains("too long"), "{refused}");
    }
}
