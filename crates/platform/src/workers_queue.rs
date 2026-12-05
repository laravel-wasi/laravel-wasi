//! Cloudflare Workers Queues driver and push-delivery consumer for `laravel-rust-queue`.
//!
//! # Model
//!
//! Cloudflare Workers Queues is a push-delivery queue:
//! - **Producers** dispatch jobs with [`WorkersQueueDriver`], which implements
//!   [`laravel_queue::queue::Driver`] and forwards payloads to a Workers `Queue` binding via
//!   `send` / `sendBatch`.
//! - **Consumers** receive batches in their `#[worker::event(queue)]` handler and pass them to
//!   [`consume_workers_queue_batch`], which runs each job through
//!   [`laravel_queue::queue::process_delivery`] and settles each message with `ack()` or
//!   `retry_with_options(...)`.

use std::time::Duration;

use laravel_queue::queue::DeliveryAction;
use serde::{Deserialize, Serialize};

/// Maximum per-message delay supported by Cloudflare Workers Queues (12 hours).
pub const MAX_DELAY_SECONDS: u32 = 43_200;

/// Maximum messages accepted per `Queue::sendBatch` call on Cloudflare Workers Queues.
pub const MAX_BATCH_SIZE: usize = 100;

/// Wire envelope carried inside a Cloudflare Workers Queue message body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkersQueueMessage {
    /// Logical Laravel queue name (e.g. `"default"`, `"emails"`).
    pub queue: String,
    /// Serialized Laravel job payload JSON.
    pub payload: String,
}

/// Summary returned by [`consume_workers_queue_batch`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkersBatchReport {
    /// Total messages processed in the batch.
    pub processed: u64,
    /// Messages acknowledged (succeeded, deleted, or permanently failed into `failed_jobs`).
    pub acked: u64,
    /// Messages scheduled for retry by Workers Queues.
    pub retried: u64,
    /// Messages whose job attempt ended in permanent failure (`JobOutcome::Failed`).
    pub failed: u64,
}

/// Concrete settlement instruction for a Cloudflare Workers Queue message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkersSettlement {
    /// Acknowledge the message (`message.ack()`).
    Ack,
    /// Retry the message (`message.retry()` or `message.retry_with_options(delaySeconds)`).
    Retry {
        /// Optional retry delay in seconds.
        delay_seconds: Option<u32>,
    },
}

/// Maps a framework [`DeliveryAction`] to a Cloudflare Workers Queue [`WorkersSettlement`].
#[must_use]
pub fn settle_delivery(action: DeliveryAction) -> WorkersSettlement {
    match action {
        DeliveryAction::Ack | DeliveryAction::Fail => WorkersSettlement::Ack,
        DeliveryAction::Retry { delay } => WorkersSettlement::Retry {
            delay_seconds: delay_to_seconds(delay),
        },
    }
}

/// Converts a job delay into Cloudflare Workers Queues' `delaySeconds` parameter.
///
/// Zero delays return `None`. Sub-second non-zero delays round up to 1 second so the delay is
/// preserved. Delays exceeding [`MAX_DELAY_SECONDS`] (12 hours) are clamped.
#[must_use]
pub fn delay_to_seconds(delay: Duration) -> Option<u32> {
    if delay.is_zero() {
        return None;
    }
    let secs = delay.as_secs().saturating_add(u64::from(delay.subsec_nanos() > 0));
    let clamped = secs.min(u64::from(MAX_DELAY_SECONDS));
    Some(u32::try_from(clamped).unwrap_or(MAX_DELAY_SECONDS))
}

#[cfg(all(target_arch = "wasm32", not(target_os = "wasi"), feature = "runtime-workers"))]
mod runtime {
    use std::time::Duration;

