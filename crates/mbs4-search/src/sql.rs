use crate::{
    AuthorSummary, EbookDoc, IndexBatchCounts, IndexBatchEvent, IndexOperation, IndexingJob,
    IndexingObserver, ItemToIndex, SearchItem, SearchTarget,
};
use crate::{Indexer, IndexerResult, Result, Searcher};
use anyhow::Context;
use futures::TryStreamExt as _;
use mbs4_dal::author::AuthorShort;
use mbs4_dal::series::SeriesShort;
use sqlx::Row as _;
use sqlx::migrate::MigrateDatabase;
use std::{sync::Arc, time::Instant};
use tracing::{error, info, trace, warn};

const INDEXING_CHANNEL_CAPACITY: usize = 10_000;

const CREATE_INDEX_QUERY: &str = r#"
CREATE TABLE docs (id INTEGER PRIMARY KEY, title TEXT, series TEXT, series_index TEXT, series_id INTEGER, author TEXT, author_id TEXT);
CREATE VIRTUAL TABLE idx USING fts5(title, series, series_index, series_id UNINDEXED, author, author_id UNINDEXED,content=docs, content_rowid=id );
CREATE TRIGGER after_insert AFTER INSERT ON docs BEGIN
    INSERT INTO idx(rowid, title, series, series_index, series_id, author, author_id) VALUES (new.id, new.title, new.series, new.series_index, new.series_id, new.author, new.author_id);
    END;
CREATE TRIGGER after_delete AFTER DELETE ON docs BEGIN
    INSERT INTO idx(idx, rowid, title, series, series_index, series_id, author, author_id) VALUES('delete', old.id, old.title, old.series, old.series_index, old.series_id, old.author, old.author_id);
    END;
CREATE TRIGGER after_update AFTER UPDATE ON docs BEGIN
    INSERT INTO idx(idx, rowid, title, series, series_index, series_id, author, author_id) VALUES('delete', old.id, old.title, old.series, old.series_index, old.series_id, old.author, old.author_id);
    INSERT INTO idx(rowid, title, series, series_index, series_id, author, author_id) VALUES (new.id, new.title, new.series, new.series_index, new.series_id, new.author, new.author_id);
    END;
CREATE VIRTUAL TABLE idx_series USING fts5(title, tokenize="trigram remove_diacritics 1");
CREATE VIRTUAL TABLE idx_author USING fts5(first_name, last_name, tokenize="trigram remove_diacritics 1");
"#;

pub async fn init(
    index_db_path: impl AsRef<std::path::Path>,
    indexing_observer: Arc<dyn IndexingObserver>,
) -> Result<(SqlIndexer, SqlSearcher)> {
    let db_path = index_db_path.as_ref();
    let db_existed = tokio::fs::try_exists(db_path).await?;
    let db_url = db_path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("Invalid path"))?
        .to_string();
    if !db_existed {
        info!("Fulltext index does not exist at {db_url}. Creating it now.");
        sqlx::Sqlite::create_database(&db_url).await?;
    }
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .min_connections(2)
        .max_connections(50)
        .connect(&db_url)
        .await
        .context(format!("Cannot connect to database {db_url}"))?;

    if !db_existed {
        sqlx::query(CREATE_INDEX_QUERY).execute(&pool).await?;
    }

    let (sender, receiver) = tokio::sync::mpsc::channel(INDEXING_CHANNEL_CAPACITY);
    let indexer_runner = SqlIndexerRunner {
        pool: pool.clone(),
        queue: receiver,
        indexing_observer,
    };
    tokio::spawn(indexer_runner.run());

    Ok((SqlIndexer { queue: sender }, SqlSearcher { pool }))
}

pub async fn initial_index_fill(indexer: SqlIndexer, pool: mbs4_dal::Pool) -> Result<()> {
    let mut start = std::time::Instant::now();
    index_fill_ebook(&indexer, pool.clone()).await?;
    info!(
        "Existing ebooks indexed in {}ms",
        start.elapsed().as_millis()
    );
    start = std::time::Instant::now();
    index_fill_series(&indexer, pool.clone()).await?;
    info!(
        "Existing series indexed in {}ms",
        start.elapsed().as_millis()
    );
    start = std::time::Instant::now();
    index_fill_author(&indexer, pool).await?;
    info!(
        "Existing authors indexed in {}ms",
        start.elapsed().as_millis()
    );
    Ok(())
}

