//! Lyrics timed word by word, with their background vocals.
//!
//! Spotify and LRCLIB time whole lines. For the words themselves Spotifast
//! looks the song up at [lrc.red](https://lrc.red), then in Apple's public
//! catalogue and at lyrics.rmmreviv.al, which both answer in TTML. None of
//! them needs an account or a key. A song neither has falls back to the
//! sources in [`crate::lyrics`].
//!
//! Lines in another language are also given in English, by Google Translate.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::lyrics::{self, Backing, Line, Lyrics, Query, Word};

const TIMED: &str = "https://lrc.red";
const CATALOGUE: &str = "https://itunes.apple.com/search";
const CATALOGUE_WORDS: &str = "https://lyrics.rmmreviv.al/lyrics";
const TRANSLATE: &str = "https://translate.googleapis.com/translate_a/t";

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// A recording this much longer or shorter is another one. Albums and
/// singles differ by a few seconds of silence at the end.
const MAX_DRIFT_SECS: f64 = 7.0;
/// A title in another script can't be compared, so the length has to agree
/// this closely.
const SAME_LENGTH_SECS: f64 = 2.0;
/// Lines asked for in one translation request.
const BATCH: usize = 25;
/// The translator answers some lines with nothing when it is busy.
const TRANSLATE_TRIES: usize = 4;

/// The words of `query`, from the cache or the services above. `None` when
/// nobody has them; an unreachable service says the same, but is not cached.
pub async fn fetch(http: &reqwest::Client, cache_dir: &Path, query: &Query) -> Option<Lyrics> {
    let path = cache_path(cache_dir, query);
    if let Some(cached) = lyrics::cached(&path) {
        return cached;
    }
    match lookup(http, query).await {
        Ok(found) => {
            lyrics::store(&path, &found);
            found
        }
        Err(error) => {
            log::debug!("word-timed lyrics unavailable: {error:#}");
            None
        }
    }
}

/// Adds English to `lyrics` where they are in another language, and keeps it
/// in the cache. Returns whether anything was added.
pub async fn translate(
    http: &reqwest::Client,
    cache_dir: &Path,
    query: &Query,
    lyrics: &mut Lyrics,
) -> bool {
    if lyrics.lines.iter().any(|line| line.english.is_some()) {
        return false;
    }
    let text: Vec<&str> = lyrics.lines.iter().map(|line| line.text.as_str()).collect();
    let english = match to_english(http, &text).await {
        Ok(english) => english,
        Err(error) => {
            log::debug!("lyrics translation unavailable: {error:#}");
            return false;
        }
    };
    // A stray line or two is the guess going wrong, not the language.
    if english.iter().flatten().count() < 2 {
        return false;
    }
    for (line, english) in lyrics.lines.iter_mut().zip(english) {
        line.english = english;
    }
    lyrics::store(&cache_path(cache_dir, query), &Some(lyrics.clone()));
    true
}

fn cache_path(cache_dir: &Path, query: &Query) -> std::path::PathBuf {
    cache_dir.join(format!("words-{}.json", lyrics::cache_key(query)))
}

async fn lookup(http: &reqwest::Client, query: &Query) -> Result<Option<Lyrics>> {
    let title = lyrics::clean_title(&query.title);
    let artist = lyrics::clean_artist(&query.artist);
    if title.is_empty() || artist.is_empty() {
        return Ok(None);
    }
    let words = format!("{title} {artist}");
    let first = timed(http, query, &words).await;
    if let Ok(Some(found)) = first {
        return Ok(Some(found));
    }
    let second = catalogue(http, query, &words).await?;
    match (second, first) {
        (None, Err(error)) => Err(error),
        (found, _) => Ok(found),
    }
}

async fn timed(http: &reqwest::Client, query: &Query, words: &str) -> Result<Option<Lyrics>> {
    let found = json(http, &format!("{TIMED}/search.json"), &[("q", words)]).await?;
    for hit in best(&found["hits"], query, "title", "artist", |hit| {
        hit["duration"].as_f64()
    }) {
        let Some(id) = hit["isrc"].as_str().filter(|id| is_plain_id(id)) else {
            continue;
        };
        let song = json(http, &format!("{TIMED}/s/{id}.song.json"), &[]).await?;
        if let Some(lyrics) = song["source"].as_str().and_then(from_ttml) {
            return Ok(Some(lyrics));
        }
    }
    Ok(None)
}

