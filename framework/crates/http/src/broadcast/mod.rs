//! The channels an application authorizes, which routes register. `laravel::broadcast` in the
//! `laravel-rust` package documents broadcasting.

mod channels;

use serde_json::Value;

use crate::Result;

pub use channels::{ChannelHandler, Channels, Member};

#[doc(hidden)]
pub use serde_json as __serde_json;

/// How `#[event(broadcast(..))]` fills a channel placeholder. A model fills it with its route key,
/// so that a channel handler can bind the model again, and any other field fills it with its
/// `Display` output. Autoref specialization picks between the two.
///
/// An `Option` has no `Display`, so an `Option` field can't fill a placeholder. This keeps a
/// `None` from producing an empty segment:
///
/// ```compile_fail
/// use laravel::event::Event;
///
/// #[derive(Event)]
/// #[event(broadcast(private = "users.{user_id}"))]
/// struct Invited {
///     user_id: Option<i64>,
/// }
/// ```
#[doc(hidden)]
pub mod __placeholder {
    use std::fmt::Display;

    use crate::routing::RouteModel;
    use crate::url::RouteParam;

    #[derive(Debug)]
    pub struct Part<'a, T: ?Sized>(pub &'a T);

    pub trait RoutePart {
        fn part(&self) -> String;
    }

    impl<T: RouteModel + RouteParam> RoutePart for &Part<'_, T> {
        fn part(&self) -> String {
            self.0.to_route_param()
        }
    }

    pub trait DisplayPart {
        fn part(&self) -> String;
    }

    impl<T: Display + ?Sized> DisplayPart for Part<'_, T> {
        fn part(&self) -> String {
            self.0.to_string()
        }
    }
}

/// A channel to broadcast on. The constructors take the name without its `private-` or
/// `presence-` prefix, such as `orders.42`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Channel {
    kind: ChannelKind,
    name: String,
}

/// Who may subscribe to a [`Channel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChannelKind {
    /// Anyone may subscribe.
    Public,
    /// Subscriptions require authorization.
    Private,
    /// Subscriptions require authorization, and subscribers see who else is subscribed.
    Presence,
}

impl ChannelKind {
    fn prefix(self) -> &'static str {
        match self {
            Self::Public => "",
            Self::Private => "private-",
            Self::Presence => "presence-",
        }
    }
}

impl Channel {
    /// Creates a channel that anyone may subscribe to.
    ///
    /// # Errors
    ///
    /// Fails for an empty name, a name with an invalid character, or a name longer than 200
    /// bytes.
    pub fn public(name: impl Into<String>) -> Result<Self> {
        Self::new(ChannelKind::Public, name.into())
    }

    /// Creates a private channel, whose subscriptions require authorization.
    ///
    /// # Errors
    ///
    /// Fails for an empty name, a name with an invalid character, or a name longer than 200 bytes
    /// once its `private-` prefix is added.
    pub fn private(name: impl Into<String>) -> Result<Self> {
        Self::new(ChannelKind::Private, name.into())
    }

    /// Creates a presence channel, whose subscriptions require authorization and whose
    /// subscribers see each other's member information.
    ///
    /// # Errors
    ///
    /// Fails for an empty name, a name with an invalid character, or a name longer than 200 bytes
    /// once its `presence-` prefix is added.
    pub fn presence(name: impl Into<String>) -> Result<Self> {
        Self::new(ChannelKind::Presence, name.into())
    }

    fn new(kind: ChannelKind, name: String) -> Result<Self> {
        let prefix = kind.prefix();
        if name.is_empty()
            || prefix.len() + name.len() > 200
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-=@,.;".contains(&byte))
        {
            return Err(crate::error::fail(format!(
                "the broadcast channel `{prefix}{}` must contain ASCII letters, digits, or _ - = @ , . ;, up to 200 bytes including its prefix",
                name.escape_debug()
            )));
        }
        Ok(Self { kind, name })
    }

    /// Who may subscribe to the channel.
    pub fn kind(&self) -> ChannelKind {
        self.kind
    }

    /// The channel's name, without its `private-` or `presence-` prefix.
    pub fn name(&self) -> &str {
        &self.name
    }

    #[doc(hidden)]
    pub fn into_wire_name(self) -> String {
        format!("{}{}", self.kind.prefix(), self.name)
    }
}

