use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use ::redis::aio::{PubSub, PubSubStream};
use ::redis::{Client, RedisResult};
use futures_util::stream::{self, BoxStream};
use futures_util::{Stream, StreamExt};
use tokio::time::Instant;

use super::Message;

const RECONNECT_WINDOW: Duration = Duration::from_secs(30);
const FIRST_DELAY: Duration = Duration::from_millis(100);
const MAX_DELAY: Duration = Duration::from_secs(5);

/// The [messages](Message) of a subscription, as a [`Stream`]. The subscription has its own connection, and
/// dropping the subscription closes that connection.
///
/// When the connection is lost, the subscription reconnects and subscribes again. It retries for up to 30 seconds,
/// waiting longer between attempts up to 5 seconds, and logs a warning for each attempt. Messages published while
/// it's reconnecting are lost. If it can't reconnect in time, the stream ends.
pub struct Subscription(BoxStream<'static, Message>);

pub(super) enum Topics {
    Channels(Vec<Vec<u8>>),
    Patterns(Vec<Vec<u8>>),
}

struct Listener {
    client: Client,
    connect_timeout: Duration,
    topics: Topics,
}

impl Subscription {
    pub(super) async fn open(client: Client, connect_timeout: Duration, topics: Topics) -> crate::Result<Self> {
        let listener = Listener {
            client,
            connect_timeout,
            topics,
        };
        let messages = listener.subscribe().await?;

        let stream = stream::unfold((listener, messages), |(listener, mut messages)| async move {
            loop {
                if let Some(message) = messages.next().await {
                    return Some((Message::from_msg(&message), (listener, messages)));
                }
                tracing::warn!("The Redis subscription's connection was lost, so it's reconnecting");

                messages = listener.resubscribe().await?;
            }
        });

        Ok(Self(stream.boxed()))
    }
}

impl Listener {
    async fn subscribe(&self) -> crate::Result<PubSubStream> {
        let opening = async {
            let mut pubsub = self.client.get_async_pubsub().await?;
            self.listen(&mut pubsub).await?;

            Ok::<_, ::redis::RedisError>(pubsub.into_on_message())
        };

        Ok(tokio::time::timeout(self.connect_timeout, opening)
            .await
            .map_err(|_| crate::error::fail("opening a Redis subscription timed out"))??)
    }

    async fn listen(&self, pubsub: &mut PubSub) -> RedisResult<()> {
        match &self.topics {
            Topics::Channels(channels) => pubsub.subscribe(channels).await,
            Topics::Patterns(patterns) => pubsub.psubscribe(patterns).await,
        }
    }

    async fn resubscribe(&self) -> Option<PubSubStream> {
        let deadline = Instant::now() + RECONNECT_WINDOW;
        let mut delay = FIRST_DELAY;

        loop {
            match self.subscribe().await {
                Ok(messages) => {
                    tracing::info!("The Redis subscription reconnected");
                    return Some(messages);
                }
                Err(error) => crate::foundation::telemetry::logging(
                    &error,
                    || tracing::warn!(%error, "The Redis subscription couldn't reconnect"),
                ),
            }

            let now = Instant::now();
            if now >= deadline {
                tracing::error!("The Redis subscription stopped, since it couldn't reconnect within 30 seconds");
                return None;
            }

            tokio::time::sleep(delay.min(deadline - now)).await;
            delay = (delay * 2).min(MAX_DELAY);
        }
    }
}

impl Stream for Subscription {
    type Item = Message;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Message>> {
        self.0.poll_next_unpin(cx)
    }
}

impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription").finish_non_exhaustive()
    }
}
