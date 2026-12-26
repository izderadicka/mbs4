pub mod auth;
pub mod ebook_format;
pub mod error;
pub mod events;
#[cfg(feature = "mcp")]
pub mod mcp;
pub mod rest_api;
pub mod search;
pub mod state;
pub mod store;
pub mod tts;
pub mod user;
pub(crate) mod util;

#[macro_export]
macro_rules! repository_from_request {
    ($repo:ty) => {
        impl axum::extract::FromRequestParts<$crate::state::AppState> for $repo {
            type Rejection = $crate::error::ApiError;

            fn from_request_parts(
                _parts: &mut http::request::Parts,
                state: &$crate::state::AppState,
            ) -> impl std::future::Future<Output = std::result::Result<Self, Self::Rejection>>
                   + core::marker::Send {
                futures::future::ready(std::result::Result::Ok(<$repo>::new(state.pool().clone())))
            }
        }
    };
}
