//! A registered service: its type, who registered it, and how it's built.

use std::any::TypeId;
use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::{Container, Lazy};
use crate::error::Result;
use crate::type_map::Erased;

pub type Factory = Arc<dyn Fn(Container) -> BoxFuture<'static, Result<Erased>> + Send + Sync>;

pub enum Kind {
    Instance(Erased),
    Singleton(Factory, Lazy<Erased>),
    Transient(Factory),
}

impl std::fmt::Debug for Kind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Kind").finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Lifetime {
    Singleton,
    Transient,
}

#[derive(Debug)]
pub struct Binding {
    pub type_id: TypeId,
    pub name: &'static str,
    /// The provider that registered it, or `None` for the application.
    pub provider: Option<&'static str>,
    pub kind: Kind,
}
