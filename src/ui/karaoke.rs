//! Lyrics lit up word by word as they are sung.
//!
//! The sizes, brightness and movement follow Spicy Lyrics: a fill sweeps
//! across each word while it is sung and the word rises and grows a little,
//! a note held for a second or more swells letter by letter, background
//! vocals sit smaller under the line they answer, and a line in another
//! language has its English beneath it.
//!
//! Letters are laid out once at their size and then coloured and moved by
//! their vertices, so the font atlas holds each of them once (#954) and a
//! line costs no new layout while it plays.

use std::ops::Range;
use std::sync::Arc;

use egui::{Color32, Galley, Id, Painter, Pos2, Rect, Response, Sense, Ui, Vec2, pos2, vec2};

use crate::lyrics::{Line, Lyrics, Word};
use crate::theme;

/// Background vocals and translations, next to the line's own size.
const BACKING_SIZE: f32 = 0.75;
const ENGLISH_SIZE: f32 = 0.6;
/// How bright words are: sung and not yet, in a line and behind it.
const LIT: f32 = 1.0;
const UNLIT: f32 = 0.45;
const BACKING_LIT: f32 = 0.7;
const BACKING_UNLIT: f32 = 0.3;
const ENGLISH_LIT: f32 = 0.65;
/// A whole line before its turn and after it, next to the one being sung.
const WAITING: f32 = 0.6;
const SUNG: f32 = 0.45;
/// The fill's soft edge, as a share of the word.
const SOFT_EDGE: f32 = 0.2;
/// How far a word grows and rises at the height of it.
const GROWTH: f32 = 0.04;
const RISE: f32 = 0.035;
/// A note held this long swells letter by letter, this much.
const HELD_MS: u32 = 1000;
const HELD_LETTERS: usize = 12;
const HELD_GROWTH: f32 = 0.14;
/// The share of the width a duet's two voices each leave free.
const DUET_INSET: f32 = 0.15;
/// Room at the ends of a row for a word to grow into.
const GROWING_ROOM: f32 = 0.97;
/// The band playing on for this long gets its own row of dots.
const INTERLUDE_MS: u32 = 4500;
/// Words light up a touch before they are heard, which reads as on time.
const LEAD_MS: u32 = 70;
/// How long a line takes to light up or fade.
const FADE_SECONDS: f32 = 0.2;
/// Frames a second while words are being sung.
const FRAMES: u32 = 60;

/// How lyrics are drawn: letter size, colour and the width to wrap in.
#[derive(Clone, Copy)]
pub struct Look {
    pub size: f32,
    pub color: Color32,
    pub width: f32,
    /// Two voices share the song, one on each side.
    pub duet: bool,
}

impl Look {
    pub fn new(lyrics: &Lyrics, size: f32, color: Color32, width: f32) -> Self {
        Self {
            size,
            color,
            width,
            duet: lyrics.lines.iter().any(|line| line.second_voice),
        }
    }
}

/// Where a line is in the song.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Turn {
    Waiting,
    Singing,
    Sung,
}

fn turn(line: &Line, position_ms: u32) -> Turn {
    let starts = line.at_ms.unwrap_or(0);
    if position_ms < starts {
        Turn::Waiting
    } else if line.ends_ms().is_none_or(|ends| position_ms < ends) {
        Turn::Singing
    } else {
        Turn::Sung
    }
}

/// How much of a word has been sung, from 0 to 1.
fn progress(start_ms: u32, end_ms: u32, position_ms: f32) -> f32 {
    let (start, end) = (start_ms as f32, end_ms as f32);
    ((position_ms - start) / (end - start).max(1.0)).clamp(0.0, 1.0)
}

/// 0 at both ends and 1 at the height of the word, a little past its middle.
fn swell(progress: f32) -> f32 {
    let smooth = |t: f32| t * t * (3.0 - 2.0 * t);
    const TOP: f32 = 0.6;
    if progress < TOP {
        smooth(progress / TOP)
    } else {
        smooth((1.0 - progress) / (1.0 - TOP))
    }
}

