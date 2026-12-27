#[cfg_attr(not(feature = "openapi"), allow(unused_imports))]
use mbs4_dal::ebook::{Ebook, EbookRepository, EbookShort};
use mbs4_types::claim::Role;

use crate::{auth::token::RequiredRolesLayer, crud_api, publish_api_docs, state::AppState};
#[allow(unused_imports)]
use axum::routing::{delete, get, post, put};

crate::repository_from_request!(mbs4_dal::ebook_rating::EbookRatingRepository);

#[derive(serde::Deserialize, serde::Serialize, Debug, garde::Validate)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct EbookFileInfo {
    #[garde(length(min = 1, max = 255))]
    pub uploaded_file: String,
    #[garde(range(min = 1, max = i64::MAX as u64))]
    pub size: u64,
    #[garde(length(min = 1, max = 255))]
    pub hash: String,
    #[garde(range(min = 0.0, max = 100.0))]
    pub quality: Option<f32>,
}

#[derive(serde::Deserialize, serde::Serialize, Debug, garde::Validate)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct EbookCoverInfo {
    #[garde(length(min = 1, max = 255))]
    pub cover_file: Option<String>,
    #[garde(range(min = 0))]
    pub ebook_id: i64,
    #[garde(range(min = 1))]
    pub ebook_version: i64,
}

#[derive(serde::Deserialize, Debug, garde::Validate)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct EbookMergeRequest {
    #[garde(range(min = 1))]
    ebook_id: i64,
}

#[derive(serde::Deserialize, Debug, garde::Validate)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct RateEbookRequest {
    #[garde(range(min = 0.0, max = 100.0))]
    pub rating: f32,
    #[garde(length(max = 1000))]
    pub description: Option<String>,
}

publish_api_docs!(
    crud_api_extra::create,
    crud_api_extra::update,
    crud_api_extra::delete,
    crud_api_extra::ebook_sources,
    crud_api_extra::create_source_for_upload,
    crud_api_extra::update_ebook_cover,
    crud_api_extra::ebook_conversions,
    crud_api_extra::merge,
    crud_api_extra::rate_ebook,
    crud_api_extra::delete_ebook_rating,
    crud_api_extra::get_my_rating,
    crud_api_extra::list_ratings
);
crud_api!(Ebook, RO);

mod crud_api_extra {
    use axum::{
        extract::{Path, Query, State},
        response::IntoResponse,
        Json,
    };
    use axum_valid::Garde;
    use http::StatusCode;
    #[cfg_attr(not(feature = "openapi"), allow(unused_imports))]
    use mbs4_dal::ebook::{CreateEbook, Ebook, EbookRepository, UpdateEbook};
    use mbs4_dal::{
        conversion::{self, ConversionRepository, EbookConversion},
        ebook_rating::{EbookRating, EbookRatingRepository},
        format,
        source::{self, CreateSource, SourceRepository},
    };
    use mbs4_store::{
        delete_cached_text, error::StoreError, file_store::indexed_name, Store as _, StorePrefix,
        ValidPath,
    };
    use mbs4_types::{claim::ApiClaim, utils::file_ext};
    use tracing::debug;

    use crate::{
        error::{ApiError, ApiResult},
        rest_api::{
            ebook::{EbookCoverInfo, EbookFileInfo, EbookMergeRequest},
            Paging,
        },
        state::AppState,
        util::cleanup_file_on_error,
    };

