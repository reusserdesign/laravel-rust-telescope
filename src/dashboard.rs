//! The dashboard: laravel/telescope's compiled Vue app and layout, served as one page.

use laravel::http::header::{CACHE_CONTROL, HeaderValue};
use laravel::http::{Request, Response};
use laravel::view::Html;
use serde_json::json;

use crate::recorder::{Core, paused};

/// The layout of laravel/telescope 5.x (`resources/views/layout.blade.php`). See
/// `dist/LICENSE.md`.
const LAYOUT: &str = include_str!("../resources/layout.html");

/// The dashboard of laravel/telescope 5.x, its compiled Vue app unchanged. See `dist/LICENSE.md`.
const APP_JS: &str = include_str!("../dist/app.js");
const APP_CSS: &str = include_str!("../dist/app.css");
const STYLES_CSS: &str = include_str!("../dist/styles.css");
const STYLES_DARK_CSS: &str = include_str!("../dist/styles-dark.css");

/// Serves the dashboard, a single-page application, on every path under the dashboard's path
/// that isn't the API's.
pub(crate) async fn home(request: Request) -> laravel::Result<Response> {
    let core = Core::current().ok_or_else(|| laravel::abort(404))?;
    let config = &core.config;
    let variables = json!({
        "path": config.path,
        "timezone": "UTC",
        "recording": !paused().await,
    });
    let name = laravel::config().app.name.clone();
    let token = request
        .session()
        .map(laravel::session::Session::token)
        .unwrap_or_default();
    let nonce = laravel::view::csp_nonce().unwrap_or_default();
    let page = render(&Page {
        title_suffix: if name.is_empty() {
            String::new()
        } else {
            format!(" - {name}")
        },
        csrf_token: token,
        nonce,
        variables: script_json(&variables.to_string()),
        night: config.night,
    });
    let mut response = Response::new(Html::raw(page));
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// What the layout shows.
struct Page {
    title_suffix: String,
    csrf_token: String,
    nonce: String,
    variables: String,
    night: bool,
}

/// Fills in the layout's markers in one pass, so nothing a value holds is read as a marker.
fn render(page: &Page) -> String {
    let nonce = if page.nonce.is_empty() {
        String::new()
    } else {
        format!(" nonce=\"{}\"", escape(&page.nonce))
    };
    let title = escape(&page.title_suffix);
    let token = escape(&page.csrf_token);
    let mut html = String::with_capacity(LAYOUT.len() + APP_JS.len() + APP_CSS.len() + STYLES_CSS.len());
    let mut rest = LAYOUT;
    while let Some(start) = rest.find("@@") {
        html.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("@@") else {
            html.push_str(&rest[start..]);
            rest = "";
            break;
        };
        match &after[..end] {
            "CSRF_TOKEN" => html.push_str(&token),
            "TITLE_SUFFIX" => html.push_str(&title),
            "NONCE" => html.push_str(&nonce),
            "APP_CSS" => html.push_str(APP_CSS),
            "STYLES_CSS" => html.push_str(if page.night { STYLES_DARK_CSS } else { STYLES_CSS }),
            "VARIABLES" => html.push_str(&page.variables),
            // Line endings are normalized, as `Telescope::js` does.
            "APP_JS" => html.push_str(&APP_JS.replace("\r\n", "\n").replace('\r', "\n")),
            other => {
                html.push_str("@@");
                html.push_str(other);
                html.push_str("@@");
            }
        }
        rest = &after[end + 2..];
    }
    html.push_str(rest);
    html
}

/// JSON safe to put in a `<script>`.
fn script_json(json: &str) -> String {
    json.replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
}

fn escape(text: &str) -> String {
    crate::watchers::escape_html(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(night: bool) -> String {
        render(&Page {
            title_suffix: " - Acme <Shop>".to_owned(),
            csrf_token: "token123".to_owned(),
            nonce: "abc".to_owned(),
            variables: script_json(r#"{"path":"telescope","x":"</script>"}"#),
            night,
        })
    }

    #[test]
    fn the_layout_is_filled_in() {
        let html = page(false);
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains(r#"<meta name="csrf-token" content="token123">"#));
        assert!(html.contains("<title>Telescope - Acme &lt;Shop&gt;</title>"));
        assert!(html.contains(r#"<style nonce="abc">"#));
        assert!(html.contains(r#"window.Telescope = {"path":"telescope","x":"\u003c/script\u003e"};"#));
        assert!(!html.contains("@@CSRF_TOKEN@@"));
        assert!(html.contains(STYLES_CSS));
        assert!(page(true).contains(STYLES_DARK_CSS));
    }
}
