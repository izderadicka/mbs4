use std::sync::Arc;

use mbs4_auth::mcp::{DownloadKind, McpTokenManager};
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

use super::{
    download::file_name,
    error::ToolError,
    reading::{self, Heading, Passage},
};
use crate::{ebook_format::source_pick::pick_best_source, search::SearchTarget, state::AppState};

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

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
enum FileKind {
    /// Extracted text as Markdown
    #[default]
    Text,
    /// File of the ebook as it is in the collection
    Original,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct DownloadParams {
    /// Id of the ebook, as returned by search_ebooks
    ebook_id: i64,
    /// What to download, default text
    #[serde(default)]
    kind: FileKind,
    /// Only for original: which file to download, id of a source from get_ebook. If missing, the
    /// best file is chosen.
    source_id: Option<i64>,
}

#[derive(Debug, Serialize, JsonSchema)]
struct DownloadLink {
    /// Valid for 15 minutes
    url: String,
    file_name: String,
    /// Size in bytes
    size: i64,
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

#[derive(Clone)]
pub(super) struct McpTools {
    state: AppState,
    tokens: Arc<McpTokenManager>,
    download_path: &'static str,
}

#[tool_router]
impl McpTools {
    pub(super) fn new(
        state: AppState,
        tokens: Arc<McpTokenManager>,
        download_path: &'static str,
    ) -> Self {
        Self {
            state,
            tokens,
            download_path,
        }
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
    ) -> Result<Json<SearchResults>, ToolError> {
        if params.query.chars().count() > MAX_QUERY_LENGTH {
            return Err(ToolError::InvalidInput(format!(
                "Query is longer than {MAX_QUERY_LENGTH} characters"
            )));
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
            .map_err(ToolError::Internal)?;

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
                Err(e) => return Err(e.into()),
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
    ) -> Result<Json<EbookDetail>, ToolError> {
        let pool = self.state.pool();
        let mut ebook = EbookRepository::new(pool.clone())
            .get(params.ebook_id)
            .await?;
        let sources = SourceRepository::new(pool.clone())
            .list_for_ebook(ebook.id)
            .await?;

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
    ) -> Result<Json<EbookPage>, ToolError> {
        let offset = params.offset.unwrap_or(0);
        let length = params
            .length
            .unwrap_or(DEFAULT_PAGE_LENGTH)
            .clamp(1, MAX_PAGE_LENGTH);

        let page = self
            .state
            .texts()
            .with_text(params.ebook_id, move |text| {
                let total_chars = text.chars().count();
                if offset >= total_chars {
                    return Err(ToolError::InvalidInput(format!(
                        "Offset is after the end of the text, which has {total_chars} characters"
                    )));
                }
                let page = reading::page(text, offset, length);
                Ok(EbookPage {
                    text: page.text,
                    total_chars,
                    next_offset: page.next_offset,
                    outline: (offset == 0).then(|| reading::outline(text)),
                })
            })
            .await??;
        Ok(Json(page))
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
    ) -> Result<Json<FoundPassages>, ToolError> {
        if params.phrase.chars().count() > MAX_QUERY_LENGTH {
            return Err(ToolError::InvalidInput(format!(
                "Phrase is longer than {MAX_QUERY_LENGTH} characters"
            )));
        }
        let limit = params
            .limit
            .unwrap_or(DEFAULT_FIND_LIMIT)
            .clamp(1, MAX_FIND_LIMIT);
        let matches = self
            .state
            .texts()
            .with_text(params.ebook_id, move |text| {
                reading::find(text, &params.phrase, limit)
            })
            .await?
            .ok_or_else(|| ToolError::InvalidInput("Phrase is empty".into()))?;
        Ok(Json(FoundPassages {
            total_matches: matches.total,
            passages: matches.passages,
        }))
    }

    /// Get a link to download a whole ebook, either its extracted text or the original file. Use it
    /// to process the ebook locally, e.g. with curl, or to give the file to the user. The link
    /// needs no authentication. To read or search only parts of the ebook, use read_ebook_text and
    /// find_in_ebook.
    #[tool(annotations(
        title = "Get ebook download link",
        read_only_hint = true,
        open_world_hint = false
    ))]
    async fn get_ebook_download_link(
        &self,
        Parameters(params): Parameters<DownloadParams>,
    ) -> Result<Json<DownloadLink>, ToolError> {
        let sources = SourceRepository::new(self.state.pool().clone());
        let (source, kind, size) = match params.kind {
            FileKind::Text => {
                if params.source_id.is_some() {
                    return Err(ToolError::InvalidInput(
                        "source_id can be used only with kind original".into(),
                    ));
                }
                let text = self.state.texts().cached_text(params.ebook_id).await?;
                let source = sources.get(text.source_id).await?;
                let file = tokio::fs::metadata(&text.path)
                    .await
                    .map_err(|e| ToolError::Internal(e.into()))?;
                (source, DownloadKind::Text, file.len() as i64)
            }
            FileKind::Original => {
                EbookRepository::new(self.state.pool().clone())
                    .get(params.ebook_id)
                    .await?;
                let available = sources.list_for_ebook(params.ebook_id).await?;
                let source_id = match params.source_id {
                    Some(id) if available.iter().any(|s| s.id == id) => id,
                    Some(_) => return Err(ToolError::SourceNotFound),
                    None => {
                        pick_best_source(&available)
                            .or(available.first())
                            .ok_or(ToolError::NoFiles)?
                            .id
                    }
                };
                let source = sources.get(source_id).await?;
                let size = source.size;
                (source, DownloadKind::Original, size)
            }
        };
        let token = self
            .tokens
            .issue_download(source.id, source.version, kind)
            .map_err(|e| ToolError::Internal(e.into()))?;
        let path = self.download_path.trim_matches('/');
        let url = self
            .state
            .build_backend_url(&format!("{path}/{token}"))
            .map_err(ToolError::Internal)?;
        Ok(Json(DownloadLink {
            url: url.into(),
            file_name: file_name(&source.location, kind),
            size,
        }))
    }
}

#[tool_handler(
    name = "mbs4",
    instructions = "Private ebook collection. Use search_ebooks to check whether it contains a given book and get_ebook for details, then read_ebook_text and find_in_ebook to work with its text, or get_ebook_download_link to download the whole ebook. Titles can be in the original language or translated, so try both before concluding that a book is missing."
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