    #[cfg_attr(feature = "openapi",  utoipa::path(post, path = "", tag = "Ebook", operation_id = "createEbook",
    responses((status = StatusCode::CREATED, description = "Created Ebook", body = Ebook))))]
    pub async fn create(
        repository: EbookRepository,
        State(state): State<AppState>,
        api_user: ApiClaim,
        Garde(Json(mut payload)): Garde<Json<CreateEbook>>,
    ) -> ApiResult<impl IntoResponse> {
        payload.created_by = Some(api_user.sub);
        let record = repository.create(payload).await?;
        if let Err(e) = state.search().index_book(record.clone(), false) {
            tracing::error!("Failed to index book: {}", e);
        }

        Ok((StatusCode::CREATED, Json(record)))
    }

    #[cfg_attr(feature = "openapi",  utoipa::path(put, path = "/{id}", tag = "Ebook", operation_id = "updateEbook",
    responses((status = StatusCode::OK, description = "Updated Ebook", body = Ebook))))]
    pub async fn update(
        Path(id): Path<i64>,
        repository: EbookRepository,
        State(state): State<AppState>,
        Garde(Json(payload)): Garde<Json<UpdateEbook>>,
    ) -> ApiResult<impl IntoResponse> {
        let record = repository.update(id, payload).await?;
        if let Err(e) = state.search().index_book(record.clone(), true) {
            tracing::error!("Failed to index book: {}", e);
        }

        Ok((StatusCode::OK, Json(record)))
    }

    #[cfg_attr(
        feature = "openapi",
        utoipa::path(delete, path = "/{id}", tag = "Ebook", operation_id = "deleteEbook",)
    )]
    pub async fn delete(
        Path(id): Path<i64>,
        repository: EbookRepository,
        sources_repository: SourceRepository,
        conversions_repository: ConversionRepository,
        State(state): State<AppState>,
    ) -> ApiResult<impl IntoResponse> {
        let cover_file = repository.get(id).await?.cover;
        let sources = sources_repository.list_for_ebook(id).await?;

        let conversions_files = conversions_repository
            .list_for_ebook(id)
            .await?
            .into_iter()
            .map(|c| c.location);

        repository.delete(id).await?;

        //delete cover
        if let Some(cover_file) = cover_file {
            let res = async {
                let path = ValidPath::new(cover_file)?.with_prefix(mbs4_store::StorePrefix::Books);
                state.store().delete(&path).await?;
                Ok::<_, anyhow::Error>(())
            }
            .await;
            if let Err(e) = res {
                tracing::error!("Failed to delete cover file: {}", e);
            }
        }

        // delete converted files
        for conversion in conversions_files {
            let res = async {
                let path =
                    ValidPath::new(conversion)?.with_prefix(mbs4_store::StorePrefix::Conversions);
                state.store().delete(&path).await?;
                Ok::<_, anyhow::Error>(())
            }
            .await;
            if let Err(e) = res {
                tracing::error!("Failed to delete conversion file: {}", e);
            }
        }
        // delete sources files
        for src in sources {
            delete_cached_text(state.store(), src.id).await;
            let res: anyhow::Result<()> = async {
                let path =
                    ValidPath::new(src.location)?.with_prefix(mbs4_store::StorePrefix::Books);
                state.store().delete(&path).await?;
                Ok(())
            }
            .await;
            if let Err(e) = res {
                tracing::error!("Failed to delete source file: {}", e);
            }
        }
        debug!("Sources deleted");
        if let Err(e) = state.search().delete_book(id) {
            tracing::error!("Failed to delete book: {}", e);
        }

        Ok((StatusCode::NO_CONTENT, ()))
    }

    #[cfg_attr(feature = "openapi",  utoipa::path(post, path = "/{id}/source", tag = "Ebook", operation_id = "createEbookSource",
    responses((status = StatusCode::CREATED, description = "Created Ebook Source", body = mbs4_dal::source::Source))))]
    pub async fn create_source_for_upload(
        Path(id): Path<i64>,
        ebook_repo: EbookRepository,
        source_repo: source::SourceRepository,
        format_repo: format::FormatRepository,
        State(state): State<AppState>,
        api_user: ApiClaim,
        Garde(Json(file_info)): Garde<Json<EbookFileInfo>>,
    ) -> ApiResult<impl IntoResponse> {
        let ebook = ebook_repo.get(id).await?;
        let naming_meta = ebook.naming_meta();
        let ext = file_ext(&file_info.uploaded_file).ok_or_else(|| {
            ApiError::UnprocessableRequest("Upload path without extension".into())
        })?;

        let format = format_repo.get_by_extension(&ext).await.map_err(|e| {
            ApiError::UnprocessableRequest(format!("Unsupported extension {ext}, error {e}"))
        })?;

        let base = naming_meta.norm_file_name(&ext);
        let from_path = ValidPath::new(file_info.uploaded_file)?.with_prefix(StorePrefix::Upload);

        const MAX_LOCATION_VARIANTS: usize = 100;
        let mut chosen: Option<String> = None;
        for index in 0..MAX_LOCATION_VARIANTS {
            let candidate = if index == 0 {
                base.clone()
            } else {
                indexed_name(&base, index)
            };
            if !source_repo
                .find_all_by_location(&candidate)
                .await?
                .is_empty()
            {
                continue;
            }
            let to_path = ValidPath::new(&candidate)?.with_prefix(StorePrefix::Books);
            match state.store().rename_exact(&from_path, &to_path).await {
                Ok(()) => {
                    chosen = Some(candidate);
                    break;
                }
                Err(StoreError::PathConflict) => continue,
                Err(e) => return Err(e.into()),
            }
        }
        let location = chosen.ok_or_else(|| {
            ApiError::UnprocessableRequest(format!(
                "No free location for {base} after {MAX_LOCATION_VARIANTS} attempts"
            ))
        })?;
        let source_path = ValidPath::new(&location)?.with_prefix(StorePrefix::Books);

        let new_source = CreateSource {
            location,
            ebook_id: id,
            format_id: format.id,
            size: file_info.size.try_into().unwrap(), // safe as we check max size of input
            hash: file_info.hash,
            quality: file_info.quality,
            created_by: Some(api_user.sub),
        };

        let source =
            cleanup_file_on_error(state.store(), source_path, source_repo.create(new_source))
                .await?;
        Ok((StatusCode::CREATED, Json(source)))
    }

    #[cfg_attr(feature = "openapi", utoipa::path(get, path = "/{id}/source", tag = "Ebook", operation_id = "listEbookSources",