/// Where each word is in `text`, in bytes. A word that isn't there gets an
/// empty range and is simply never lit on its own.
fn places(text: &str, words: &[Word]) -> Vec<Range<usize>> {
    let mut from = 0;
    words
        .iter()
        .map(|word| match text[from..].find(word.text.as_str()) {
            Some(at) if !word.text.is_empty() => {
                let start = from + at;
                from = start + word.text.len();
                start..from
            }
            _ => from..from,
        })
        .collect()
}

/// Brightness at `x` for a fill that has come `progress` of the way from
/// `left` to `right`.
fn fill_at(x: f32, left: f32, right: f32, progress: f32, rtl: bool) -> f32 {
    if progress <= 0.0 {
        return 0.0;
    }
    if progress >= 1.0 {
        return 1.0;
    }
    let soft = ((right - left) * SOFT_EDGE).max(1.0);
    let into = if rtl { right - x } else { x - left };
    let edge = progress * (right - left + soft) - soft;
    1.0 - ((into - edge) / soft).clamp(0.0, 1.0)
}

/// `galley` with each of `words` coloured and moved for how far the song is.
fn sweep(
    galley: &Arc<Galley>,
    text: &str,
    words: &[Word],
    position_ms: f32,
    size: f32,
    [unlit, lit]: [Color32; 2],
    still: bool,
) -> Arc<Galley> {
    let places = places(text, words);
    let mut galley = Arc::clone(galley);
    for placed in &mut Arc::make_mut(&mut galley).rows {
        let row = Arc::make_mut(&mut placed.row);
        // The words on this row, with the room each takes.
        let mut spans: Vec<(usize, f32, f32, usize)> = Vec::new();
        let word_of = |cluster: u32| {
            let at = cluster as usize;
            places.iter().position(|place| place.contains(&at))
        };
        for glyph in &row.glyphs {
            let Some(word) = word_of(glyph.cluster) else {
                continue;
            };
            let (left, right) = (glyph.pos.x, glyph.pos.x + glyph.advance_width);
            match spans.iter_mut().find(|span| span.0 == word) {
                Some(span) => {
                    span.1 = span.1.min(left);
                    span.2 = span.2.max(right);
                    span.3 += 1;
                }
                None => spans.push((word, left, right, 1)),
            }
        }
        let middle = row.size.y * 0.55;
        let vertices = row.visuals.glyph_vertex_range.clone();
        // A glyph's vertices run up to where the next one's begin.
        let mut starts: Vec<usize> = row
            .glyphs
            .iter()
            .map(|glyph| glyph.first_vertex as usize)
            .collect();
        starts.push(vertices.end);
        starts.sort_unstable();
        let mut index_in_word = std::collections::HashMap::<usize, usize>::new();
        for glyph in &row.glyphs {
            let first = glyph.first_vertex as usize;
            let Some(word) = word_of(glyph.cluster) else {
                continue;
            };
            let nth = {
                let nth = index_in_word.entry(word).or_default();
                *nth += 1;
                *nth - 1
            };
            let after = starts[starts
                .partition_point(|start| *start <= first)
                .min(starts.len() - 1)];
            let Some(&(_, left, right, letters)) = spans.iter().find(|span| span.0 == word) else {
                continue;
            };
            let timed = &words[word];
            let sung = progress(timed.start_ms, timed.end_ms, position_ms);
            let held = timed.end_ms - timed.start_ms >= HELD_MS
                && (2..=HELD_LETTERS).contains(&letters)
                && !glyph.rtl;
            // A held note's letters take their turn one after another.
            let (grow, pivot) = if held {
                let step = (timed.end_ms - timed.start_ms) as f32 / letters as f32;
                let from = timed.start_ms as f32 + step * nth as f32;
                let own = ((position_ms - from) / (step * 1.6)).clamp(0.0, 1.0);
                (
                    HELD_GROWTH * swell(own),
                    glyph.pos.x + glyph.advance_width / 2.0,
                )
            } else {
                (GROWTH * swell(sung), (left + right) / 2.0)
            };
            let grow = if still { 0.0 } else { grow };
            let rise = grow / GROWTH.max(0.001) * RISE.min(GROWTH) * size * 0.6;
            for vertex in &mut row.visuals.mesh.vertices[first..after.max(first)] {
                let fill = fill_at(vertex.pos.x, left, right, sung, glyph.rtl);
                vertex.color = if glyph.is_color {
                    // A colour emoji keeps its colours and only dims.
                    Color32::WHITE
                        .gamma_multiply(f32::from(unlit.lerp_to_gamma(lit, fill).a()) / 255.0)
                } else {
                    unlit.lerp_to_gamma(lit, fill)
                };
                vertex.pos.x = pivot + (vertex.pos.x - pivot) * (1.0 + grow);
                vertex.pos.y = middle + (vertex.pos.y - middle) * (1.0 + grow) - rise;
            }
        }
    }
    galley
}

