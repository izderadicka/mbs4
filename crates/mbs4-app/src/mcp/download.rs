use std::sync::Arc;

use axum::{
    extract::{Path, State},
    response::{IntoResponse, Response},
};
use http::{header::CONTENT_DISPOSITION, HeaderValue};
use mbs4_auth::mcp::{DownloadKind, McpTokenManager};
use mbs4_dal::{format::FormatRepository, source::SourceRepository};
use mbs4_store::{text_path, StorePrefix, ValidPath};
use tracing::debug;

use crate::{
    error::{ApiError, ApiResult},
    state::AppState,
    store::download::download_file,
};

#[derive(Clone)]
pub(super) struct DownloadState {
    pub app: AppState,
    pub tokens: Arc<McpTokenManager>,
}

pub(super) async fn download(
    State(DownloadState { app, tokens }): State<DownloadState>,
    Path(token): Path<String>,
) -> ApiResult<Response> {
    let claim = tokens.validate_download(&token).map_err(|e| {
        debug!("Invalid download link: {e}");
        ApiError::DeniedAccess("Download link is invalid or expired".into())
    })?;
    let source = SourceRepository::new(app.pool().clone())
        .get(claim.source_id)
        .await?;
    if source.version != claim.version {
        debug!("Source {} was changed after the link was issued", source.id);
        return Err(ApiError::ResourceNotFound("Linked file".into()));
    }
    let formats = FormatRepository::new(app.pool().clone());
    match claim.kind {
        DownloadKind::Original => {
            let path = ValidPath::new(source.location)?;
            let response = download_file(app, path, formats, StorePrefix::Books, true).await?;
            Ok(response.into_response())
        }
        DownloadKind::Text => {
            let path = text_path(source.id).without_prefix(StorePrefix::Texts)?;
            let mut response = download_file(app, path, formats, StorePrefix::Texts, true)
                .await?
                .into_response();
            let name = file_name(&source.location, claim.kind);
            if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
                response.headers_mut().insert(CONTENT_DISPOSITION, value);
            }
            Ok(response)
        }
    }
}

pub(super) fn file_name(location: &str, kind: DownloadKind) -> String {
    let name = location.rsplit('/').next().unwrap_or(location);
    match kind {
        DownloadKind::Original => name.to_string(),
        DownloadKind::Text => {
            let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
            format!("{stem}.md")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_file_name() {
        let location = "Doyle/Holmes 1.2(en)/Doyle - Holmes 1.2.epub";
        assert_eq!(
            file_name(location, DownloadKind::Original),
            "Doyle - Holmes 1.2.epub"
        );
        assert_eq!(
            file_name(location, DownloadKind::Text),
            "Doyle - Holmes 1.2.md"
        );
        assert_eq!(file_name("book", DownloadKind::Text), "book.md");
    }
}
