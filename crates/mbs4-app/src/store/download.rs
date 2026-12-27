use axum::{
    body::Body,
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode},
    response::IntoResponse,
};
use mbs4_dal::{ebook::EbookRepository, format::FormatRepository};
use mbs4_store::{error::StoreResult, Store, StorePrefix, ValidPath};
use mbs4_types::utils::file_ext;
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use tokio::fs;

use crate::{error::ApiError, state::AppState};

const NOSNIFF_HEADER: HeaderName = HeaderName::from_static("x-content-type-options");
/// Characters to encode in the `filename*` parameter (RFC 8187)
const FILE_NAME_ENCODED: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

fn icon_path(icon_id: i64) -> StoreResult<ValidPath> {
    Ok(ValidPath::new(format!("{icon_id}.png"))?.with_prefix(StorePrefix::Icons))
}

async fn create_and_save_icon(
    state: &AppState,
    cover: String,
    icon_id: i64,
) -> Result<Vec<u8>, ApiError> {
    let store = state.store();
    let cover_path = store.local_path(&ValidPath::new(cover)?.with_prefix(StorePrefix::Books));

    if let Some(path) = cover_path {
        if let Ok(true) = fs::try_exists(&path).await {
            let icon_data = tokio::task::spawn_blocking(move || {
                // blocking call
                mbs4_image::scale_icon(path)
            })
            .await??;
            store
                .store_data_overwrite(&icon_path(icon_id)?, &icon_data)
                .await?;
            return Ok(icon_data);
        }
    }

    Err(ApiError::InternalError("Error creating icon".into()))
}

pub async fn get_icon(
    state: AppState,
    icon_id: i64,
    repository: EbookRepository,
) -> Result<impl IntoResponse, ApiError> {
    let store = state.store();
    let path = icon_path(icon_id)?;

    let exiting_stream = store.load_data(&path).await;

    let body = match exiting_stream {
        Ok(stream) => Body::from_stream(stream),
        Err(mbs4_store::error::StoreError::NotFound(_)) => match repository.get(icon_id).await {
            Ok(ebook) => match ebook.cover {
                Some(cover) => {
                    let icon_data = create_and_save_icon(&state, cover, icon_id).await?;
                    Body::from(icon_data)
                }
                None => return Err(ApiError::ResourceNotFound("Cover".to_string())),
            },
            Err(mbs4_dal::error::Error::RecordNotFound(_)) => {
                return Err(ApiError::ResourceNotFound("Cover".to_string()));
            }

            Err(e) => return Err(e.into()),
        },
        Err(e) => return Err(e.into()),
    };

    let mut headers = HeaderMap::new();
    let mime = "image/png";
    headers.insert(http::header::CONTENT_TYPE, mime.parse().unwrap());
    headers.insert(NOSNIFF_HEADER, HeaderValue::from_static("nosniff"));

    Ok((StatusCode::OK, headers, body))
}

/// Value of `Content-Disposition`. Names that cannot be sent as they are get an ASCII fallback
/// and the exact name in `filename*`.
pub fn attachment(file_name: &str) -> HeaderValue {
    let fallback: String = file_name
        .chars()
        .map(|c| match c {
            '"' | '\\' => '_',
            ' '..='~' => c,
            _ => '_',
        })
        .collect();
    let mut value = format!("attachment; filename=\"{fallback}\"");
    if fallback != file_name {
        let encoded = utf8_percent_encode(file_name, FILE_NAME_ENCODED);
        value.push_str(&format!("; filename*=UTF-8''{encoded}"));
    }
    HeaderValue::from_str(&value).expect("only printable ASCII characters")
}

pub async fn download_file(
    state: AppState,
    path: ValidPath,
    repository: FormatRepository,
    path_prefix: StorePrefix,
    as_attachment: bool,
) -> Result<impl IntoResponse, ApiError> {
    let path = path.with_prefix(path_prefix);
    let store = state.store();
    let data = store.load_data(&path).await?;
    let size = store.size(&path).await?;
    let body = Body::from_stream(data);
    let mut headers = HeaderMap::new();

    let ext = file_ext(path.as_ref());

    let mut content_type = None;
    if let Some(ext) = ext.as_ref() {
        content_type = repository
            .get_by_extension(ext)
            .await
            .ok()
            .map(|f| f.mime_type);
    }

    // .and_then(|s| repository.get_by_extension(&s).await.ok()).map(|f| f.mime_type).unwrap_or_else(|| "application/octet-stream".to_string());
    let mime = content_type
        .or_else(|| {
            ext.as_ref()
                .and_then(|ext| new_mime_guess::from_ext(ext).first().map(|m| m.to_string()))
        })
        .unwrap_or_else(|| "application/octet-stream".to_string());

    headers.insert(
        http::header::CONTENT_TYPE,
        mime.parse().unwrap(), // safe as MIME is ASCII
    );

    headers.insert(
        http::header::CONTENT_LENGTH,
        size.to_string().parse().unwrap(), // safe - number is ASCII
    );

    headers.insert(NOSNIFF_HEADER, HeaderValue::from_static("nosniff"));

    if as_attachment {
        let file_name = path.as_ref().rsplit('/').next().unwrap_or_default();
        headers.insert(http::header::CONTENT_DISPOSITION, attachment(file_name));
    } else {
        // Untrusted files served inline: neutralize any active content even if rendered.
        headers.insert(
            http::header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("sandbox; default-src 'none'"),
        );
    }

    Ok((StatusCode::OK, headers, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_attachment() {
        for (name, expected) in [
            ("a b's (1).txt", "attachment; filename=\"a b's (1).txt\""),
            (
                "č.txt",
                "attachment; filename=\"_.txt\"; filename*=UTF-8''%C4%8D.txt",
            ),
            (
                "a\"; b\\\n*'.txt",
                "attachment; filename=\"a_; b__*'.txt\"; filename*=UTF-8''a%22%3B%20b%5C%0A%2A%27.txt",
            ),
        ] {
            assert_eq!(attachment(name), expected);
        }
    }
}
