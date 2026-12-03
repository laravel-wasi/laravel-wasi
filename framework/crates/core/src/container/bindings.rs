//! The services a registrar has been given, before the application builds its container.

use std::any::{TypeId, type_name};
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::Arc;

use super::binding::{Binding, Factory, Kind, Lifetime};
use super::{Container, Lazy};
use crate::config::Config;
use crate::error::Result;
use crate::type_map::Erased;

/// The service registrations of a `Registrar`, with the final configuration. The framework's
/// lower crates register their services here, because the registrar sits above them.
pub struct Bindings {
    config: Arc<Config>,
    pub bindings: Vec<Binding>,
    /// The provider that is registering, or `None` for the application.
    pub provider: Option<&'static str>,
    /// While a crate is discovered, which of its registrations bound each key, to catch two binding the same one.
    pub discovering: Option<HashMap<TypeId, &'static str>>,
    /// Keys bound by two discovered registrations in the same crate, as startup errors.
    pub conflicts: Vec<String>,
}

impl Bindings {
    #[must_use]
    pub const fn new(config: Arc<Config>) -> Self {
        Self {
            config,
            bindings: Vec::new(),
            provider: None,
            discovering: None,
            conflicts: Vec::new(),
        }
    }

    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    #[must_use]
    pub fn is_bound<T: ?Sized + 'static>(&self) -> bool {
        self.bindings.iter().any(|binding| binding.type_id == TypeId::of::<T>())
    }

    pub fn instance<T: Send + Sync + 'static>(&mut self, service: T) -> &mut Self {
        self.instance_as(Arc::new(service))
    }

    pub fn instance_as<T: ?Sized + Send + Sync + 'static>(&mut self, service: Arc<T>) -> &mut Self {
        self.register::<T>(Kind::Instance(Arc::new(service)))
    }

    pub fn singleton<T, F, Fut>(&mut self, factory: F) -> &mut Self
    where
        T: Send + Sync + 'static,
        F: Fn(Container) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        self.factory(
            move |app| {
                let built = factory(app);
                async move { built.await.map(Arc::new) }
            },
            Lifetime::Singleton,
        )
    }

    pub fn factory<T, F, Fut>(&mut self, factory: F, lifetime: Lifetime) -> &mut Self
    where
        T: ?Sized + Send + Sync + 'static,
        F: Fn(Container) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Arc<T>>> + Send + 'static,
    {
        let factory: Factory = Arc::new(move |container| {
            let built = factory(container);
            Box::pin(async move { Ok(Arc::new(built.await?) as Erased) })
        });

        self.register::<T>(match lifetime {
            Lifetime::Singleton => Kind::Singleton(factory, Lazy::default()),
            Lifetime::Transient => Kind::Transient(factory),
        })
    }

    fn register<T: ?Sized + 'static>(&mut self, kind: Kind) -> &mut Self {
        let binding = Binding {
            type_id: TypeId::of::<T>(),
            name: type_name::<T>(),
            provider: self.provider,
            kind,
        };

        if let (Some(discovering), Some(registered_by)) = (&mut self.discovering, self.provider)
            && let Some(previous) = discovering.insert(binding.type_id, registered_by)
        {
            self.conflicts.push(format!(
                "`{}` is registered by both `{previous}` and `{registered_by}`",
                binding.name
            ));
        }

        match self
            .bindings
            .iter_mut()
            .find(|existing| existing.type_id == binding.type_id)
        {
            Some(existing) => *existing = binding,
            None => self.bindings.push(binding),
        }

        self
    }
}

impl fmt::Debug for Bindings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.bindings.iter().map(|binding| binding.name))
            .finish()
    }
}