    use laravel_core::error::{Error, Result};
    use laravel_queue::queue::{Driver, Failed, Reservation, ReservedJob, events::JobOutcome, process_delivery};
    use worker::send::{SendFuture, SendWrapper};
    use worker::{BatchMessageBuilder, Env, MessageBatch, MessageBuilder, MessageExt, Queue, QueueRetryOptionsBuilder};

    use super::{
        MAX_BATCH_SIZE, WorkersBatchReport, WorkersQueueMessage, WorkersSettlement, delay_to_seconds, settle_delivery,
    };

    /// Placeholder [`ReservedJob`] type for [`WorkersQueueDriver`].
    ///
    /// Workers Queues delivers messages via the `#[event(queue)]` consumer handler rather than
    /// pull-based `reserve`, so this type is never constructed.
    #[derive(Debug)]
    pub enum WorkersReservedJob {}

    impl ReservedJob for WorkersReservedJob {
        fn queue(&self) -> &str {
            match *self {}
        }

        fn payload(&self) -> &str {
            match *self {}
        }

        fn attempts(&self) -> u32 {
            match *self {}
        }

        async fn renew(&self) -> Result<Reservation> {
            match *self {}
        }

        async fn delete(&self) -> Result<Reservation> {
            match *self {}
        }

        async fn release(&self, _delay: Duration) -> Result<Reservation> {
            match *self {}
        }

        async fn fail(&self, _error: &Error) -> Result<Failed> {
            match *self {}
        }
    }

    /// Producer [`Driver`] backed by a Cloudflare Workers Queue binding.
    pub struct WorkersQueueDriver {
        binding: String,
        queue: SendWrapper<Queue>,
    }

    impl std::fmt::Debug for WorkersQueueDriver {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("WorkersQueueDriver")
                .field("binding", &self.binding)
                .finish_non_exhaustive()
        }
    }

    impl WorkersQueueDriver {
        /// Opens the Workers Queue binding named `binding` from `env`.
        ///
        /// # Errors
        ///
        /// Fails when `env` has no queue binding named `binding`.
        pub fn from_env(env: &Env, binding: impl Into<String>) -> Result<Self> {
            let binding = binding.into();
            let queue = env
                .queue(&binding)
                .map_err(|err| laravel_core::error::fail(format!("workers queue binding `{binding}`: {err}")))?;
            Ok(Self {
                binding,
                queue: SendWrapper::new(queue),
            })
        }

        /// Wraps an already-opened [`worker::Queue`] binding.
        #[must_use]
        pub fn new(binding: impl Into<String>, queue: Queue) -> Self {
            Self {
                binding: binding.into(),
                queue: SendWrapper::new(queue),
            }
        }

        /// The `wrangler.toml` binding name of this queue.
        #[must_use]
        pub fn binding(&self) -> &str {
            &self.binding
        }
    }

    impl Driver for WorkersQueueDriver {
        type Job = WorkersReservedJob;

        async fn push(&self, queue: &str, payload: String, delay: Duration) -> Result<()> {
            let envelope = WorkersQueueMessage {
                queue: queue.to_owned(),
                payload,
            };
            let mut builder = MessageBuilder::new(envelope);
            if let Some(secs) = delay_to_seconds(delay) {
                builder = builder.delay_seconds(secs);
            }
            let message = builder.build();
            SendFuture::new(self.queue.send(message))
                .await
                .map_err(|err| laravel_core::error::fail(format!("workers queue `{}` send: {err}", self.binding)))
        }

        async fn bulk(&self, queue: &str, payloads: Vec<String>) -> Result<()> {
            for chunk in payloads.chunks(MAX_BATCH_SIZE) {
                let mut builder = BatchMessageBuilder::new();
                for payload in chunk {
                    let envelope = WorkersQueueMessage {
                        queue: queue.to_owned(),
                        payload: payload.clone(),
                    };
                    builder = builder.message(MessageBuilder::new(envelope).build());
                }
                let batch = builder.build();
                SendFuture::new(self.queue.send_batch(batch)).await.map_err(|err| {
                    laravel_core::error::fail(format!("workers queue `{}` send_batch: {err}", self.binding))
                })?;
            }
            Ok(())
        }

        async fn reserve(&self, _queues: &[String]) -> Result<Option<Self::Job>> {
            Err(laravel_core::error::fail(format!(
                "workers queue `{}` is push-delivered; process batches via `consume_workers_queue_batch` in `#[event(queue)]`",
                self.binding
            )))
        }

        async fn clear(&self, _queue: &str) -> Result<u64> {
            Err(laravel_core::error::fail(format!(
                "workers queue `{}` does not support clearing messages",
                self.binding
            )))
        }
    }

    /// Consumes a Cloudflare Workers Queues [`MessageBatch`] inside an active Laravel application
    /// context, running each message through [`process_delivery`] and settling it with `ack()` or
    /// `retry_with_options(...)`.
    ///
    /// # Errors
    ///
    /// Fails when decoding the batch or executing/settling a job fails.
    pub async fn consume_workers_queue_batch(
        batch: MessageBatch<WorkersQueueMessage>,
        connection: &str,
    ) -> Result<WorkersBatchReport> {
        let messages = batch
            .messages()
            .map_err(|err| laravel_core::error::fail(format!("workers queue batch decode: {err}")))?;
        let mut report = WorkersBatchReport::default();

        for message in messages {
            let attempts = message.attempts().max(1);
            let body = message.body().clone();
            let outcome = process_delivery(connection, &body.queue, body.payload, attempts).await?;
            report.processed += 1;
            if matches!(outcome.outcome, JobOutcome::Failed) {
                report.failed += 1;
            }
            match settle_delivery(outcome.action) {
                WorkersSettlement::Ack => {
                    message.ack();
                    report.acked += 1;
                }
                WorkersSettlement::Retry { delay_seconds } => {
                    if let Some(secs) = delay_seconds {
                        let opts = QueueRetryOptionsBuilder::new().with_delay_seconds(secs).build();
                        message.retry_with_options(&opts);
                    } else {
                        message.retry();
                    }
                    report.retried += 1;
                }
            }
        }

        Ok(report)
    }
}