/// The channels, name, and payload an event broadcasts with.
///
/// Implement it for an event with `#[event(broadcast)]`. The derive supplies the default name and
/// payload, so an implementation needs only [`broadcast_on`](Self::broadcast_on). The methods run
/// once, when the event is dispatched, not on each delivery attempt.
///
/// ```
/// use laravel::broadcast::{Broadcast, Channel};
/// use laravel::event::Event;
///
/// #[derive(Event)]
/// #[event(broadcast)]
/// struct OrderShipped { pub order_id: u64 }
///
/// impl Broadcast for OrderShipped {
///     fn broadcast_on(&self) -> laravel::Result<Vec<Channel>> {
///         Ok(vec![Channel::private(format!("orders.{}", self.order_id))?])
///     }
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a broadcast event",
    note = "implement `Broadcast` for it, or list its channels in the attribute, as in \
            `#[event(broadcast(private = \"..\"))]`"
)]
pub trait Broadcast: __Event {
    /// The channels to publish to. An empty list skips the broadcast.
    ///
    /// # Errors
    ///
    /// Return an error, such as an invalid [`Channel`] name, to fail the dispatch.
    fn broadcast_on(&self) -> Result<Vec<Channel>>;

    /// The event name that subscribers listen for. Defaults to the attribute's `name`, or else
    /// the struct's name without its module path. It may be up to 200 bytes and can't start with
    /// `pusher:`.
    fn broadcast_as(&self) -> &str {
        Self::__NAME
    }

    /// The payload, a JSON object that every subscriber receives. Defaults to the event's `pub`
    /// fields, without those marked `#[event(skip)]`.
    ///
    /// # Errors
    ///
    /// Return an error, such as a serialization failure, to fail the dispatch. A value that
    /// isn't an object also fails the dispatch.
    fn broadcast_with(&self) -> Result<Value> {
        self.__payload()
    }

    /// New values for [live](crate::inertia::on) Inertia props, as a JSON object keyed by prop
    /// name. Pages apply the values without reloading the props. By default, the event carries no
    /// prop values.
    ///
    /// The values must be plain serializable data, not lazy or deferred props. The client reads a
    /// dotted key, such as `order.status`, as a nested prop. Props that don't listen for the event
    /// ignore its values, and a listening prop that has no value in the event reloads as usual.
    ///
    /// Every subscriber receives these values, so return only what each of them may see.
    ///
    /// # Errors
    ///
    /// Return an error, such as a serialization failure, to fail the dispatch. A value that
    /// isn't an object also fails the dispatch.
    #[cfg(feature = "inertia")]
    fn broadcast_props(&self) -> Result<Value> {
        Ok(Value::Object(serde_json::Map::new()))
    }

    /// Whether to broadcast this dispatch. Defaults to `true`. The event's listeners run either
    /// way.
    fn broadcast_when(&self) -> bool {
        true
    }
}

pub trait __Event: Send + Sync + 'static {
    const __NAME: &'static str;
    /// Serializes the event's broadcast payload.
    ///
    /// # Errors
    ///
    /// Fails when serializing the payload fails.
    fn __payload(&self) -> Result<Value>;
}

/// Validates a broadcast socket ID from the `X-Socket-ID` header.
///
/// # Errors
///
/// Fails with a `400` when `socket` doesn't have the form `digits.digits` or exceeds 200 bytes.
pub fn validate_socket(socket: &str) -> Result<()> {
    let valid = socket.len() <= 200
        && socket.split_once('.').is_some_and(|(left, right)| {
            !left.is_empty()
                && !right.is_empty()
                && left.bytes().all(|byte| byte.is_ascii_digit())
                && right.bytes().all(|byte| byte.is_ascii_digit())
        });
    if !valid {
        return Err(crate::abort_with(
            400,
            "A broadcast socket ID must have the form `digits.digits`.",
        ));
    }
    Ok(())
}

/// The channel authorization response that lets `socket` subscribe to `channel`, with a
/// presence member's `channel_data`.
pub fn grant(
    settings: &crate::config::broadcasting::Reverb,
    socket: &str,
    channel: &str,
    channel_data: Option<String>,
) -> Value {
    let signed = match &channel_data {
        Some(data) => format!("{socket}:{channel}:{data}"),
        None => format!("{socket}:{channel}"),
    };
    let signature = crate::crypt::hmac::sign(settings.secret.as_bytes(), [&signed]);
    let mut response = serde_json::json!({"auth": format!("{}:{signature}", settings.key)});
    if let Some(data) = channel_data {
        response["channel_data"] = Value::String(data);
    }

    response
}