macro_rules! index_fill {
    ($fname:ident, $repo:ty, $item:path) => {
        async fn $fname(indexer: &SqlIndexer, pool: mbs4_dal::Pool) -> Result<()> {
            let repository = <$repo>::new(pool);
            const PAGE_SIZE: i64 = 1000;
            let mut page_no = 0;
            let params = mbs4_dal::ListingParams {
                limit: PAGE_SIZE,
                offset: 0,
                order: Some(vec![mbs4_dal::Order::Asc("id".to_string())]),
                filter: None,
            };

            let mut indexed = 0;
            loop {
                let mut page_params = params.clone();
                page_params.offset = page_no * PAGE_SIZE;
                let page = repository.list(page_params).await?;
                let page_size = page.rows.len();
                let items = page.rows.into_iter().map(|s| $item(s)).collect();

                let res = indexer.index(items, false)?;
                res.await??;
                indexed += page_size;
                page_no += 1;

                if indexed >= page.total as usize {
                    break;
                }
            }

            Ok(())
        }
    };
}

index_fill!(
    index_fill_series,
    mbs4_dal::series::SeriesRepository,
    ItemToIndex::Series
);

index_fill!(
    index_fill_author,
    mbs4_dal::author::AuthorRepository,
    ItemToIndex::Author
);

async fn index_fill_ebook(indexer: &SqlIndexer, pool: mbs4_dal::Pool) -> Result<()> {
    let repository = mbs4_dal::ebook::EbookRepository::new(pool);
    const PAGE_SIZE: i64 = 1000;
    let mut page_no = 0;
    let params = mbs4_dal::ListingParams {
        limit: PAGE_SIZE,
        offset: 0,
        order: Some(vec![mbs4_dal::Order::Asc("e.id".to_string())]),
        filter: None,
    };

    let mut indexed = 0;
    loop {
        let mut page_params = params.clone();
        page_params.offset = page_no * PAGE_SIZE;
        let page = repository.list_ids(page_params).await?;
        let ebooks = repository
            .map_ids_to_ebooks(&page.rows)
            .await?
            .into_iter()
            .map(ItemToIndex::ebook)
            .collect();

        let res = indexer.index(ebooks, false)?;
        res.await??;
        indexed += page.rows.len();
        page_no += 1;

        if indexed >= page.total as usize {
            break;
        }
    }

    Ok(())
}

struct SqlIndexerRunner {
    pool: sqlx::Pool<sqlx::Sqlite>,
    queue: tokio::sync::mpsc::Receiver<IndexingJob>,
    indexing_observer: Arc<dyn IndexingObserver>,
}

const LIST_SEP: &str = "; ";

impl SqlIndexerRunner {
    fn observe_index_batch(
        &self,
        operation: IndexOperation,
        counts: IndexBatchCounts,
        started_at: Instant,
        success: bool,
    ) {
        self.indexing_observer.on_index_batch(&IndexBatchEvent {
            operation,
            counts,
            duration: started_at.elapsed(),
            success,
        });
    }

    fn counts_for_items(items: &[ItemToIndex]) -> IndexBatchCounts {
        let mut counts = IndexBatchCounts::default();
        for item in items {
            match item {
                ItemToIndex::Ebook(_) => counts.add(SearchTarget::Ebook, 1),
                ItemToIndex::Series(_) => counts.add(SearchTarget::Series, 1),
                ItemToIndex::Author(_) => counts.add(SearchTarget::Author, 1),
            }
        }
        counts
    }

    fn counts_for_delete(items: &[i64], what: SearchTarget) -> IndexBatchCounts {
        let mut counts = IndexBatchCounts::default();
        let count = items.len().try_into().unwrap_or(u64::MAX);
        match what {
            SearchTarget::Ebook => counts.add(SearchTarget::Ebook, count),
            SearchTarget::Author => counts.add(SearchTarget::Author, count),
            SearchTarget::Series => counts.add(SearchTarget::Series, count),
        }
        counts
    }

