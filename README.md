# Telescope for Laravel for Rust

A debug assistant for [Laravel for Rust](https://github.com/laravel/rust-framework), after [Laravel Telescope](https://github.com/laravel/telescope). It records the requests coming into your application, its console commands, scheduled tasks, queued jobs, exceptions, log lines, database queries, model changes, events, emails, notifications, cache operations, Redis commands, rendered views, authorization checks, dumps, and outgoing HTTP requests. What happens during one request, command, job, or scheduled task is grouped into a batch, and all of it shows in Telescope's own dashboard at `/telescope`.

The tables, routes, JSON API, commands, and dashboard are laravel/telescope's. The dashboard is Telescope 5.x's compiled Vue app, vendored unchanged in `dist/` (MIT, see `dist/LICENSE.md`).

## Install

```toml
[dependencies]
laravel-rust-telescope = "0.4"
```

The crate imports as `laravel_telescope`. It needs `laravel-rust` 0.4, with a database, and Rust 1.99.

Register the service provider in `src/app.rs`:

```rust
use laravel_telescope::Telescope;

use crate::models::User;

Application::configure()
    .with_providers(|providers| {
        providers.add(
            Telescope::new()
                .users::<User>()
                .configure(|config| {
                    config.gate(|user: &User| user.email == "taylor@laravel.com");
                }),
        );
    })
```

Then run the migrations, and open `/telescope`:

```shell
laravel migrate
laravel telescope:install
```

In the local environment (`APP_ENV=local`), anyone may open the dashboard and every entry is stored. Elsewhere, only the users `gate` allows may open it, as the `viewTelescope` gate does, and only reported exceptions, failed requests and jobs, scheduled tasks, and entries with a monitored tag are stored, as the `TelescopeServiceProvider` stub's filter does. `authorize` takes the request instead of the user, for checks that need more.

`users` shows who made each request, by ID, name, and email (from the user's `Serialize` fields), and tags the batch's entries `Auth:<id>`. The user is the one the session or a request guard authenticates for the route.

## Configuration

| Variable | Default | |
| --- | --- | --- |
| `TELESCOPE_ENABLED` | `true` | The master switch. Off, nothing is recorded and there is no dashboard. |
| `TELESCOPE_PATH` | `telescope` | |
| `TELESCOPE_DOMAIN` | none | The host the dashboard answers on. Requests to it aren't recorded. |
| `TELESCOPE_DB_CONNECTION` | the default connection | A connection from `config.database` for the tables |
| `TELESCOPE_RESPONSE_SIZE_LIMIT` | `64` | The largest response body kept, in kilobytes |
| `TELESCOPE_DUMP_WATCHER_ALWAYS` | `false` | Record dumps even when the dumps screen isn't open |
| `TELESCOPE_CACHE_WATCHER`, `TELESCOPE_CLIENT_REQUEST_WATCHER`, `TELESCOPE_COMMAND_WATCHER`, `TELESCOPE_DUMP_WATCHER`, `TELESCOPE_EVENT_WATCHER`, `TELESCOPE_EXCEPTION_WATCHER`, `TELESCOPE_GATE_WATCHER`, `TELESCOPE_JOB_WATCHER`, `TELESCOPE_LOG_WATCHER`, `TELESCOPE_MAIL_WATCHER`, `TELESCOPE_MODEL_WATCHER`, `TELESCOPE_NOTIFICATION_WATCHER`, `TELESCOPE_QUERY_WATCHER`, `TELESCOPE_REDIS_WATCHER`, `TELESCOPE_REQUEST_WATCHER`, `TELESCOPE_SCHEDULE_WATCHER`, `TELESCOPE_VIEW_WATCHER` | `true` | Turn each watcher on or off |

The rest of `config/telescope.php` is the `TelescopeConfig` section, set with `Telescope::configure` or `with_config`: `only_paths`, `ignore_paths`, `ignore_commands`, `ignore_routes`, `chunk`, and each watcher's options (`watchers.query.slow`, `watchers.log.level`, `watchers.cache.ignore`, `watchers.client_request.ignore_hosts`, `watchers.event.ignore`, `watchers.gate.ignore_abilities`, `watchers.model.events`, `watchers.request.ignore_http_methods`, `watchers.request.ignore_status_codes`, ...). What the `Telescope::` methods set in PHP are methods of `TelescopeConfig`:

| PHP | Rust |
| --- | --- |
| `Gate::define('viewTelescope', ...)` | `config.gate(\|user: &User\| ...)`, or `config.authorize(\|request\| ...)` |
| `Telescope::filter(...)`, `filterBatch(...)` | `config.filter(\|entry\| ...)`, `config.filter_batch(\|entries\| ...)` |
| `Telescope::tag(...)` | `config.tag(\|entry\| vec![...])` |
| `Telescope::afterStoring(...)` | `config.after_storing(\|entries, batch_id\| ...)` |
| `Telescope::hideRequestHeaders`, `hideRequestParameters`, `hideResponseParameters` | `config.hide_request_headers([...])`, `hide_request_parameters([...])`, `hide_response_parameters([...])` |
| `Telescope::night()` | `config.night = true` |

```rust
Telescope::new().configure(|config| {
    config.watchers.query.slow = std::time::Duration::from_millis(50);
    config.ignore_paths.push("health*".to_owned());
    config.filter(|entry| entry.is_reportable_exception() || entry.is_slow_query() || entry.has_monitored_tag());
    config.tag(|entry| if entry.is_log() { vec!["logged".to_owned()] } else { Vec::new() });
})
```

## Watchers

Each request, command, job, and scheduled task runs in a `tracing` span of its own, and the package's layer gives each one a batch: whatever is recorded inside the span joins it, and the batch is stored once that work ends. Entries come from the framework's own events and spans wherever it has them:

| Watcher | Source |
| --- | --- |
| Requests | Global middleware, first in the stack, plus `web` and `api` group middleware for the route, user, and session |
| Commands | The console's `Command finished` line, inside the command's span |
| Schedule | `schedule::events::ScheduledTaskFinished` and `ScheduledTaskFailed` |
| Jobs | `queue::events::JobProcessed`, and `JobFailed` for the error |
| Exceptions | The error reporter (`Errors::report_all`), which receives request, job, command, and task failures and `laravel::report` |
| Logs | Every other line at or above `watchers.log.level` (`error`) |
| Queries | The database's query listener (`DatabaseManager::listen`), with the connection, driver, bindings, duration, and the application's file and line that ran the query |
| Models | `model::Created`, `Updated`, and `Deleted` of the models `Telescope::watch_model::<M>()` names |
| Events | The events of the types `Telescope::watch_event::<E>()` names |
| Mail | The mailer's `mail.render` and `mail.send` spans, and the log mailer's (`MAIL_MAILER=log`) lines with the addresses, subject, and body |
| Cache | The cache's `Cache hit`, `Cache missed`, `Cache key written`, and `Cache key forgotten` lines |
| Redis | The `Redis command executed` line |
| Views | The `View rendered` line |
| HTTP Client | The HTTP client's `http_client` span |
| Gates | `laravel_telescope::record_gate(ability, allowed, arguments)` |
| Notifications | `laravel_telescope::record_notification::<N>(notifiable, channel, queued)` |
| Dumps | `laravel_telescope::dump(&value)`, while the dumps screen is open |

```rust
Telescope::new()
    .watch_model::<User>()
    .watch_model::<Order>()
    .watch_event::<OrderShipped>()
```

The service provider adds the layer to the application's log layers, which `Application::run` installs, and the layer sees debug lines whatever `LOG_LEVEL` is. Telescope's own work, such as storing entries and serving the dashboard, isn't recorded.

## Dashboard

Under `TELESCOPE_PATH` in the `web` group, behind the authorization:

| Route | |
| --- | --- |
| `GET /telescope/{view...}` | The dashboard |
| `POST /telescope/telescope-api/{type}` | A list of entries, with `tag`, `before`, `take`, and `family_hash`, for `requests`, `commands`, `schedule`, `jobs`, `batches`, `cache`, `dumps`, `events`, `exceptions`, `gates`, `client-requests`, `logs`, `mail`, `models`, `notifications`, `queries`, `redis`, and `views` |
| `GET /telescope/telescope-api/{type}/{id}` | An entry and its batch |
| `PUT /telescope/telescope-api/exceptions/{id}` | Mark an exception resolved |
| `GET /telescope/telescope-api/mail/{id}/preview`, `.../download` | An email's HTML, and its `.eml` |
| `GET`, `POST /telescope/telescope-api/monitored-tags`, `POST .../monitored-tags/delete` | Monitored tags |
| `POST /telescope/telescope-api/toggle-recording` | Pause or resume recording |
| `DELETE /telescope/telescope-api/entries` | Delete every entry |

To put the dashboard behind middleware of your own, set `ignore_routes` and register `laravel_telescope::routes` yourself:

```rust
.with_routing(|routing, config| {
    let telescope = config.section::<TelescopeConfig>().clone();
    routing.web(move |route| {
        route.middleware(Authenticate).group(|route| laravel_telescope::routes(route, &telescope));
    });
})
```

`laravel_telescope::entries`, `find`, and `monitoring` read the stored entries from code, as the dashboard does.

## Commands

| Command | |
| --- | --- |
| `telescope:install` | Check the tables exist, and say where the dashboard is |
| `telescope:prune [--hours=24] [--keep-exceptions]` | Delete older entries |
| `telescope:clear` | Delete every entry and monitored tag |
| `telescope:pause`, `telescope:resume` | Pause recording for up to 30 days, or resume it |
| `telescope:list [type] [--tag=] [--batch=] [--family=] [--limit=20] [--before=] [--json]` | List the latest entries |

## Pruning

Telescope's tables grow quickly. Schedule `telescope:prune` to delete entries older than `--hours` (24 by default), a chunk of `chunk` (1000) entries and their tags at a time; `--keep-exceptions` keeps exceptions:

```rust
.with_schedule(|schedule, _| {
    schedule.command("telescope:prune --hours=48").daily();
})
```

## Differences from laravel/telescope

- Laravel for Rust has no listener of every event and dispatches model events per type, so the event and model watchers record the types `watch_event` and `watch_model` name. Events show no listeners.
- Laravel for Rust's gates, notifications, and dumps have no hook to watch, so `record_gate`, `record_notification`, and `dump` record them where the application calls them. Emails a notification sends show under Mail. Queued job batches have no event either, so the batch watcher records nothing and its page says the watcher is off.
- Laravel for Rust keeps secrets out of its logs and spans, so a query's bindings show only when the query bound them with `bind_visible` (others show their type, such as `<String>`), cache entries have no values, outgoing requests have no headers, payloads, or response bodies, and Redis commands have no arguments. Emails sent through a mailer other than `log` show only their mailable, mailer, and recipients count. A view has no data or composers, and its path is guessed from its name.
- Jobs are recorded when a worker runs them, not when they're dispatched, so a job has no pending entry, and its data isn't shown. A job run on the sync connection is part of the batch that ran it.
- Commands show their arguments when the process's command line holds them.
- Exceptions are Rust errors: the class is the error's type, the location is where it was created or where a panic happened, and the trace is the backtrace's frames when `RUST_BACKTRACE` captured one. The family groups occurrences by location.
- A request's controller action is its handler's path, such as `app::http::handlers::orders::show`; its middleware isn't listed; its memory is the process's peak resident memory; and its payload is read from JSON, form, and plain-text bodies up to 1 MB. Streamed responses aren't read.
- Settings come from the environment and `TelescopeConfig`, so `telescope:install` publishes nothing, and there is no `telescope:publish`. `telescope:show`, the `TELESCOPE_QUEUE_*` settings (for pending job updates), and storage drivers other than the database aren't ported.

## Testing

Tests don't run the application's logger, so call `laravel_telescope::testing::install()` before a test application handles anything, then read what was stored:

```rust
#[laravel::test]
async fn orders_are_recorded() {
    laravel_telescope::testing::install();
    let app = app::testing::configure().create();
    app.command("migrate").await.assert_successful();

    app.get("/orders").await.assert_ok();

    let requests = app
        .scope(async || laravel_telescope::entries(&EntryQuery::new().of_type(EntryType::Request)).await)
        .await
        .unwrap();
    assert_eq!(requests.len(), 1);
}
```

Commands and work outside a request are stored in the background, so wait for their entries.

Run the package's own tests with:

```shell
cargo test --all-features
```

They use SQLite in memory. To run them on PostgreSQL or MySQL, name a database in `TELESCOPE_TEST_DATABASE_URL`, and they run in numbered copies of it, which they create and wipe:

```shell
TELESCOPE_TEST_DATABASE_URL=postgres://postgres@127.0.0.1/telescope cargo test --all-features
```

## License

MIT. Ported from [laravel/telescope](https://github.com/laravel/telescope), MIT, Copyright (c) Taylor Otwell, whose dashboard is vendored in `dist/`.
