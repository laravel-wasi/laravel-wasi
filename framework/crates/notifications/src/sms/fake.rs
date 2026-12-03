use std::fmt;
use std::ops::Deref;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use super::Sms;
use crate::context::{Context, Internals};
use crate::testing::fake_stack::{FakeGuard, FakeStack};
use crate::time::ExactDuration;

/// Record text messages instead of sending them, for tests.
///
/// ```no_run
/// use laravel::sms;
///
/// # async fn example() -> laravel::Result<()> {
/// let sms = sms::fake();
///
/// sms::to("+15555550123").send("Your sign-in code is 913642").await?;
///
/// sms.assert_sent_where(|sms| sms.to() == "+15555550123" && sms.text().contains("913642"));
/// # Ok(()) }
/// ```
///
/// The fake records each checked [`Sms`], so an invalid number or an empty text fails as it would
/// for a real send. `send` counts as sent, and `queue` counts as queued. The fake records a queued
/// message when the current database transaction commits.
///
/// Every request and scope in the application shares the fake, but other applications don't.
/// Dropping the returned [`SmsFake`] restores the fake that was active before it.
///
/// # Panics
///
/// Panics outside an application context.
#[track_caller]
pub fn fake() -> SmsFake {
    let context = Context::expect("laravel::sms::fake()");
    let fakes = context.part::<Fakes>();

    SmsFake {
        recording: fakes.push(),
    }
}

/// The text messages that [`fake()`] recorded, with assertions.
#[must_use = "bind the SMS fake to a name, as in `let sms = sms::fake();`, because dropping it restores sending, and `let _ = ..` drops it straight away"]
pub struct SmsFake {
    recording: FakeGuard<Recording>,
}

impl SmsFake {
    /// The messages sent with `send`, in order.
    pub fn sent(&self) -> Vec<Sms> {
        self.recording
            .records()
            .iter()
            .filter_map(|record| match &record.delivery {
                Delivery::Sent(sms) => Some(sms.clone()),
                Delivery::Queued(_) => None,
            })
            .collect()
    }

    /// The messages queued with `queue`, in order.
    ///
    /// Each [`QueuedSms`] holds the queue it went to.
    pub fn queued(&self) -> Vec<QueuedSms> {
        self.recording
            .records()
            .iter()
            .filter_map(|record| match &record.delivery {
                Delivery::Queued(queued) => Some(queued.clone()),
                Delivery::Sent(_) => None,
            })
            .collect()
    }

    /// Assert that a sent message matches the predicate.
    ///
    /// # Panics
    ///
    /// Panics when no sent message matches, listing what the fake recorded.
    #[track_caller]
    pub fn assert_sent_where(&self, predicate: impl Fn(&Sms) -> bool) -> &Self {
        assert!(
            self.sent().iter().any(predicate),
            "no matching SMS was sent; recorded SMS: {:?}",
            self.recorded(),
        );
        self
    }

    /// Assert that exactly this many messages were sent.
    ///
    /// # Panics
    ///
    /// Panics when the count differs, listing what the fake recorded.
    #[track_caller]
    pub fn assert_sent_times(&self, expected: usize) -> &Self {
        assert_eq!(
            self.sent().len(),
            expected,
            "unexpected number of SMS sent; recorded SMS: {:?}",
            self.recorded(),
        );
        self
    }

    /// Assert that a queued message matches the predicate.
    ///
    /// The predicate reads the message and the queue it went to, as in
    /// `|sms| sms.to() == "+15555550123" && sms.queue() == "sms"`.
    ///
    /// # Panics
    ///
    /// Panics when no queued message matches, listing what the fake recorded.
    #[track_caller]
    pub fn assert_queued_where(&self, predicate: impl Fn(&QueuedSms) -> bool) -> &Self {
        assert!(
            self.queued().iter().any(predicate),
            "no matching SMS was queued; recorded SMS: {:?}",
            self.recorded(),
        );
        self
    }

    /// Assert that exactly this many messages were queued.
    ///
    /// # Panics
    ///
    /// Panics when the count differs, listing what the fake recorded.
    #[track_caller]
    pub fn assert_queued_times(&self, expected: usize) -> &Self {
        assert_eq!(
            self.queued().len(),
            expected,
            "unexpected number of SMS queued; recorded SMS: {:?}",
            self.recorded(),
        );
        self
    }

    /// Assert that no message was sent or queued.
    ///
    /// # Panics
    ///
    /// Panics when any message was sent or queued, listing what the fake recorded.
    #[track_caller]
    pub fn assert_nothing_sent(&self) -> &Self {
        let recorded = self.recorded();
        assert!(recorded.is_empty(), "unexpected SMS was recorded: {recorded:?}");
        self
    }

    fn recorded(&self) -> Vec<String> {
        self.recording
            .records()
            .iter()
            .map(|record| {
                let (delivery, sms) = match &record.delivery {
                    Delivery::Sent(sms) => ("sent", sms),
                    Delivery::Queued(queued) => ("queued", &queued.sms),
                };
                format!("{delivery} via `{}` to {}: {:?}", record.sender, sms.to(), sms.text())
            })
            .collect()
    }
}

impl fmt::Debug for SmsFake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SmsFake")
            .field("recorded", &self.recorded())
            .finish_non_exhaustive()
    }
}

/// A queued message that [`SmsFake`] recorded.
///
/// `QueuedSms` holds the queue connection, queue, and delay that the delivery job would have
/// used, and dereferences to the [`Sms`].
#[derive(Debug, Clone)]
pub struct QueuedSms {
    sms: Sms,
    connection: String,
    queue: String,
    delay: Duration,
}

impl QueuedSms {
    pub(super) const fn new(sms: Sms, connection: String, queue: String, delay: Duration) -> Self {
        Self {
            sms,
            connection,
            queue,
            delay,
        }
    }

    /// The queue connection.
    ///
    /// This is the connection given to `on_connection`, or else `SMS_QUEUE_CONNECTION`, or else
    /// the default connection.
    #[must_use]
    pub fn connection(&self) -> &str {
        &self.connection
    }

    /// The queue.
    ///
    /// This is the queue given to `on_queue`, or else `SMS_QUEUE`, or else the connection's
    /// default queue.
    #[must_use]
    pub fn queue(&self) -> &str {
        &self.queue
    }

    /// How long the delivery job waits before sending, measured from when it was queued.
    ///
    /// You may compare it with a span or a duration, as in `sms.delay() == 5.minutes()`.
    #[must_use]
    pub fn delay(&self) -> ExactDuration {
        self.delay.into()
    }
}

impl Deref for QueuedSms {
    type Target = Sms;

    fn deref(&self) -> &Sms {
        &self.sms
    }
}

#[derive(Debug, Clone)]
pub(crate) enum Delivery {
    Sent(Sms),
    Queued(QueuedSms),
}

/// The application's active fakes.
pub type Fakes = FakeStack<Recording>;

#[derive(Debug, Default)]
pub struct Recording(Mutex<Vec<Record>>);

#[derive(Debug)]
struct Record {
    sender: String,
    delivery: Delivery,
}

impl Recording {
    pub(super) fn record(&self, sender: String, delivery: Delivery) {
        self.records().push(Record { sender, delivery });
    }

    fn records(&self) -> MutexGuard<'_, Vec<Record>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
