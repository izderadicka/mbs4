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

use super::reading::{self, Heading, Passage};
use crate::{
    ebook_format::{source_pick::pick_best_source, text::TextError},
    search::SearchTarget,
    state::AppState,
};

const DEFAULT_SEARCH_LIMIT: usize = 10;
const MAX_SEARCH_LIMIT: usize = 50;
const MAX_QUERY_LENGTH: usize = 255;
const DEFAULT_PAGE_LENGTH: usize = 20_000;
const MAX_PAGE_LENGTH: usize = 50_000;
const DEFAULT_FIND_LIMIT: usize = 10;
const MAX_FIND_LIMIT: usize = 50;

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

#[derive(Debug, Deserialize, JsonSchema)]
struct ReadParams {
    /// Id of the ebook, as returned by search_ebooks
    ebook_id: i64,
    /// Where to start, in characters, default 0
    offset: Option<usize>,
    /// Maximum number of characters to return, default 20000, at most 50000
    length: Option<usize>,
}

#[derive(Debug, Serialize, JsonSchema)]
struct EbookPage {
    /// Markdown
    text: String,
    /// Length of the whole text in characters
    total_chars: usize,
    /// Offset of the next page, missing at the end of the text
    #[serde(skip_serializing_if = "Option::is_none")]
    next_offset: Option<usize>,
    /// Headings of the whole text with their offsets, only when reading from offset 0. At most
    /// 200, the deepest levels are left out first.
    #[serde(skip_serializing_if = "Option::is_none")]
    outline: Option<Vec<Heading>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FindParams {
    /// Id of the ebook, as returned by search_ebooks
    ebook_id: i64,
    /// Text to find
    phrase: String,
    /// Maximum number of passages, default 10, at most 50
    limit: Option<usize>,
}

#[derive(Debug, Serialize, JsonSchema)]
struct FoundPassages {
    /// Number of all matches in the text
    total_matches: usize,
    /// First matches in the order of the text
    passages: Vec<Passage>,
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

fn text_error(e: TextError) -> String {
    match e {
        TextError::NoText => "No text can be extracted from this ebook".into(),
        TextError::InProgress => {
            "Text of the ebook is still being prepared, try again shortly".into()
        }
        TextError::Failed => "Extraction of text from this ebook failed".into(),
        TextError::Database(e) => ebook_error(e),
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

    /// Read text of an ebook page by page. Continue with next_offset from the previous page.
    /// The first page (offset 0) also has an outline: use its offsets to go directly to a
    /// chapter. The first reading of a book can take a while, as the text has to be extracted.
    #[tool(annotations(
        title = "Read ebook text",
        read_only_hint = true,
        open_world_hint = false
    ))]
    async fn read_ebook_text(
        &self,
        Parameters(params): Parameters<ReadParams>,
    ) -> Result<Json<EbookPage>, String> {
        let text = self.ebook_text(params.ebook_id).await?;
        let offset = params.offset.unwrap_or(0);
        let length = params
            .length
            .unwrap_or(DEFAULT_PAGE_LENGTH)
            .clamp(1, MAX_PAGE_LENGTH);

        let total_chars = text.chars().count();
        if offset >= total_chars {
            return Err(format!(
                "Offset is after the end of the text, which has {total_chars} characters"
            ));
        }
        let page = reading::page(&text, offset, length);
        Ok(Json(EbookPage {
            text: page.text,
            total_chars,
            next_offset: page.next_offset,
            outline: (offset == 0).then(|| reading::outline(&text)),
        }))
    }

    /// Find a phrase in the text of an ebook and return passages around it. Use read_ebook_text
    /// with the offset of a passage to read more. The phrase must match exactly, including
    /// accents, but case, formatting, line breaks and kinds of quotes and dashes do not matter.
    /// It also matches inside words, so the beginning of a word finds its inflected forms.
    #[tool(annotations(
        title = "Find in ebook",
        read_only_hint = true,
        open_world_hint = false
    ))]
    async fn find_in_ebook(
        &self,
        Parameters(params): Parameters<FindParams>,
    ) -> Result<Json<FoundPassages>, String> {
        if params.phrase.chars().count() > MAX_QUERY_LENGTH {
            return Err(format!(
                "Phrase is longer than {MAX_QUERY_LENGTH} characters"
            ));
        }
        let text = self.ebook_text(params.ebook_id).await?;
        let limit = params
            .limit
            .unwrap_or(DEFAULT_FIND_LIMIT)
            .clamp(1, MAX_FIND_LIMIT);
        let matches =
            tokio::task::spawn_blocking(move || reading::find(&text, &params.phrase, limit))
                .await
                .map_err(internal_error)?
                .ok_or("Phrase is empty")?;
        Ok(Json(FoundPassages {
            total_matches: matches.total,
            passages: matches.passages,
        }))
    }

    async fn ebook_text(&self, ebook_id: i64) -> Result<String, String> {
        self.state
            .texts()
            .ebook_text(ebook_id)
            .await
            .map(|t| t.text)
            .map_err(text_error)
    }
}

#[tool_handler(
    name = "mbs4",
    instructions = "Private ebook collection. Use search_ebooks to check whether it contains a given book and get_ebook for details, then read_ebook_text and find_in_ebook to work with its text. Titles can be in the original language or translated, so try both before concluding that a book is missing."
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