#[cfg(all(target_arch = "wasm32", not(target_os = "wasi"), feature = "runtime-workers"))]
pub use runtime::{WorkersQueueDriver, WorkersReservedJob, consume_workers_queue_batch};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_conversion_handles_zero_subsecond_and_clamping() {
        assert_eq!(delay_to_seconds(Duration::ZERO), None);
        assert_eq!(delay_to_seconds(Duration::from_millis(1)), Some(1));
        assert_eq!(delay_to_seconds(Duration::from_millis(1_500)), Some(2));
        assert_eq!(delay_to_seconds(Duration::from_secs(30)), Some(30));
        assert_eq!(delay_to_seconds(Duration::from_secs(100_000)), Some(MAX_DELAY_SECONDS));
    }

    #[test]
    fn workers_queue_message_round_trips_json() {
        let msg = WorkersQueueMessage {
            queue: "emails".into(),
            payload: r#"{"job":"app.send_mail"}"#.into(),
        };
        let encoded = serde_json::to_string(&msg).expect("serialize");
        let decoded: WorkersQueueMessage = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, msg);
    }

    #[test]
    fn settle_delivery_maps_ack_retry_and_fail() {
        assert_eq!(settle_delivery(DeliveryAction::Ack), WorkersSettlement::Ack);
        assert_eq!(settle_delivery(DeliveryAction::Fail), WorkersSettlement::Ack);
        assert_eq!(
            settle_delivery(DeliveryAction::Retry { delay: Duration::ZERO }),
            WorkersSettlement::Retry { delay_seconds: None }
        );
        assert_eq!(
            settle_delivery(DeliveryAction::Retry {
                delay: Duration::from_millis(1_200),
            }),
            WorkersSettlement::Retry { delay_seconds: Some(2) }
        );
    }
}
