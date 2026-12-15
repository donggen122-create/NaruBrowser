//! A published state shares its indexes and records with readers and with the next writer.
//! Changing a record copies only its index (keys and Arc handles) and that record.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, ops::Deref, sync::Arc};

#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Records<T>(Arc<BTreeMap<String, Arc<T>>>);

impl<T> Default for Records<T> {
    fn default() -> Self {
        Self(Arc::default())
    }
}

impl<T> Deref for Records<T> {
    type Target = BTreeMap<String, Arc<T>>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> Records<T> {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn get(&self, id: &str) -> Option<&T> {
        self.0.get(id).map(Arc::as_ref)
    }
    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.0.values().map(Arc::as_ref)
    }
    pub fn insert(&mut self, id: String, value: T) {
        Arc::make_mut(&mut self.0).insert(id, Arc::new(value));
    }
    pub fn get_mut(&mut self, id: &str) -> Option<&mut T>
    where
        T: Clone,
    {
        Arc::make_mut(&mut self.0).get_mut(id).map(Arc::make_mut)
    }
    pub fn retain(&mut self, keep: impl Fn(&str, &T) -> bool) {
        if self.iter().any(|(id, value)| !keep(id, value)) {
            Arc::make_mut(&mut self.0).retain(|id, value| keep(id, value));
        }
    }
    pub fn modify_where(&mut self, select: impl Fn(&T) -> bool, change: impl Fn(&mut T))
    where
        T: Clone,
    {
        if self.values().any(&select) {
            for value in Arc::make_mut(&mut self.0)
                .values_mut()
                .filter(|v| select(v))
            {
                change(Arc::make_mut(value));
            }
        }
    }
    pub fn differences<E>(
        &self,
        old: Option<&Self>,
        mut visit: impl FnMut(&str, Option<&T>, Option<&T>) -> Result<(), E>,
    ) -> Result<(), E> {
        if old.is_some_and(|old| Arc::ptr_eq(&self.0, &old.0)) {
            return Ok(());
        }
        for (id, value) in self.iter() {
            let prior = old.and_then(|map| map.0.get(id));
            if !prior.is_some_and(|prior| Arc::ptr_eq(prior, value)) {
                visit(id, prior.map(Arc::as_ref), Some(value))?;
            }
        }
        if let Some(old) = old {
            for (id, value) in old.iter().filter(|(id, _)| !self.contains_key(*id)) {
                visit(id, Some(value), None)?;
            }
        }
        Ok(())
    }
}