async fn catalogue(http: &reqwest::Client, query: &Query, words: &str) -> Result<Option<Lyrics>> {
    let params = [("term", words), ("entity", "song"), ("limit", "10")];
    let found = json(http, CATALOGUE, &params).await?;
    for song in best(
        &found["results"],
        query,
        "trackName",
        "artistName",
        |song| song["trackTimeMillis"].as_f64().map(|ms| ms / 1000.0),
    ) {
        let Some(id) = song["trackId"].as_u64() else {
            continue;
        };
        let answer = json(http, CATALOGUE_WORDS, &[("id", &id.to_string())]).await?;
        let ttml = answer
            .as_object()
            .into_iter()
            .flat_map(|fields| fields.values())
            .filter_map(Value::as_str)
            .find(|text| text.contains("<tt"));
        if let Some(lyrics) = ttml.and_then(from_ttml) {
            return Ok(Some(lyrics));
        }
    }
    Ok(None)
}

async fn json(http: &reqwest::Client, url: &str, params: &[(&str, &str)]) -> Result<Value> {
    http.get(url)
        .query(params)
        .header("Accept", "application/json")
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(reqwest::Error::without_url)
        .context("cannot reach the lyrics service")?
        .json()
        .await
        .map_err(reqwest::Error::without_url)
        .context("unexpected answer from the lyrics service")
}

/// Whether an answer's ID may go into a URL.
fn is_plain_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// The two results that fit `query` best, nearest in length first.
fn best<'a>(
    results: &'a Value,
    query: &Query,
    title: &str,
    artist: &str,
    seconds: impl Fn(&Value) -> Option<f64>,
) -> Vec<&'a Value> {
    let wanted = f64::from(query.duration_ms) / 1000.0;
    let mut fits: Vec<(f64, &Value)> = results
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|result| {
            let drift = match seconds(result) {
                Some(seconds) if query.duration_ms > 0 => (seconds - wanted).abs(),
                _ => 0.0,
            };
            let named = plain(result[title].as_str()?) == plain(&query.title);
            // The catalogue writes some titles in Latin letters.
            let timed =
                !query.title.is_ascii() && query.duration_ms > 0 && drift < SAME_LENGTH_SECS;
            (same_artist(result[artist].as_str()?, &query.artist)
                && (named && drift < MAX_DRIFT_SECS || timed))
                .then_some((drift, result))
        })
        .collect();
    fits.sort_by(|a, b| a.0.total_cmp(&b.0));
    fits.into_iter().take(2).map(|(_, result)| result).collect()
}

/// A title's letters and digits in any script, without its bracketed extras.
fn plain(text: &str) -> String {
    letters(&lyrics::clean_title(text))
}