/// Where a line starts, the pause before it, and its words.
type Row = (f32, Option<(u32, u32)>, Block);

/// One line laid out: the words, the background vocals and the English.
struct Block {
    lead: Arc<Galley>,
    backing: Option<Arc<Galley>>,
    english: Option<Arc<Galley>>,
    height: f32,
}

impl Block {
    fn new(painter: &Painter, line: &Line, look: &Look) -> Self {
        let room = if look.duet { 1.0 - DUET_INSET } else { 1.0 };
        let wrap = look.width * room * GROWING_ROOM;
        let lay = |text: &str, font| {
            crate::bidi::layout(painter, text, font, look.color, wrap, usize::MAX, None)
        };
        // A timed line with no words is the band playing on.
        let text = if line.text.is_empty() && line.at_ms.is_some() {
            "\u{266a}"
        } else {
            line.text.as_str()
        };
        let lead = lay(text, theme::bold(look.size));
        let backing = line
            .backing
            .as_ref()
            .map(|backing| lay(&backing.text, theme::semibold(look.size * BACKING_SIZE)));
        let english = line
            .english
            .as_ref()
            .map(|english| lay(english, theme::medium(look.size * ENGLISH_SIZE)));
        let height = lead.size().y
            + english.as_ref().map_or(0.0, |text| text.size().y)
            + backing.as_ref().map_or(0.0, |text| text.size().y);
        Self {
            lead,
            backing,
            english,
            height,
        }
    }

    /// Paints the line in `rect`.
    fn paint(
        &self,
        painter: &Painter,
        rect: Rect,
        line: &Line,
        look: &Look,
        position_ms: u32,
        Light { lit, shown }: Light,
    ) {
        let turn = turn(line, position_ms);
        let at = position_ms as f32;
        let still = crate::motion::seconds(painter.ctx(), 1.0) == 0.0;
        // The line's brightness next to the one being sung.
        let quiet = if turn == Turn::Sung { SUNG } else { WAITING };
        let whole = (quiet + (1.0 - quiet) * lit) * shown;
        let color = |alpha: f32| look.color.gamma_multiply((alpha * whole).clamp(0.0, 1.0));
        let place = |galley: &Galley, top: f32| {
            let x = if line.second_voice && galley.job.halign == egui::Align::LEFT {
                rect.right() - galley.size().x
            } else if galley.job.halign == egui::Align::RIGHT {
                rect.right()
            } else {
                rect.left()
            };
            pos2(x, top)
        };
        let words = |galley: &Arc<Galley>, text: &str, words: &[Word], range: [f32; 2], top| {
            let pos = place(galley, top);
            let [unlit, full] = range;
            if turn == Turn::Singing && !words.is_empty() {
                let colors = [color(unlit), color(full)];
                let swept = sweep(galley, text, words, at, look.size, colors, still);
                painter.galley(pos, swept, look.color);
            } else {
                // Fading out, a sung line starts from all of it lit.
                let alpha = if turn == Turn::Waiting && !words.is_empty() {
                    unlit
                } else {
                    full
                };
                painter.galley_with_override_text_color(pos, Arc::clone(galley), color(alpha));
            }
        };
        let mut top = rect.top();
        words(&self.lead, &line.text, &line.words, [UNLIT, LIT], top);
        top += self.lead.size().y;
        if let Some(english) = &self.english {
            painter.galley_with_override_text_color(
                place(english, top),
                Arc::clone(english),
                color(ENGLISH_LIT),
            );
            top += english.size().y;
        }
        if let (Some(galley), Some(backing)) = (&self.backing, &line.backing) {
            words(
                galley,
                &backing.text,
                &backing.words,
                [BACKING_UNLIT, BACKING_LIT],
                top,
            );
        }
    }
}