    async fn index_ebook(
        &mut self,
        transaction: &mut sqlx::Transaction<'_, mbs4_dal::ChosenDB>,
        ebook: mbs4_dal::ebook::Ebook,
        update: bool,
    ) -> Result<()> {
        let title = ebook.title;
        let series = ebook.series.clone().map(|s| s.title).unwrap_or_default();
        let series_index = ebook
            .series_index
            .map(|s| s.to_string())
            .unwrap_or_default();
        let series_id = ebook.series.map(|s| s.id);
        let author = ebook
            .authors
            .clone()
            .map(|authors| {
                authors
                    .into_iter()
                    .map(|a| match a.first_name {
                        Some(first_name) => format!("{} {}", first_name, a.last_name),
                        None => a.last_name,
                    })
                    .collect::<Vec<_>>()
                    .join(LIST_SEP)
            })
            .unwrap_or_default();
        let author_id = ebook
            .authors
            .map(|authors| {
                authors
                    .iter()
                    .map(|a| a.id.to_string())
                    .collect::<Vec<_>>()
                    .join(LIST_SEP)
            })
            .unwrap_or_default();
        let id = ebook.id.to_string();
        if update {
            sqlx::query("UPDATE docs SET title = ?1, series = ?2, series_index = ?3, series_id = ?4, author = ?5, author_id = ?6 WHERE id = ?7")
                    .bind(&title)
                    .bind(&series)
                    .bind(series_index)
                    .bind(series_id)
                    .bind(&author)
                    .bind(&author_id)
                    .bind(&id)
                    .execute(&mut **transaction)
                    .await?;
        } else {
            sqlx::query("INSERT INTO docs (title, series, series_index, series_id, author, author_id, id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")
                .bind(&title)
                .bind(&series)
                .bind(series_index)
                .bind(series_id)
                .bind(&author)
                .bind(&author_id)
                .bind(&id)
                .execute(&mut **transaction)
                .await?;
        }
        Ok(())
    }

    async fn index_series(
        &mut self,
        transaction: &mut sqlx::Transaction<'_, mbs4_dal::ChosenDB>,
        series: mbs4_dal::series::SeriesShort,
        update: bool,
    ) -> Result<()> {
        if update {
            sqlx::query("UPDATE idx_series SET title = ?1 WHERE rowid = ?2")
                .bind(&series.title)
                .bind(series.id)
                .execute(&mut **transaction)
                .await?;
        } else {
            sqlx::query("INSERT INTO idx_series (title, rowid) VALUES (?1, ?2)")
                .bind(&series.title)
                .bind(series.id)
                .execute(&mut **transaction)
                .await?;
        }
        Ok(())
    }

    async fn index_author(
        &mut self,
        transaction: &mut sqlx::Transaction<'_, mbs4_dal::ChosenDB>,
        author: mbs4_dal::author::AuthorShort,
        update: bool,
    ) -> Result<()> {
        if update {
            sqlx::query("UPDATE idx_author SET first_name = ?1, last_name = ?2 WHERE rowid = ?3")
                .bind(&author.first_name)
                .bind(&author.last_name)
                .bind(author.id)
                .execute(&mut **transaction)
                .await?;
        } else {
            sqlx::query(
                "INSERT INTO idx_author (first_name, last_name, rowid) VALUES (?1, ?2, ?3)",
            )
            .bind(&author.first_name)
            .bind(&author.last_name)
            .bind(author.id)
            .execute(&mut **transaction)
            .await?;
        }
        Ok(())
    }

    async fn index_batch(&mut self, items: Vec<ItemToIndex>, update: bool) -> Result<()> {
        let mut transaction = self.pool.begin().await?;
        for item in items {
            match item {
                ItemToIndex::Ebook(ebook) => {
                    self.index_ebook(&mut transaction, *ebook, update).await?
                }
                ItemToIndex::Series(series) => {
                    self.index_series(&mut transaction, series, update).await?
                }
                ItemToIndex::Author(author) => {
                    self.index_author(&mut transaction, author, update).await?
                }
            }
        }
        transaction.commit().await?;
        Ok(())
    }

