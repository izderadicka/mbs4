//! Pure functions over the extracted Markdown text. All offsets and lengths are in characters.

use rmcp::schemars::{self, JsonSchema};
use serde::Serialize;

const MAX_HEADINGS: usize = 200;
const MATCH_CONTEXT: usize = 200;

#[derive(Debug, PartialEq)]
pub(super) struct Page {
    pub text: String,
    pub next_offset: Option<usize>,
}

/// Returns up to `length` characters, preferably ending after a paragraph or at least a word.
pub(super) fn page(text: &str, offset: usize, length: usize) -> Page {
    let rest = &text[byte_index(text, offset)..];
    let window = &rest[..byte_index(rest, length)];
    if window.len() == rest.len() {
        return Page {
            text: rest.to_string(),
            next_offset: None,
        };
    }
    let half = byte_index(window, length / 2);
    let tail = &window[half..];
    let end = tail
        .rfind("\n\n")
        .map(|i| i + 2)
        .or_else(|| {
            tail.char_indices()
                .rfind(|(_, c)| c.is_whitespace())
                .map(|(i, c)| i + c.len_utf8())
        })
        .map_or(window.len(), |i| half + i);
    let page = &window[..end];
    Page {
        text: page.to_string(),
        next_offset: Some(offset + page.chars().count()),
    }
}

fn byte_index(text: &str, chars: usize) -> usize {
    text.char_indices()
        .nth(chars)
        .map_or(text.len(), |(index, _)| index)
}

#[derive(Debug, PartialEq, Serialize, JsonSchema)]
pub(super) struct Heading {
    title: String,
    /// 1 is the highest
    level: usize,
    offset: usize,
}

/// Markdown headings. If there are too many, the deepest levels are left out.
pub(super) fn outline(text: &str) -> Vec<Heading> {
    let mut headings = Vec::new();
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let title = line.trim_start_matches('#');
        let level = line.len() - title.len();
        if (1..=6).contains(&level) && title.starts_with(' ') {
            let title = title.replace(['*', '\\'], "").trim().to_string();
            if !title.is_empty() {
                headings.push(Heading {
                    title,
                    level,
                    offset,
                });
            }
        }
        offset += line.chars().count();
    }
    for level in (2..=6).rev() {
        if headings.len() <= MAX_HEADINGS {
            break;
        }
        headings.retain(|h| h.level < level);
    }
    headings.truncate(MAX_HEADINGS);
    headings
}

#[derive(Debug, PartialEq, Serialize, JsonSchema)]
pub(super) struct Passage {
    /// Where the phrase starts, can be used as offset in read_ebook_text
    offset: usize,
    /// The phrase with surrounding text
    text: String,
}

#[derive(Debug, PartialEq)]
pub(super) struct Matches {
    pub total: usize,
    pub passages: Vec<Passage>,
}

/// Finds a phrase as a reader would see it, see [`normalize`]. None if the phrase is blank.
pub(super) fn find(text: &str, phrase: &str, limit: usize) -> Option<Matches> {
    let phrase: String = normalize(phrase).map(|(_, c)| c).collect();
    let phrase: Vec<char> = phrase.trim().chars().collect();
    if phrase.is_empty() {
        return None;
    }
    let (offsets, normalized): (Vec<usize>, Vec<char>) = normalize(text).unzip();
    let original: Vec<char> = text.chars().collect();

    let mut matches = Matches {
        total: 0,
        passages: Vec::new(),
    };
    let mut position = 0;
    while position + phrase.len() <= normalized.len() {
        let end = position + phrase.len();
        if normalized[position..end] != phrase[..] {
            position += 1;
            continue;
        }
        matches.total += 1;
        if matches.passages.len() < limit {
            matches
                .passages
                .push(passage(&original, offsets[position], offsets[end - 1] + 1));
        }
        position = end;
    }
    Some(matches)
}

fn passage(text: &[char], start: usize, end: usize) -> Passage {
    let mut from = start.saturating_sub(MATCH_CONTEXT);
    let mut to = (end + MATCH_CONTEXT).min(text.len());
    if from > 0 {
        let cut_word = text[from..start].iter().position(|c| c.is_whitespace());
        from += cut_word.unwrap_or(0);
    }
    if to < text.len() {
        let cut_word = text[end..to].iter().rposition(|c| c.is_whitespace());
        to = cut_word.map_or(to, |i| end + i);
    }
    let context: String = text[from..to].iter().collect();
    Passage {
        offset: start,
        text: context.trim().to_string(),
    }
}

