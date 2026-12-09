mod listeners;
mod scope;

pub(crate) use listeners::ProxyListeners;
#[cfg(test)]
pub(crate) use scope::ConnectionLifecycle;

#[cfg(test)]
#[path = "lifecycle_tests.rs"]
mod tests;