    async fn delete_batch(&mut self, items: Vec<i64>, what: SearchTarget) -> Result<()> {
        let mut transaction = self.pool.begin().await?;
        let query = match what {
            SearchTarget::Ebook => "DELETE FROM docs WHERE id = ?",
            SearchTarget::Author => "DELETE FROM idx_author WHERE rowid = ?",
            SearchTarget::Series => "DELETE FROM idx_series WHERE rowid = ?",
        };
        for id in items {
            let res = sqlx::query(query)
                .bind(id)
                .execute(&mut *transaction)
                .await?;
            if res.rows_affected() == 0 {
                warn!("Failed to delete {what} with id {id}");
            }
        }
        transaction.commit().await?;
        Ok(())
    }

    async fn reset_index(&mut self) -> Result<()> {
        // TODO - if slow consider drop and recreate tables
        sqlx::query("DELETE FROM docs").execute(&self.pool).await?;
        sqlx::query("DELETE FROM idx_series")
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM idx_author")
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn run(mut self) {
        while let Some(job) = self.queue.recv().await {
            match job {
                IndexingJob::Add {
                    items,
                    update,
                    sender,
                } => {
                    let counts = Self::counts_for_items(&items);
                    let started_at = Instant::now();
                    let res = self.index_batch(items, update).await;
                    if let Err(ref e) = res {
                        error!("Indexing failed: {e}");
                    }
                    self.observe_index_batch(
                        IndexOperation::Upsert,
                        counts,
                        started_at,
                        res.is_ok(),
                    );
                    if sender.send(res).is_err() {
                        trace!("Failed to send indexing result"); // no problem, can happen if initiator does not wait for result
                    }
                }
                IndexingJob::Delete { ids, sender, what } => {
                    let counts = Self::counts_for_delete(&ids, what.clone());
                    let started_at = Instant::now();
                    let res = self.delete_batch(ids, what).await;
                    if let Err(ref e) = res {
                        error!("Deleting from index failed: {e}");
                    }
                    self.observe_index_batch(
                        IndexOperation::Delete,
                        counts,
                        started_at,
                        res.is_ok(),
                    );
                    if sender.send(res).is_err() {
                        trace!("Failed to send deleting from index result");
                    }
                }
                IndexingJob::Reset { sender } => {
                    let started_at = Instant::now();
                    let res = self.reset_index().await;
                    if let Err(ref e) = res {
                        error!("Index reset failed failed: {e}");
                    }
                    self.observe_index_batch(
                        IndexOperation::Reset,
                        IndexBatchCounts::default(),
                        started_at,
                        res.is_ok(),
                    );
                    if sender.send(res).is_err() {
                        trace!("Failed to send index reset result");
                    }
                }
                IndexingJob::Stop => break,
            }
        }
    }
}

#[derive(Clone)]
pub struct SqlIndexer {
    queue: tokio::sync::mpsc::Sender<IndexingJob>,
}

impl SqlIndexer {
    pub fn stop(&mut self) -> Result<()> {
        self.queue.try_send(IndexingJob::Stop)?;
        Ok(())
    }
}

impl Indexer for SqlIndexer {
    fn index(&self, items: Vec<ItemToIndex>, update: bool) -> IndexerResult {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        self.queue.try_send(IndexingJob::Add {
            items,
            update,
            sender,
        })?;

        Ok(receiver)
    }

    fn delete(&self, ids: Vec<i64>, what: SearchTarget) -> IndexerResult {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        self.queue
            .try_send(IndexingJob::Delete { ids, sender, what })?;
        Ok(receiver)
    }

    fn reset(&self) -> IndexerResult {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        self.queue.try_send(IndexingJob::Reset { sender })?;
        Ok(receiver)
    }
}

#[derive(Clone)]
pub struct SqlSearcher {
    pool: sqlx::Pool<sqlx::Sqlite>,
}

impl SqlSearcher {
    async fn search_series(&self, query: &str, num_results: usize) -> Result<Vec<SearchItem>> {
        let mut rows = sqlx::query(
            "SELECT title, rowid, rank FROM idx_series WHERE idx_series MATCH ? order by rank LIMIT ?",
        )
        .bind(query)
        .bind(num_results as i64)
        .fetch(&self.pool);

        let mut results = Vec::new();

        while let Some(row) = rows.try_next().await? {
            let title: String = row.get(0);
            let id: i64 = row.get(1);
            let rank: f32 = row.get(2);
            let item = SearchItem {
                score: -rank,
                doc: crate::FoundDoc::Series(SeriesShort { id, title }),
            };

            results.push(item);
        }

        Ok(results)
    }