/// Lowercase characters with offsets of their originals. Ignores Markdown emphasis and escapes,
/// soft hyphens, kinds of quotes, dashes and whitespace.
fn normalize(text: &str) -> impl Iterator<Item = (usize, char)> + '_ {
    let mut after_space = false;
    text.chars()
        .enumerate()
        .filter(|(_, c)| !matches!(c, '*' | '_' | '\\' | '\u{ad}'))
        .filter(move |(_, c)| {
            let repeated = after_space && c.is_whitespace();
            after_space = c.is_whitespace();
            !repeated
        })
        .flat_map(|(offset, c)| {
            let (c, count) = match c {
                '„' | '“' | '”' | '«' | '»' => ('"', 1),
                '‚' | '‘' | '’' | '‹' | '›' => ('\'', 1),
                '–' | '—' | '‑' => ('-', 1),
                '…' => ('.', 3),
                c if c.is_whitespace() => (' ', 1),
                c => (c, 1),
            };
            std::iter::repeat_n(c, count)
                .flat_map(char::to_lowercase)
                .map(move |c| (offset, c))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_all(text: &str, length: usize) -> Vec<String> {
        let mut pages = Vec::new();
        let mut offset = Some(0);
        while let Some(start) = offset {
            let page = page(text, start, length);
            pages.push(page.text);
            offset = page.next_offset;
        }
        pages
    }

    #[test]
    fn test_pages_end_after_paragraph_or_word() {
        let text = "Příliš žluťoučký\n\nkůň úpěl ďábelské ódy";
        assert_eq!(
            read_all(text, 22),
            ["Příliš žluťoučký\n\n", "kůň úpěl ďábelské ódy"]
        );
        assert_eq!(
            read_all(text, 12),
            ["Příliš ", "žluťoučký\n\n", "kůň úpěl ", "ďábelské ódy"]
        );
    }

    #[test]
    fn test_pages_have_no_gaps_and_keep_length() {
        let text = "Běžel\n\nliška\u{a0}🦊 nejnepravděpodobnější\n\n\n\n a pes. ".repeat(7);
        for length in 1..60 {
            let pages = read_all(&text, length);
            assert_eq!(pages.concat(), text);
            assert!(pages
                .iter()
                .all(|p| (1..=length).contains(&p.chars().count())));
        }
    }

    #[test]
    fn test_page_at_end_of_text() {
        let last = Page {
            text: "ž".into(),
            next_offset: None,
        };
        assert_eq!(page("až", 1, 1), last);
        assert_eq!(page("až", 1, 10), last);
    }

    #[test]
    fn test_outline() {
        let text = "# Ďábel\n\ntext #1\n#hash\n##  **Část** \\#1  \n# \n####### deep\n### I.";
        let headings = outline(text);
        let found: Vec<_> = headings
            .iter()
            .map(|h| (h.title.as_str(), h.level))
            .collect();
        assert_eq!(found, [("Ďábel", 1), ("Část #1", 2), ("I.", 3)]);
        for heading in headings {
            assert!(page(text, heading.offset, 10).text.starts_with('#'));
        }
    }

    #[test]
    fn test_long_outline_leaves_out_deepest_levels() {
        let text = "# Part\n## Chapter\n### Scene\n".repeat(90);
        let headings = outline(&text);
        assert_eq!(headings.len(), 180);
        assert!(headings.iter().all(|h| h.level < 3));
        assert_eq!(outline(&"# Part\n".repeat(300)).len(), MAX_HEADINGS);
    }

    fn found(text: &str, phrase: &str) -> Vec<usize> {
        let matches = find(text, phrase, 100).unwrap();
        assert_eq!(matches.total, matches.passages.len());
        matches.passages.iter().map(|p| p.offset).collect()
    }

    #[test]
    fn test_find_ignores_case_and_typography() {
        assert_eq!(found("Ó, ĎÁBEL a ďábel", "Ďábel"), [3, 11]);
        assert_eq!(found("řekl: „To je *ono*…“", "\"to je ono...\""), [6]);
        assert_eq!(found("It’s well—known\\!", "it's well-known!"), [0]);
        assert_eq!(found("k\u{a0}ne\u{ad}vi\n\n  děl", "k nevi děl"), [0]);
        assert_eq!(
            found("an _important_ __passage__", "an important passage"),
            [0]
        );
        assert_eq!(found("use snake_case", "snake_case"), [4]);
        assert_eq!(found("aaaa", "aa"), [0, 2]);
        assert!(found("Ďábel", "dabel").is_empty());
        assert!(found("a", "abc").is_empty());
    }

    #[test]
    fn test_find_blank_phrase() {
        assert_eq!(find("text", " * ", 10), None);
    }

    #[test]
    fn test_find_limits_passages_but_counts_all() {
        let matches = find(&"kůň ".repeat(500), "KŮŇ", 3).unwrap();
        assert_eq!(matches.total, 500);
        assert_eq!(matches.passages.len(), 3);
    }

    #[test]
    fn test_passage_has_context_of_whole_words() {
        let text = format!(
            "{0} jehla {0}",
            "seno".repeat(10) + &" kupka sena".repeat(30)
        );
        let matches = find(&text, "jehla", 1).unwrap();
        let passage = &matches.passages[0].text;
        assert!(passage.starts_with("kupka ") || passage.starts_with("sena "));
        assert!(passage.ends_with(" kupka") || passage.ends_with(" sena"));
        assert!(passage.contains("sena jehla seno"));
        assert!((300..=2 * MATCH_CONTEXT + 5).contains(&passage.chars().count()));
    }
}
