use std::fmt;
use std::future::{Future, IntoFuture};
use std::marker::PhantomData;
use std::pin::Pin;

use ::redis::{Cmd, FromRedisValue, Script, ToRedisArgs};

use super::Connection;
use crate::Result;

/// A command that [`Connection::command`] is building. Add arguments with [`arg`](Self::arg), then `.await` it
/// for the reply, decoded as `T`.
#[must_use = "a command does nothing until it's awaited"]
pub struct PendingCommand<T> {
    connection: Connection,
    cmd: Cmd,
    reply: PhantomData<fn() -> T>,
}

impl<T> fmt::Debug for PendingCommand<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingCommand")
            .field("connection", &self.connection)
            .finish_non_exhaustive()
    }
}

impl<T> PendingCommand<T> {
    pub(super) fn new(connection: Connection, name: &str) -> Self {
        Self {
            connection,
            cmd: ::redis::cmd(name),
            reply: PhantomData,
        }
    }

    /// Add an argument. A collection, such as a `Vec`, adds one argument per item.
    pub fn arg(mut self, arg: impl ToRedisArgs) -> Self {
        self.cmd.arg(arg);
        self
    }
}

impl<T: FromRedisValue + Send + 'static> IntoFuture for PendingCommand<T> {
    type Output = Result<T>;
    type IntoFuture = Pin<Box<dyn Future<Output = Result<T>> + Send>>;

    fn into_future(mut self) -> Self::IntoFuture {
        Box::pin(async move { Ok(self.cmd.query_async(&mut self.connection).await?) })
    }
}

/// A Lua script that [`Connection::eval`] is building. Add keys with [`key`](Self::key) and other values with
/// [`arg`](Self::arg), then `.await` it for the script's return value, decoded as `T`.
#[must_use = "a script does nothing until it's awaited"]
pub struct PendingScript<T> {
    connection: Connection,
    script: Script,
    keys: Vec<Vec<u8>>,
    args: Vec<Vec<u8>>,
    reply: PhantomData<fn() -> T>,
}

impl<T> fmt::Debug for PendingScript<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingScript")
            .field("connection", &self.connection)
            .field("hash", &self.script.get_hash())
            .finish_non_exhaustive()
    }
}

impl<T> PendingScript<T> {
    pub(super) fn new(connection: Connection, source: &str) -> Self {
        Self {
            connection,
            script: Script::new(source),
            keys: Vec::new(),
            args: Vec::new(),
            reply: PhantomData,
        }
    }

    /// Add a key, which the script reads from `KEYS`. A collection, such as a `Vec`, adds one key per item.
    pub fn key(mut self, key: impl ToRedisArgs) -> Self {
        key.write_redis_args(&mut self.keys);
        self
    }

    /// Add a value, which the script reads from `ARGV`. A collection, such as a `Vec`, adds one value per item.
    pub fn arg(mut self, arg: impl ToRedisArgs) -> Self {
        arg.write_redis_args(&mut self.args);
        self
    }
}

impl<T: FromRedisValue + Send + 'static> IntoFuture for PendingScript<T> {
    type Output = Result<T>;
    type IntoFuture = Pin<Box<dyn Future<Output = Result<T>> + Send>>;

    fn into_future(mut self) -> Self::IntoFuture {
        Box::pin(async move {
            let reply = self
                .script
                .key(&self.keys)
                .arg(&self.args)
                .invoke_async(&mut self.connection)
                .await?;

            Ok(reply)
        })
    }
}
