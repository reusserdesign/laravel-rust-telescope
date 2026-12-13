//! Helpers for tests of an application with Telescope installed.

use std::sync::Once;

use tracing_subscriber::Registry;
use tracing_subscriber::layer::SubscriberExt as _;

use crate::TelescopeLayer;

/// Installs a `tracing` subscriber with the [`TelescopeLayer`] as the process's default, once.
///
/// An application records its work through the layer that `Application::run` installs with the
/// application's logger. Tests don't run the logger, so install the layer before the first test
/// application handles anything. It does nothing when the process already has a default
/// subscriber.
///
/// ```no_run
/// laravel_telescope::testing::install();
/// ```
pub fn install() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let subscriber = Registry::default().with(TelescopeLayer::new());
        let _ = tracing::subscriber::set_global_default(subscriber);
    });
}