fn letters(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Whether the two credits share an artist.
fn same_artist(a: &str, b: &str) -> bool {
    let names = |credit: &str| -> Vec<String> {
        credit
            .split([',', '&', ';'])
            .map(letters)
            .filter(|name| !name.is_empty())
            .collect()
    };
    let others = names(b);
    names(a).iter().any(|name| {
        others.iter().any(|other| {
            name == other
                || (name.len() > 4 && other.contains(name.as_str()))
                || (other.len() > 4 && name.contains(other.as_str()))
        })
    })
}

/// "1:02:03.4", "3:13.148", "25.203" or "25.2s" in milliseconds.
fn clock(text: &str) -> Option<u32> {
    let mut seconds = 0.0;
    for part in text.trim().trim_end_matches('s').split(':') {
        seconds = seconds * 60.0 + part.parse::<f64>().ok()?;
    }
    (0.0..86_400.0)
        .contains(&seconds)
        .then(|| (seconds * 1000.0).round() as u32)
}

/// Text gathered from a TTML line, with the words that are timed.
#[derive(Default)]
struct Sung {
    text: String,
    words: Vec<Word>,
}

impl Sung {
    fn space(&mut self) {
        if !self.text.is_empty() && !self.text.ends_with(' ') {
            self.text.push(' ');
        }
    }
}

/// Reads TTML whose lines are `<p>` and whose words are timed `<span>`s;
/// background vocals are in a span with the role `x-bg`.
pub fn from_ttml(text: &str) -> Option<Lyrics> {
    let document = roxmltree::Document::parse(text).ok()?;
    let attribute = |node: roxmltree::Node<'_, '_>, name: &str| {
        node.attributes()
            .find(|attribute| attribute.name() == name)
            .map(|attribute| attribute.value().to_owned())
    };
    let named = |name: &'static str| {
        document
            .descendants()
            .filter(move |node| node.tag_name().name() == name)
    };
    let singers: Vec<String> = named("agent")
        .filter(|node| attribute(*node, "type").as_deref() == Some("person"))
        .filter_map(|node| attribute(node, "id"))
        .collect();
    let mut lines = Vec::new();
    for paragraph in named("p") {
        let mut lead = Sung::default();
        let mut back = Sung::default();
        for node in paragraph.descendants().filter(roxmltree::Node::is_text) {
            let role = node
                .ancestors()
                .take_while(|above| *above != paragraph)
                .find_map(|above| attribute(above, "role"));
            let sung = match role.as_deref() {
                None => &mut lead,
                Some("x-bg") => &mut back,
                // Translations and romanisations.
                Some(_) => continue,
            };
            let piece = node.text().unwrap_or_default();
            if piece.trim().is_empty() {
                sung.space();
                continue;
            }
            if piece.starts_with(char::is_whitespace) {
                sung.space();
            }
            let span = node.parent().filter(|above| *above != paragraph);
            let time = span.and_then(|span| {
                Some((
                    clock(&attribute(span, "begin")?)?,
                    clock(&attribute(span, "end")?)?,
                ))
            });
            sung.text.push_str(piece.trim());
            if let Some((start_ms, end_ms)) = time {
                sung.words.push(Word {
                    start_ms,
                    end_ms: end_ms.max(start_ms),
                    text: piece.trim().to_owned(),
                });
            }
            if piece.ends_with(char::is_whitespace) {
                sung.space();
            }
        }
        let lead_text = lead.text.trim().to_owned();
        let back_text = back.text.trim().to_owned();
        let at_ms = attribute(paragraph, "begin").and_then(|begin| clock(&begin));
        if at_ms.is_none() || (lead_text.is_empty() && back_text.is_empty()) {
            continue;
        }
        let voice = attribute(paragraph, "agent");
        let second_voice = singers.len() > 1 && voice.as_ref() == singers.get(1);
        // A line that is all background is still a line to follow.
        let line = if lead_text.is_empty() {
            Line {
                at_ms,
                text: back_text,
                words: back.words,
                second_voice,
                ..Line::default()
            }
        } else {
            Line {
                at_ms,
                text: lead_text,
                words: lead.words,
                backing: (!back_text.is_empty()).then_some(Backing {
                    text: back_text,
                    words: back.words,
                }),
                second_voice,
                ..Line::default()
            }
        };
        lines.push(line);
    }
    lines.sort_by_key(|line| line.at_ms);
    let found = Lyrics {
        lines,
        synced: true,
        instrumental: false,
    };
    // Whole lines are what the other sources already give.
    found.has_words().then_some(found)
}

/// English for each line, `None` where the line already is.
async fn to_english(http: &reqwest::Client, lines: &[&str]) -> Result<Vec<Option<String>>> {
    let mut answers: Vec<(String, String)> = Vec::new();
    for part in lines.chunks(BATCH) {
        answers.extend(ask(http, part, "auto").await?);
    }
    // Short lines on their own are sometimes taken for English: ask again in
    // the language the rest of the song is in, and for those left blank.
    if let Some(language) = main_language(&answers, lines.len()) {
        for attempt in 0..TRANSLATE_TRIES {
            let left = untranslated(&answers, lines);
            if left.is_empty() || (attempt > 0 && left.len() * 12 < lines.len()) {
                break;
            }
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            for part in left.chunks(BATCH - attempt * 4) {
                let text: Vec<&str> = part.iter().map(|&index| lines[index]).collect();
                let Ok(again) = ask(http, &text, &language).await else {
                    continue;
                };
                for (&index, answer) in part.iter().zip(again) {
                    answers[index] = answer;
                }
            }
        }
    }
    Ok(answers
        .into_iter()
        .zip(lines)
        .map(|((english, _), line)| {
            (!english.is_empty() && letters(&english) != letters(line)).then_some(english)
        })
        .collect())
}

