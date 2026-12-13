//! The dashboard's routes, which take laravel/telescope's paths, and the middleware that lets only
//! the users the gate allows reach them.

use laravel::http::{Middleware, Next, Request, Response};
use laravel::routing::Router;

use crate::TelescopeConfig;
use crate::api;
use crate::dashboard::home;
use crate::entry::EntryType;
use crate::recorder::{Core, own};

/// Registers the dashboard and its API on `route`, under `config.path` and on `config.domain`.
/// The service provider registers them in the `web` group, unless
/// [`TelescopeConfig::ignore_routes`] is set, in which case register them yourself, such as
/// inside a group with middleware of your own:
///
/// ```no_run
/// use laravel::Application;
/// use laravel_telescope::{Telescope, TelescopeConfig};
///
/// Application::configure()
///     .with_providers(|providers| {
///         providers.add(Telescope::new().configure(|config| config.ignore_routes = true));
///     })
///     .with_routing(|routing, config| {
///         let telescope = config.section::<TelescopeConfig>().clone();
///         routing.web(move |route| laravel_telescope::routes(route, &telescope));
///     });
/// ```
pub fn routes(route: &mut Router, config: &TelescopeConfig) {
    let path = format!("/{}", config.path.trim_matches('/'));
    let mut group = route.prefix(&path).middleware(Authorize);
    if !config.domain.is_empty() {
        group = group.domain(&config.domain);
    }
    group.group(|route| {
        route.prefix("/telescope-api").group(|route| {
            // Mail entries...
            route.post("/mail", |request| api::index(EntryType::Mail, request));
            route.get("/mail/{telescopeEntryId}", |request| {
                api::show(EntryType::Mail, request)
            });
            route.get("/mail/{telescopeEntryId}/preview", api::mail_preview);
            route.get("/mail/{telescopeEntryId}/download", api::mail_download);

            // Exception entries...
            route.post("/exceptions", |request| api::index(EntryType::Exception, request));
            route.get("/exceptions/{telescopeEntryId}", |request| {
                api::show(EntryType::Exception, request)
            });
            route.put("/exceptions/{telescopeEntryId}", api::resolve_exception);

            // Dump entries...
            route.post("/dumps", |request| api::index(EntryType::Dump, request));

            // Log entries...
            route.post("/logs", |request| api::index(EntryType::Log, request));
            route.get("/logs/{telescopeEntryId}", |request| api::show(EntryType::Log, request));

            // Notifications entries...
            route.post("/notifications", |request| api::index(EntryType::Notification, request));
            route.get("/notifications/{telescopeEntryId}", |request| {
                api::show(EntryType::Notification, request)
            });

            // Queue entries...
            route.post("/jobs", |request| api::index(EntryType::Job, request));
            route.get("/jobs/{telescopeEntryId}", |request| api::show(EntryType::Job, request));

            // Queue Batches entries...
            route.post("/batches", |request| api::index(EntryType::Batch, request));
            route.get("/batches/{telescopeEntryId}", |request| {
                api::show(EntryType::Batch, request)
            });

            // Events entries...
            route.post("/events", |request| api::index(EntryType::Event, request));
            route.get("/events/{telescopeEntryId}", |request| {
                api::show(EntryType::Event, request)
            });

            // Gates entries...
            route.post("/gates", |request| api::index(EntryType::Gate, request));
            route.get("/gates/{telescopeEntryId}", |request| {
                api::show(EntryType::Gate, request)
            });

            // Cache entries...
            route.post("/cache", |request| api::index(EntryType::Cache, request));
            route.get("/cache/{telescopeEntryId}", |request| {
                api::show(EntryType::Cache, request)
            });

            // Queries entries...
            route.post("/queries", |request| api::index(EntryType::Query, request));
            route.get("/queries/{telescopeEntryId}", |request| {
                api::show(EntryType::Query, request)
            });

            // Eloquent entries...
            route.post("/models", |request| api::index(EntryType::Model, request));
            route.get("/models/{telescopeEntryId}", |request| {
                api::show(EntryType::Model, request)
            });

            // Requests entries...
            route.post("/requests", |request| api::index(EntryType::Request, request));
            route.get("/requests/{telescopeEntryId}", |request| {
                api::show(EntryType::Request, request)
            });

            // View entries...
            route.post("/views", |request| api::index(EntryType::View, request));
            route.get("/views/{telescopeEntryId}", |request| {
                api::show(EntryType::View, request)
            });

            // Artisan Commands entries...
            route.post("/commands", |request| api::index(EntryType::Command, request));
            route.get("/commands/{telescopeEntryId}", |request| {
                api::show(EntryType::Command, request)
            });

            // Scheduled Commands entries...
            route.post("/schedule", |request| api::index(EntryType::ScheduledTask, request));
            route.get("/schedule/{telescopeEntryId}", |request| {
                api::show(EntryType::ScheduledTask, request)
            });

            // Redis Commands entries...
            route.post("/redis", |request| api::index(EntryType::Redis, request));
            route.get("/redis/{telescopeEntryId}", |request| {
                api::show(EntryType::Redis, request)
            });

            // Client Requests entries...
            route.post("/client-requests", |request| {
                api::index(EntryType::ClientRequest, request)
            });
            route.get("/client-requests/{telescopeEntryId}", |request| {
                api::show(EntryType::ClientRequest, request)
            });

            // Monitored Tags...
            route.get("/monitored-tags", api::monitored_tags);
            route.post("/monitored-tags", api::monitor_tag);
            route.post("/monitored-tags/delete", api::stop_monitoring_tag);

            // Toggle Recording...
            route.post("/toggle-recording", api::toggle_recording);

            // Clear Entries...
            route.delete("/entries", api::clear_entries);
        });

        route.get("/", home);
        route.get("/{*view}", home);
    });
}

/// Lets only the local environment, and the users the gate allows, reach the dashboard, as
/// laravel/telescope's `Authorize` middleware and `viewTelescope` gate do. Each request it lets
/// through is Telescope's own work, which isn't recorded.
pub(crate) struct Authorize;

impl Middleware for Authorize {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let Some(core) = Core::current() else {
            return Err(laravel::abort(403));
        };
        let allowed = core.config.local
            || match &core.config.authorize {
                Some(authorize) => own(authorize(&request)).await,
                None => false,
            };
        if !allowed {
            return Err(laravel::abort(403));
        }
        Ok(own(next.run(request)).await)
    }
}
