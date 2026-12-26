use std::fmt::Display;

use mbs4_dal::{
    author::AuthorShort,
    ebook::{Ebook, EbookRepository},
    source::{EbookSource, SourceRepository},
};
use mbs4_search::FoundDoc;
use rmcp::{
    handler::server::wrapper::Parameters, schemars, tool, tool_handler, tool_router, Json,
    ServerHandler,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tracing::error;

use crate::{ebook_format::source_pick::pick_best_source, search::SearchTarget, state::AppState};

const DEFAULT_SEARCH_LIMIT: usize = 10;
const MAX_SEARCH_LIMIT: usize = 50;
const MAX_QUERY_LENGTH: usize = 255;

#[derive(Debug, Deserialize, JsonSchema)]
struct SearchParams {
    /// Words from title, series or author names
    query: String,
    /// Maximum number of results, default 10, at most 50
    limit: Option<usize>,
}

#[derive(Debug, Serialize, JsonSchema)]
struct SearchResults {
    ebooks: Vec<EbookSummary>,
}

#[derive(Debug, Serialize, JsonSchema)]
struct EbookSummary {
    id: i64,
    title: String,
    authors: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    series: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    series_index: Option<u32>,
    language: String,
}

impl From<Ebook> for EbookSummary {
    fn from(ebook: Ebook) -> Self {
        Self {
            id: ebook.id,
            title: ebook.title,
            authors: ebook
                .authors
                .unwrap_or_default()
                .into_iter()
                .map(author_name)
                .collect(),
            series: ebook.series.map(|s| s.title),
            series_index: ebook.series_index,
            language: ebook.language.name,
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
struct EbookParams {
    /// Id of the ebook, as returned by search_ebooks
    ebook_id: i64,
}

#[derive(Debug, Serialize, JsonSchema)]
struct EbookDetail {
    #[serde(flatten)]
    summary: EbookSummary,
    /// Can contain HTML
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    genres: Vec<String>,
    /// Average rating by users, from 0 to 100
    #[serde(skip_serializing_if = "Option::is_none")]
    rating: Option<f32>,
    /// Files of the ebook
    sources: Vec<SourceSummary>,
    /// False if text cannot be extracted from any of the sources
    text_available: bool,
}

#[derive(Debug, Serialize, JsonSchema)]
struct SourceSummary {
    id: i64,
    format: String,
    /// Size in bytes
    size: i64,
    /// Quality of the file, from 0 to 100
    #[serde(skip_serializing_if = "Option::is_none")]
    quality: Option<f32>,
}

impl From<EbookSource> for SourceSummary {
    fn from(source: EbookSource) -> Self {
        Self {
            id: source.id,
            format: source.format_name,
            size: source.size,
            quality: source.quality,
        }
    }
}

fn author_name(author: AuthorShort) -> String {
    match author.first_name {
        Some(first_name) => format!("{first_name} {}", author.last_name),
        None => author.last_name,
    }
}

/// Uppercase AND, OR, NOT and `+` are operators for the search index, an agent means them as text.
fn plain_query(query: &str) -> String {
    query.to_lowercase().replace('+', " ")
}

fn internal_error(e: impl Display) -> String {
    error!("MCP tool failed: {e}");
    "Internal error".into()
}

fn ebook_error(e: mbs4_dal::Error) -> String {
    match e {
        mbs4_dal::Error::RecordNotFound(_) => "Ebook not found".into(),
        e => internal_error(e),
    }
}

#[derive(Clone)]
pub(super) struct McpTools {
    state: AppState,
}

#[tool_router]
impl McpTools {
    pub(super) fn new(state: AppState) -> Self {
        Self { state }
    }

    /// Search ebooks in the collection by words from title, series and author names.
    /// All words must match, in any order. Add * directly after a word to match its beginning,
    /// e.g. "nadac* asimov", which helps with inflected words.
    /// Best results come from a few title words and the author's surname; leave out years,
    /// publishers and subtitles. If nothing is found, try fewer words, word beginnings with *,
    /// or the original or translated title.
    #[tool(annotations(
        title = "Search ebooks",
        read_only_hint = true,
        open_world_hint = false
    ))]
    async fn search_ebooks(
        &self,
        Parameters(params): Parameters<SearchParams>,
    ) -> Result<Json<SearchResults>, String> {
        if params.query.chars().count() > MAX_QUERY_LENGTH {
            return Err(format!(
                "Query is longer than {MAX_QUERY_LENGTH} characters"
            ));
        }
        let limit = params
            .limit
            .unwrap_or(DEFAULT_SEARCH_LIMIT)
            .clamp(1, MAX_SEARCH_LIMIT);
        let found = self
            .state
            .search()
            .search(&plain_query(&params.query), SearchTarget::Ebook, limit)
            .await
            .map_err(internal_error)?;

        let repository = EbookRepository::new(self.state.pool().clone());
        let mut ebooks = Vec::with_capacity(found.len());
        for item in found {
            let FoundDoc::Ebook(doc) = item.doc else {
                continue;
            };
            match repository.get(doc.id).await {
                Ok(ebook) => ebooks.push(ebook.into()),
                // Index can be behind the database
                Err(mbs4_dal::Error::RecordNotFound(_)) => {}
                Err(e) => return Err(internal_error(e)),
            }
        }
        Ok(Json(SearchResults { ebooks }))
    }

    /// Get details of an ebook: description, authors, series, genres, language, rating and
    /// available files.
    #[tool(annotations(title = "Get ebook", read_only_hint = true, open_world_hint = false))]
    async fn get_ebook(
        &self,
        Parameters(params): Parameters<EbookParams>,
    ) -> Result<Json<EbookDetail>, String> {
        let pool = self.state.pool();
        let mut ebook = EbookRepository::new(pool.clone())
            .get(params.ebook_id)
            .await
            .map_err(ebook_error)?;
        let sources = SourceRepository::new(pool.clone())
            .list_for_ebook(ebook.id)
            .await
            .map_err(internal_error)?;

        Ok(Json(EbookDetail {
            description: ebook.description.take(),
            genres: ebook
                .genres
                .take()
                .unwrap_or_default()
                .into_iter()
                .map(|g| g.name)
                .collect(),
            rating: ebook.rating,
            text_available: pick_best_source(&sources).is_some(),
            sources: sources.into_iter().map(Into::into).collect(),
            summary: ebook.into(),
        }))
    }
}

#[tool_handler(
    name = "mbs4",
    instructions = "Private ebook collection. Use search_ebooks to check whether it contains a given book and get_ebook for details. Titles can be in the original language or translated, so try both before concluding that a book is missing."
)]
impl ServerHandler for McpTools {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_plain_query_has_no_operators() {
        assert_eq!(plain_query("Crime AND punish*"), "crime and punish*");
        assert_eq!(plain_query("C++ NOT Java"), "c   not java");
    }
}