responses((status = StatusCode::OK, description = "List Ebook Sources", body = Vec<mbs4_dal::source::EbookSource>))))]
    pub async fn ebook_sources(
        Path(id): Path<i64>,
        source_repo: source::SourceRepository,
    ) -> ApiResult<impl IntoResponse> {
        let sources = source_repo.list_for_ebook(id).await?;
        Ok((StatusCode::OK, Json(sources)))
    }

    #[cfg_attr(feature = "openapi", utoipa::path(get, path = "/{id}/conversion", tag = "Ebook", operation_id = "listEbookConversions",
responses((status = StatusCode::OK, description = "List Ebook Conversions", body = Vec<EbookConversion>))))]
    pub async fn ebook_conversions(
        Path(id): Path<i64>,
        conversion_repo: conversion::ConversionRepository,
    ) -> ApiResult<impl IntoResponse> {
        let conversions: Vec<EbookConversion> = conversion_repo.list_for_ebook(id).await?;
        Ok((StatusCode::OK, Json(conversions)))
    }

    #[cfg_attr(feature = "openapi", utoipa::path(put, path = "/{id}/cover", tag = "Ebook", operation_id = "updateEbookCover",
    request_body = EbookCoverInfo,
    responses((status = StatusCode::OK, description = "Updated Ebook Cover", body = Ebook))))]
    pub async fn update_ebook_cover(
        Path(id): Path<i64>,
        repository: EbookRepository,
        State(state): State<AppState>,
        Garde(Json(payload)): Garde<Json<EbookCoverInfo>>,
    ) -> ApiResult<impl IntoResponse> {
        if id != payload.ebook_id {
            return Err(ApiError::UnprocessableRequest("Ebook id mismatch".into()));
        }

        let record = match &payload.cover_file {
            Some(cover) => {
                let ext = file_ext(cover).ok_or_else(|| {
                    ApiError::UnprocessableRequest("Upload path without extension".into())
                })?;

                let ebook = repository.get(id).await?;
                let from_path = ValidPath::new(cover)?.with_prefix(StorePrefix::Upload);
                let to_path = format!("{}/cover.{}", ebook.base_dir, ext);
                let to_path = ValidPath::new(to_path)?.with_prefix(StorePrefix::Books);
                let new_path = state.store().rename(&from_path, &to_path).await?;
                let cover_path = new_path.clone();
                let new_path = new_path.without_prefix(StorePrefix::Books).unwrap();

                cleanup_file_on_error(
                    state.store(),
                    cover_path,
                    repository.update_cover(id, Some(new_path.into()), payload.ebook_version),
                )
                .await?
            }
            None => {
                repository
                    .update_cover(id, None, payload.ebook_version)
                    .await?
            }
        };

        // delete icon if exists
        let icon_path = ValidPath::new(format!("{}.png", id))
            .unwrap()
            .with_prefix(StorePrefix::Icons);
        state
            .store()
            .delete(&icon_path)
            .await
            .inspect_err(|e| debug!("Failed to delete icon id {id}: {e}"))
            .ok();

        Ok((StatusCode::OK, Json(record)))
    }

    #[cfg_attr(feature = "openapi", utoipa::path(put, path = "/{id}/merge", tag = "Ebook", operation_id = "mergeEbook",
    responses((status = StatusCode::OK, description = "Merge ebook to other ebook"))))]
    pub async fn merge(
        Path(id): Path<i64>,
        repository: EbookRepository,
        state: State<AppState>,
        Garde(Json(merge_request)): Garde<Json<EbookMergeRequest>>,
    ) -> ApiResult<impl IntoResponse> {
        let from_id = merge_request.ebook_id;
        repository.merge(from_id, id).await?;
        if let Err(e) = state.search().delete_book(from_id) {
            tracing::error!("Failed to delete book: {}", e);
        }
        Ok((StatusCode::NO_CONTENT, ()))
    }

    #[cfg_attr(feature = "openapi", utoipa::path(post, path = "/{id}/rate", tag = "Ebook",
        operation_id = "rateEbook", request_body = crate::rest_api::ebook::RateEbookRequest,
        responses((status = StatusCode::OK, description = "Updated ebook with new avg rating", body = Ebook))))]
    pub async fn rate_ebook(
        Path(id): Path<i64>,
        repository: EbookRepository,
        api_user: ApiClaim,
        Garde(Json(payload)): Garde<Json<crate::rest_api::ebook::RateEbookRequest>>,
    ) -> ApiResult<impl IntoResponse> {
        let ebook = repository
            .rate(id, payload.rating, api_user.sub, payload.description)
            .await?;
        Ok((StatusCode::OK, Json(ebook)))
    }

    #[cfg_attr(feature = "openapi", utoipa::path(delete, path = "/{id}/rate", tag = "Ebook",
        operation_id = "deleteEbookRating",
        responses((status = StatusCode::OK, description = "Updated ebook after removing rating", body = Ebook))))]
    pub async fn delete_ebook_rating(
        Path(id): Path<i64>,
        repository: EbookRepository,
        api_user: ApiClaim,
    ) -> ApiResult<impl IntoResponse> {
        let ebook = repository.delete_rating(id, api_user.sub).await?;
        Ok((StatusCode::OK, Json(ebook)))
    }

    #[cfg_attr(feature = "openapi", utoipa::path(get, path = "/{id}/my-rating", tag = "Ebook",
        operation_id = "getMyEbookRating",
        responses(
            (status = StatusCode::OK, description = "Caller's current rating", body = EbookRating),
            (status = StatusCode::NOT_FOUND, description = "No rating by this user")
        )))]
    pub async fn get_my_rating(
        Path(id): Path<i64>,
        repository: EbookRepository,
        api_user: ApiClaim,
    ) -> ApiResult<impl IntoResponse> {
        match repository.get_user_rating(id, &api_user.sub).await? {
            Some(rating) => Ok((StatusCode::OK, Json(rating)).into_response()),
            None => Ok(StatusCode::NOT_FOUND.into_response()),
        }
    }

    #[cfg_attr(feature = "openapi",  utoipa::path(get, path = "/{id}/ratings", tag = "Ebook", operation_id = "listEbookRatings",
        params(Paging), responses((status = StatusCode::OK, description = "List of Ebook Ratings paginated", body = crate::rest_api::Page<EbookRating>))))]
    pub async fn list_ratings(
        Path(id): Path<i64>,
        repository: EbookRatingRepository,
        State(state): State<AppState>,
        _api_user: ApiClaim,
        Garde(Query(paging)): Garde<Query<Paging>>,
    ) -> ApiResult<impl IntoResponse> {
        let default_page_size: u32 = state.config().default_page_size;
        let page_size = paging.page_size(default_page_size);
        let listing_params = paging.into_listing_params(default_page_size)?;
        let batch = repository.list_for_ebook(id, listing_params).await?;
        Ok((
            StatusCode::OK,
            Json(crate::rest_api::Page::from_batch(batch, page_size)),
        ))
    }
}

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/{id}", delete(crud_api_extra::delete))
        .layer(RequiredRolesLayer::new([Role::Admin]))
        .route("/{id}/merge", put(crud_api_extra::merge))
        .route("/", post(crud_api_extra::create))
        .route("/{id}", put(crud_api_extra::update))
        .route(
            "/{id}/source",
            post(crud_api_extra::create_source_for_upload),
        )
        .route("/{id}/cover", put(crud_api_extra::update_ebook_cover))
        .layer(RequiredRolesLayer::new([Role::Trusted, Role::Admin]))
        .route("/", get(crud_api::list))
        .route("/count", get(crud_api::count))
        .route("/{id}", get(crud_api::get))
        .route("/{id}/source", get(crud_api_extra::ebook_sources))
        .route("/{id}/conversion", get(crud_api_extra::ebook_conversions))
        .route(
            "/{id}/rate",
            post(crud_api_extra::rate_ebook).delete(crud_api_extra::delete_ebook_rating),
        )
        .route("/{id}/my-rating", get(crud_api_extra::get_my_rating))
        .route("/{id}/ratings", get(crud_api_extra::list_ratings))
}
