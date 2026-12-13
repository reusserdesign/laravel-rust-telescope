//! Finding a request's authenticated user, whatever the application's user type, to show who made
//! each request.

use std::marker::PhantomData;

use http::request::Parts;
use laravel::auth::{Auth, Authenticatable};
use laravel::axum::extract::FromRequestParts as _;
use serde::Serialize;
use serde_json::Value;

use crate::config::BoxFuture;
use crate::recorder::User;

/// The application's users, without their type.
pub(crate) trait Users: Send + Sync {
    /// The request's user, or `None` for a guest.
    fn user<'a>(&'a self, parts: &'a mut Parts) -> BoxFuture<'a, Option<User>>;
}

pub(crate) struct UsersOf<U> {
    user: PhantomData<fn() -> U>,
}

impl<U> UsersOf<U> {
    pub(crate) const fn new() -> Self {
        Self { user: PhantomData }
    }
}

impl<U> Users for UsersOf<U>
where
    U: Authenticatable + Serialize,
{
    fn user<'a>(&'a self, parts: &'a mut Parts) -> BoxFuture<'a, Option<User>> {
        Box::pin(async move {
            let auth = Auth::<U>::from_request_parts(parts, &()).await.ok()?;
            let user = auth.user().await.ok()??;
            Some(describe(&user.auth_id(), &user))
        })
    }
}

/// The user's ID, name, and email, as laravel/telescope records them.
pub(crate) fn describe(id: &impl Serialize, user: &impl Serialize) -> User {
    let id = match serde_json::to_value(id) {
        Ok(Value::String(id)) => id,
        Ok(id) => id.to_string(),
        Err(_) => String::new(),
    };
    let fields = serde_json::to_value(user).ok();
    let text = |key: &str| {
        fields
            .as_ref()
            .and_then(|fields| fields.get(key))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    User {
        id,
        name: text("name"),
        email: text("email"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Serialize)]
    struct Member {
        name: &'static str,
        email: &'static str,
    }

    #[test]
    fn users_are_described_by_id_name_and_email() {
        let user = describe(
            &7,
            &Member {
                name: "Taylor",
                email: "taylor@example.com",
            },
        );
        assert_eq!(
            user,
            User {
                id: "7".to_owned(),
                name: Some("Taylor".to_owned()),
                email: Some("taylor@example.com".to_owned()),
            }
        );
        assert_eq!(describe(&"abc", &()).id, "abc");
    }
}