    async fn search_author(&self, query: &str, num_results: usize) -> Result<Vec<SearchItem>> {
        let mut rows = sqlx::query(
            "SELECT first_name, last_name,rowid, rank FROM idx_author WHERE idx_author MATCH ? order by rank LIMIT ?",
        )
        .bind(query)
        .bind(num_results as i64)
        .fetch(&self.pool);

        let mut results = Vec::new();

        while let Some(row) = rows.try_next().await? {
            let first_name: Option<String> = row.get(0);
            let last_name: String = row.get(1);
            let id: i64 = row.get(2);
            let rank: f32 = row.get(3);
            let item = SearchItem {
                score: -rank,
                doc: crate::FoundDoc::Author(AuthorShort {
                    first_name,
                    last_name,
                    id,
                }),
            };

            results.push(item);
        }

        Ok(results)
    }

    async fn search_ebook(&self, query: &str, num_results: usize) -> Result<Vec<SearchItem>> {
        let mut rows = sqlx::query("SELECT title, series, series_index, series_id, author, author_id, rowid, rank FROM idx WHERE idx MATCH ? order by rank LIMIT ?")
        .bind(query)
        .bind(num_results as i64)
        .fetch(&self.pool);

        let mut results = Vec::new();
        while let Some(row) = rows.try_next().await? {
            let title: String = row.get(0);
            let series: String = row.get(1);
            let series_index: String = row.get(2);
            let series_id: Option<i64> = row.get(3);

            let author: Vec<String> = row
                .get::<String, _>(4)
                .split(LIST_SEP)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            let author_id: Vec<i64> = row
                .get::<String, _>(5)
                .split(LIST_SEP)
                .filter(|s| !s.is_empty())
                .map(|s| s.parse::<i64>())
                .collect::<Result<_, _>>()?;
            let id: i64 = row.get(6);
            let rank: f32 = row.get(7);

            let authors = author
                .into_iter()
                .zip(author_id.into_iter())
                .map(|(name, id)| AuthorSummary {
                    id: u64::try_from(id).unwrap(), // as we control id as and must be always positive we can unwrap
                    name,
                })
                .collect::<Vec<_>>();

            let doc = crate::FoundDoc::Ebook(EbookDoc {
                title,
                series,
                series_index,
                series_id,
                authors,
                id,
            });

            results.push(crate::SearchItem { score: -rank, doc });
        }

        Ok(results)
    }
}

impl Searcher for SqlSearcher {
    fn search(&self, query: &str, what: SearchTarget, num_results: usize) -> crate::SearchResult {
        let (res, sender) = crate::SearchResult::new();
        let searcher = self.clone();
        let query = normalize_query(query);
        if !query.contains(char::is_alphanumeric) {
            sender.send(Ok(Vec::new())).ok();
            return res;
        }
        tokio::spawn(async move {
            let res = match what {
                SearchTarget::Ebook => searcher.search_ebook(&query, num_results).await,
                SearchTarget::Series => searcher.search_series(&query, num_results).await,
                SearchTarget::Author => searcher.search_author(&query, num_results).await,
            };
            if let Err(ref e) = res {
                error!("Search failed: {e}");
            }
            if sender.send(res).is_err() {
                error!("Failed to send search result");
            }
        });
        res
    }
}

// Very primitive query normalization
// TODO - need to be more complex
// A `*` not directly after a word is a syntax error in FTS5, so it is dropped.
fn normalize_query(query: &str) -> String {
    let mut normalized = String::with_capacity(query.len());
    for c in query.chars() {
        let after_word = normalized.ends_with(char::is_alphanumeric);
        normalized.push(match c {
            '+' => c,
            '*' if after_word => c,
            _ if c.is_alphanumeric() => c,
            _ => ' ',
        });
    }
    normalized
}