/// The language other than English that at least a fifth of the lines are in.
fn main_language(answers: &[(String, String)], lines: usize) -> Option<String> {
    let mut counts = std::collections::HashMap::<&str, usize>::new();
    for (_, language) in answers {
        if !language.is_empty() && language != "en" {
            *counts.entry(language).or_default() += 1;
        }
    }
    counts
        .into_iter()
        .max_by_key(|(_, count)| *count)
        .filter(|(_, count)| count * 5 >= lines)
        .map(|(language, _)| language.to_owned())
}

fn untranslated(answers: &[(String, String)], lines: &[&str]) -> Vec<usize> {
    answers
        .iter()
        .zip(lines)
        .enumerate()
        .filter(|(_, ((english, _), line))| {
            let wanted = letters(line);
            !wanted.is_empty() && (english.is_empty() || letters(english) == wanted)
        })
        .map(|(index, _)| index)
        .collect()
}

/// One request: each line's English and the language it was taken for.
async fn ask(http: &reqwest::Client, lines: &[&str], from: &str) -> Result<Vec<(String, String)>> {
    let form: Vec<(&str, &str)> = lines.iter().map(|line| ("q", *line)).collect();
    let answer: Value = http
        .post(TRANSLATE)
        .query(&[("client", "dict-chrome-ex"), ("sl", from), ("tl", "en")])
        .form(&form)
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(reqwest::Error::without_url)
        .context("cannot reach the translator")?
        .json()
        .await
        .map_err(reqwest::Error::without_url)
        .context("unexpected answer from the translator")?;
    let answers: Vec<(String, String)> = answer
        .as_array()
        .context("unexpected answer from the translator")?
        .iter()
        .map(|answer| match answer {
            // With the language given, only the text comes back.
            Value::String(text) => (text.trim().to_owned(), from.to_owned()),
            pair => (
                pair[0].as_str().unwrap_or_default().trim().to_owned(),
                pair[1].as_str().unwrap_or_default().to_owned(),
            ),
        })
        .collect();
    anyhow::ensure!(
        answers.len() == lines.len(),
        "the translator skipped a line"
    );
    Ok(answers)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TTML: &str = r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:ttm="http://www.w3.org/ns/ttml#metadata" xml:lang="fr"><head><metadata><ttm:agent type="person" xml:id="v1"/><ttm:agent type="person" xml:id="v2"/></metadata></head><body><div><p begin="1.5" end="3" ttm:agent="v1"><span begin="1.5" end="2">some</span><span begin="2" end="2.2">thing</span> <span begin="2.2" end="3">blue</span> <span ttm:role="x-bg"><span begin="2.5" end="2.8">(oh)</span> <span begin="2.8" end="3.4">(no)</span></span><span ttm:role="x-translation">quelque chose</span></p><p begin="1:04.000" end="1:05.000" ttm:agent="v2">plain words</p></div></body></tt>"#;

    #[test]
    fn ttml_keeps_words_background_vocals_and_voices() {
        let lyrics = from_ttml(TTML).expect("timed words");
        assert!(lyrics.has_words());
        let first = &lyrics.lines[0];
        assert_eq!(first.text, "something blue");
        assert_eq!(
            first
                .words
                .iter()
                .map(|word| (word.start_ms, word.end_ms, word.text.as_str()))
                .collect::<Vec<_>>(),
            [
                (1500, 2000, "some"),
                (2000, 2200, "thing"),
                (2200, 3000, "blue")
            ]
        );
        assert_eq!(first.backing.as_ref().expect("backing").text, "(oh) (no)");
        assert_eq!(first.ends_ms(), Some(3400), "the background vocals end it");
        assert!(!first.second_voice);
        let second = &lyrics.lines[1];
        assert_eq!(
            (second.at_ms, second.text.as_str()),
            (Some(64_000), "plain words")
        );
        assert!(second.second_voice);
    }

    #[test]
    fn line_timing_alone_is_left_to_the_other_sources() {
        let text = r#"<tt xmlns="http://www.w3.org/ns/ttml"><body><div><p begin="1" end="2">a line</p></div></body></tt>"#;
        assert_eq!(from_ttml(text), None);
        assert_eq!(from_ttml("<html>busy</html>"), None);
        assert_eq!(from_ttml("not xml"), None);
    }

    #[test]
    fn clocks_in_every_shape() {
        assert_eq!(clock("25.203"), Some(25_203));
        assert_eq!(clock("3:13.148"), Some(193_148));
        assert_eq!(clock("1:02:03.4"), Some(3_723_400));
        assert_eq!(clock("25.2s"), Some(25_200));
        assert_eq!(clock("soon"), None);
        assert_eq!(clock("-1"), None);
    }

    fn query(title: &str, artist: &str, seconds: u32) -> Query {
        Query {
            artist: artist.into(),
            title: title.into(),
            album: String::new(),
            duration_ms: seconds * 1000,
        }
    }

    #[test]
    fn another_recording_or_artist_is_not_taken() {
        let results = serde_json::json!([
            {"title": "River", "artist": "Someone Else", "duration": 200.0},
            {"title": "River (Live)", "artist": "Ann", "duration": 260.0},
            {"title": "River", "artist": "Ann", "duration": 204.0},
            {"title": "River", "artist": "Bo & Ann", "duration": 201.0},
        ]);
        let seconds = |result: &Value| result["duration"].as_f64();
        let query = query("River", "Ann", 200);
        let found = best(&results, &query, "title", "artist", seconds);
        assert_eq!(found, [&results[3], &results[2]], "nearest length first");
    }

    #[test]
    fn a_title_in_another_script_needs_the_same_length() {
        let results = serde_json::json!([
            {"title": "Idol", "artist": "YOASOBI", "duration": 213.2},
            {"title": "Other", "artist": "YOASOBI", "duration": 240.0},
        ]);
        let seconds = |result: &Value| result["duration"].as_f64();
        let query = query("\u{30a2}\u{30a4}\u{30c9}\u{30eb}", "YOASOBI", 213);
        assert_eq!(
            best(&results, &query, "title", "artist", seconds),
            [&results[0]]
        );
    }

    #[test]
    fn ids_from_an_answer_cannot_leave_their_place_in_the_url() {
        assert!(is_plain_id("USUG12400910"));
        assert!(!is_plain_id("../x"));
        assert!(!is_plain_id(""));
    }

    #[test]
    fn blank_and_unchanged_answers_are_asked_again() {
        let pair = |text: &str, language: &str| (text.to_owned(), language.to_owned());
        let answers = [
            pair("The night", "es"),
            pair("", ""),
            pair("baila", "en"),
            pair("", "es"),
        ];
        let lines = ["La noche", "\u{266a}", "Baila", "Otra vez"];
        assert_eq!(untranslated(&answers, &lines), [2, 3], "notes are no words");
        assert_eq!(
            main_language(&answers, lines.len()).as_deref(),
            Some("es"),
            "and in the song's own language"
        );
        assert_eq!(main_language(&[pair("Hey", "en")], 1), None);
    }

    #[tokio::test]
    async fn a_cached_answer_needs_no_network() {
        let folder = std::env::temp_dir().join(format!("spotifast-words-{}", std::process::id()));
        let query = query("River", "Ann", 200);
        let found = from_ttml(TTML);
        lyrics::store(&cache_path(&folder, &query), &found);
        let http = crate::http::build_client(&Default::default()).expect("a client");
        let cached = fetch(&http, &folder, &query).await;
        let _ = std::fs::remove_dir_all(&folder);
        assert_eq!(cached, found);
    }
}
