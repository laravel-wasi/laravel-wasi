use std::any::TypeId;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use crate::type_map::Erased;

/// What the rest of the framework keeps for one context or one request: a value per type, created
/// the first time it's asked for. The session, for example, keeps a request's session here.
#[derive(Default)]
pub(crate) struct Locals(Mutex<HashMap<TypeId, Erased>>);

impl Locals {
    pub(crate) fn get<T: Default + Send + Sync + 'static>(&self) -> Arc<T> {
        let mut values = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let value = values
            .entry(TypeId::of::<T>())
            .or_insert_with(|| Arc::new(T::default()));

        Arc::clone(value).downcast().expect("a local has its key's type")
    }
}