/// How bright a line is painted: `lit` is how far it has come from quiet to
/// its full brightness, and `shown` dims all of it.
#[derive(Clone, Copy)]
struct Light {
    lit: f32,
    shown: f32,
}

/// How lit a line is, easing between quiet and sung.
fn lit(ctx: &egui::Context, id: Id, singing: bool) -> f32 {
    ctx.animate_bool_with_time(id, singing, crate::motion::seconds(ctx, FADE_SECONDS))
}

/// Draws a line where the layout is, and answers for it. `away` is how many
/// lines it is from the one being sung.
pub fn line(
    ui: &mut Ui,
    id: Id,
    line: &Line,
    look: &Look,
    position_ms: u32,
    away: usize,
) -> Response {
    let position_ms = position_ms.saturating_add(LEAD_MS);
    let block = Block::new(ui.painter(), line, look);
    let (rect, response) = ui.allocate_exact_size(vec2(look.width, block.height), Sense::click());
    response
        .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, ui.is_enabled(), &line.text));
    let singing = turn(line, position_ms) == Turn::Singing;
    let lit = lit(ui.ctx(), id, singing);
    if ui.is_rect_visible(rect) {
        let light = Light {
            lit,
            shown: near(away),
        };
        block.paint(ui.painter(), rect, line, look, position_ms, light);
    }
    response
}

/// Lines further from the one being sung are quieter.
fn near(away: usize) -> f32 {
    1.0 - (away as f32 * 0.07).min(0.4)
}

/// When the band plays on before line `index`, if for long enough to show.
fn interlude(lyrics: &Lyrics, index: usize) -> Option<(u32, u32)> {
    let until = lyrics.lines.get(index)?.at_ms?;
    let from = match index.checked_sub(1) {
        // Two voices can overlap, so the last to end is not always the last.
        Some(_) => lyrics.lines[..index]
            .iter()
            .rev()
            .take(4)
            .try_fold(0, |latest: u32, line| {
                line.ends_ms().map(|ends| latest.max(ends))
            })?,
        None => 0,
    };
    (until.saturating_sub(from) > INTERLUDE_MS).then_some((from, until))
}

/// The row of dots before line `index`, filling one by one until its words
/// come. Nothing, and no room, where the band doesn't play on.
pub fn dots(ui: &mut Ui, lyrics: &Lyrics, index: usize, look: &Look, position_ms: u32) {
    let Some(span) = interlude(lyrics, index) else {
        return;
    };
    let (rect, _) = ui.allocate_exact_size(vec2(look.width, look.size), Sense::hover());
    paint_dots(ui.painter(), rect.left_top(), look, span, position_ms);
}

fn paint_dots(painter: &Painter, at: Pos2, look: &Look, (from, until): (u32, u32), now: u32) {
    if now < from || now >= until {
        return;
    }
    let sung = progress(from, until, now as f32) * 3.0;
    for dot in 0..3 {
        let own = (sung - dot as f32).clamp(0.0, 1.0);
        let radius = look.size * 0.17 * (0.75 + 0.25 * own);
        painter.circle_filled(
            at + vec2(look.size * (0.25 + 0.62 * dot as f32), look.size * 0.5),
            radius,
            look.color.gamma_multiply(0.35 + 0.65 * own),
        );
    }
}

