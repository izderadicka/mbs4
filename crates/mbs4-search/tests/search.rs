use mbs4_dal::{author::AuthorShort, ebook::Ebook, language::LanguageShort, series::SeriesShort};
use mbs4_search::{
    FoundDoc, Indexer as _, ItemToIndex, SearchTarget, Searcher as _, noop_indexing_observer,
    sql::{SqlSearcher, init},
};
use tempfile::TempDir;

fn ebook(id: i64, title: &str, first_name: &str, last_name: &str) -> Ebook {
    let now = time::OffsetDateTime::now_utc();
    let now = time::PrimitiveDateTime::new(now.date(), now.time());
    Ebook {
        id,
        title: title.to_string(),
        description: None,
        cover: None,
        base_dir: format!("{last_name}/{title}"),
        series: None,
        series_index: None,
        language: LanguageShort {
            id: 1,
            code: "cs".to_string(),
            name: "Czech".to_string(),
        },
        authors: Some(vec![AuthorShort {
            id,
            first_name: Some(first_name.to_string()),
            last_name: last_name.to_string(),
        }]),
        genres: None,
        rating: None,
        rating_count: None,
        version: 1,
        created_by: None,
        created: now,
        modified: now,
    }
}

async fn searcher() -> (SqlSearcher, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let (indexer, searcher) = init(dir.path().join("idx.db"), noop_indexing_observer())
        .await
        .unwrap();
    let items = vec![
        ItemToIndex::ebook(ebook(1, "Nadace", "Isaac", "Asimov")),
        ItemToIndex::ebook(ebook(2, "Já, robot", "Isaac", "Asimov")),
        ItemToIndex::ebook(ebook(3, "Válka s mloky", "Karel", "Čapek")),
        ItemToIndex::series(SeriesShort {
            id: 1,
            title: "Nadace".to_string(),
        }),
    ];
    indexer.index(items, false).unwrap().await.unwrap().unwrap();
    (searcher, dir)
}

async fn found_ebooks(searcher: &SqlSearcher, query: &str) -> Vec<i64> {
    let mut ids: Vec<i64> = searcher
        .search(query, SearchTarget::Ebook, 10)
        .await
        .unwrap_or_else(|e| panic!("query {query:?} failed: {e}"))
        .into_iter()
        .map(|item| match item.doc {
            FoundDoc::Ebook(doc) => doc.id,
            other => panic!("unexpected document {other:?}"),
        })
        .collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn test_star_after_word_matches_prefix() {
    let (searcher, _dir) = searcher().await;
    assert_eq!(found_ebooks(&searcher, "nadac* asimov").await, vec![1]);
    assert_eq!(found_ebooks(&searcher, "asim*").await, vec![1, 2]);
    assert_eq!(
        found_ebooks(&searcher, "nadac asimov").await,
        Vec::<i64>::new()
    );
}

#[tokio::test]
async fn test_misplaced_star_is_ignored() {
    let (searcher, _dir) = searcher().await;
    assert_eq!(found_ebooks(&searcher, "* asimov").await, vec![1, 2]);
    assert_eq!(found_ebooks(&searcher, "asimov *").await, vec![1, 2]);
    assert_eq!(found_ebooks(&searcher, "nada** asimov").await, vec![1]);
    assert_eq!(found_ebooks(&searcher, "robot -* asimov").await, vec![2]);
}

#[tokio::test]
async fn test_query_without_words_finds_nothing() {
    let (searcher, _dir) = searcher().await;
    assert_eq!(found_ebooks(&searcher, "*").await, Vec::<i64>::new());
    assert_eq!(found_ebooks(&searcher, " ** ?! ").await, Vec::<i64>::new());
    assert_eq!(found_ebooks(&searcher, "").await, Vec::<i64>::new());
}

#[tokio::test]
async fn test_misplaced_star_in_series_search() {
    let (searcher, _dir) = searcher().await;
    for query in ["nada*", "* nadace", "nada**"] {
        let found = searcher.search(query, SearchTarget::Series, 10).await;
        assert_eq!(found.unwrap().len(), 1, "query {query:?}");
    }
}