/// Keeps the frames coming while a song with timed words plays.
pub fn animate(ctx: &egui::Context, playing: bool) {
    if playing {
        theme::visualiser_frame(ctx, Some(FRAMES));
    }
}

/// What [`column`] follows.
pub struct Song<'a> {
    pub lyrics: &'a Lyrics,
    pub position_ms: u32,
    pub duration_ms: u32,
}

/// Lyrics filling `rect` on their own, the line being sung near the middle
/// and the rest gliding past it. Returns the time of a line that was clicked.
///
/// This is the view for places with no room for a scroll bar or a Follow
/// button: it always follows the song.
pub fn column(
    ui: &mut Ui,
    rect: Rect,
    id: Id,
    song: &Song<'_>,
    size: f32,
    color: Color32,
) -> Option<u32> {
    let Song {
        lyrics,
        position_ms,
        duration_ms,
    } = *song;
    let look = Look::new(lyrics, size, color, rect.width());
    let at = position_ms.saturating_add(LEAD_MS);
    let gap = size * 0.6;
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let active = lyrics.active_line(at);
    let mut top = 0.0;
    let mut middle = 0.0;
    let mut rows: Vec<Row> = Vec::with_capacity(lyrics.lines.len());
    for (index, line) in lyrics.lines.iter().enumerate() {
        let span = interlude(lyrics, index);
        if let Some((from, until)) = span {
            if (from..until).contains(&at) {
                middle = top + size / 2.0;
            }
            top += size + gap;
        }
        let block = Block::new(&painter, line, &look);
        let singing_now = span.is_none_or(|(_, until)| at >= until);
        if active == Some(index) && singing_now {
            middle = top + block.lead.size().y / 2.0;
            // Dots after this line take over from it while they show.
            if let Some((from, until)) = interlude(lyrics, index + 1)
                && (from..until).contains(&at)
            {
                middle = top + block.height + gap + size / 2.0;
            }
        }
        rows.push((top, span, block));
        top += rows.last().map_or(0.0, |row| row.2.height) + gap;
    }
    if !lyrics.synced && duration_ms > 0 {
        // Words without timing can only be followed by the clock.
        let sung = (position_ms as f32 / duration_ms as f32).clamp(0.0, 1.0);
        middle = (top * sung).clamp(rect.height() * 0.4, top.max(rect.height() * 0.4));
    }
    let scroll = ui.ctx().animate_value_with_time(
        id.with("scroll"),
        middle,
        crate::motion::seconds(ui.ctx(), 0.45),
    );
    let offset = rect.top() + rect.height() * 0.42 - scroll;
    let mut seek = None;
    for (index, (line, (top, span, block))) in lyrics.lines.iter().zip(&rows).enumerate() {
        if let Some(span) = span {
            let at_row = pos2(rect.left(), offset + top - size - gap);
            paint_dots(&painter, at_row, &look, *span, at);
        }
        let row = Rect::from_min_size(
            pos2(rect.left(), offset + top),
            Vec2::new(rect.width(), block.height),
        );
        let row_id = id.with(index);
        let singing = !lyrics.synced
            || (active == Some(index) && line.words.is_empty())
            || (!line.words.is_empty() && turn(line, at) == Turn::Singing);
        let lit = lit(ui.ctx(), row_id, singing);
        if !row.intersects(rect) {
            continue;
        }
        let response = ui.interact(row.intersect(rect), row_id.with("line"), Sense::click());
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &line.text));
        if response.clicked() && lyrics.synced {
            seek = line.at_ms;
        }
        // Fades into the edges rather than being cut by them.
        let edge = ((row.center().y - rect.top()).min(rect.bottom() - row.center().y)
            / (size * 1.2))
            .clamp(0.0, 1.0);
        let away = active.map_or(index, |active| active.abs_diff(index));
        let shown = edge * if lyrics.synced { near(away) } else { 1.0 };
        block.paint(&painter, row, line, &look, at, Light { lit, shown });
    }
    seek
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyrics::Backing;

    fn word(start_ms: u32, end_ms: u32, text: &str) -> Word {
        Word {
            start_ms,
            end_ms,
            text: text.into(),
        }
    }

    fn sung_line() -> Line {
        Line {
            at_ms: Some(1000),
            text: "go going gone".into(),
            words: vec![
                word(1000, 1400, "go"),
                word(1400, 1800, "going"),
                word(1800, 2600, "gone"),
            ],
            backing: Some(Backing {
                text: "(gone)".into(),
                words: vec![word(2400, 3000, "(gone)")],
            }),
            ..Line::default()
        }
    }

    #[test]
    fn repeated_letters_find_their_own_word() {
        let line = sung_line();
        assert_eq!(places(&line.text, &line.words), [0..2, 3..8, 9..13]);
        assert_eq!(
            places("a b", &[word(0, 1, "x"), word(1, 2, "b")]),
            [0..0, 2..3]
        );
    }

    #[test]
    fn a_line_is_sung_until_its_background_vocals_end() {
        let line = sung_line();
        assert_eq!(turn(&line, 999), Turn::Waiting);
        assert_eq!(turn(&line, 1000), Turn::Singing);
        assert_eq!(turn(&line, 2999), Turn::Singing, "still answering");
        assert_eq!(turn(&line, 3000), Turn::Sung);
    }

    #[test]
    fn the_fill_runs_the_way_the_text_reads() {
        for rtl in [false, true] {
            let (start, end) = if rtl { (100.0, 0.0) } else { (0.0, 100.0) };
            assert_eq!(fill_at(start, 0.0, 100.0, 0.0, rtl), 0.0);
            assert!(fill_at(start, 0.0, 100.0, 0.5, rtl) > 0.99);
            assert!(fill_at(end, 0.0, 100.0, 0.5, rtl) < 0.01);
            assert_eq!(fill_at(end, 0.0, 100.0, 1.0, rtl), 1.0);
        }
    }

    #[test]
    fn a_word_settles_back_where_it_was() {
        assert_eq!(swell(0.0), 0.0);
        assert!(swell(0.6) > 0.99);
        assert!(swell(1.0).abs() < 1e-6);
    }

    #[test]
    fn dots_show_only_where_the_band_plays_on() {
        let mut lyrics = Lyrics {
            lines: vec![sung_line(), sung_line()],
            synced: true,
            instrumental: false,
        };
        lyrics.lines[1].at_ms = Some(9000);
        assert_eq!(interlude(&lyrics, 0), None, "a second is no interlude");
        assert_eq!(interlude(&lyrics, 1), Some((3000, 9000)));
        lyrics.lines[0].words.clear();
        lyrics.lines[0].backing = None;
        assert_eq!(interlude(&lyrics, 1), None, "no telling when it ended");
    }

    /// Half way through, the first words are bright, the last are not, and
    /// nothing has been laid out again to show it.
    #[test]
    fn words_light_up_in_order() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut checked = false;
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let line = sung_line();
            let font = theme::bold(20.0);
            let painter = ui.painter().clone();
            let galley = painter.layout_no_wrap(line.text.clone(), font, Color32::WHITE);
            let colors = [Color32::from_gray(50), Color32::WHITE];
            let swept = sweep(
                &galley,
                &line.text,
                &line.words,
                1800.0,
                20.0,
                colors,
                false,
            );
            let row = &swept.rows[0];
            let color_of = |index: usize| {
                row.visuals.mesh.vertices[row.glyphs[index].first_vertex as usize].color
            };
            assert_eq!(color_of(0), Color32::WHITE);
            assert_eq!(color_of(12), Color32::from_gray(50));
            assert_eq!(swept.size(), galley.size());
            checked = true;
        });
        output.textures_delta.clear();
        assert!(checked);
    }
}
