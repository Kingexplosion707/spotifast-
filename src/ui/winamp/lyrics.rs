//! Lyrics in the mini player: a panel in the stack under the playlist, in the
//! same frame `gen.bmp` draws around MilkDrop, with the words lit up as they
//! are sung. Beside a Windows Media Player skin, whose shape leaves no room
//! for a panel, the same frame is a small window of its own.

use egui::{Align2, Color32, Id, Rect, Sense, vec2};

use crate::app::{App, NowPlaying};
use crate::i18n::gettext;
use crate::model::{Action, Loadable};
use crate::skin::layout::{self, Area};
use crate::skin::{Sheet, generic};
use crate::theme;
use crate::ui::karaoke;

use super::View;

/// Winamp's frame spells its titles with the skin's own letters.
const TITLE: &str = "LYRICS";
/// The size of the words, in skin pixels, and the least they get on a screen
/// where a skin pixel is one point.
const WORDS: f32 = 13.0;
const WORDS_LEAST: f32 = 15.0;
/// Room between the frame and the words, in skin pixels.
const MARGIN: f32 = 8.0;

/// The panel, its top left at the view's origin.
pub(super) fn show(app: &mut App, view: &mut View, now: Option<&NowPlaying>, focused: bool) {
    let ctx = view.ui.ctx().clone();
    let width = layout::WINDOW_WIDTH;
    let height = super::clamped_panel(app.settings.winamp_lyrics_height);

    // What the frame's sprites leave over between them.
    view.fill(0, 0, width, height, Color32::BLACK);
    let skin = view.skin;
    let letters = generic::letters(skin.sheet(Sheet::Gen), focused);
    let title_width = generic::title_width(&letters, TITLE);
    for (sprite, x, y) in generic::frame(width, height, title_width, focused) {
        view.sprite_at(sprite, x, y);
    }
    for (sprite, x, y) in generic::title(&letters, TITLE, width) {
        view.sprite_at(sprite, x, y);
    }

    let unit = view.unit;
    let inside = view.rect(generic::inside(width, height));
    backdrop(app, view, now, inside);
    words(app, view, now, inside.shrink(MARGIN * unit), unit);

    let bar = Area::new(0, 0, width, generic::TOP_HEIGHT);
    let title = view.interact(bar, "lyrics-title", Sense::click_and_drag());
    if title.drag_started() {
        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
    let close_area = generic::close_button(width);
    let close = view.interact(close_area, "lyrics-close", Sense::click());
    if close.is_pointer_button_down_on() {
        view.sprite(generic::CLOSE_PRESSED, close_area);
    }
    if close
        .on_hover_text(gettext(app.locale, "Close").as_ref())
        .clicked()
    {
        app.actions.push(Action::ToggleWinampLyrics);
    }
    grip(app, view, width, height);
}

/// The song's blurred cover, dark enough for the words, or the window's own
/// background while there is none.
fn backdrop(app: &mut App, view: &View, now: Option<&NowPlaying>, inside: Rect) {
    let painter = view.ui.painter().with_clip_rect(inside);
    painter.rect_filled(inside, 0.0, Color32::from_gray(16));
    let art = now.and_then(|now| now.art_small.clone().or_else(|| now.art_url.clone()));
    if let Some(texture) =
        app.lyrics_backdrop
            .texture(view.ui.ctx(), app.backend.art(), art.as_deref())
    {
        let uv = crate::ui::lyrics::cover_uv(inside.size(), texture.resolution_vec2());
        painter.image(texture.id(), inside, uv, Color32::from_gray(110));
    }
}

fn words(app: &mut App, view: &mut View, now: Option<&NowPlaying>, rect: Rect, unit: f32) {
    let size = (WORDS * unit).max(WORDS_LEAST);
    let note = |view: &View, text: &str| {
        let font = theme::semibold(size * 0.75);
        let color = Color32::from_white_alpha(170);
        let galley = view
            .ui
            .painter()
            .layout(text.to_owned(), font, color, rect.width());
        let at = Align2::CENTER_CENTER.anchor_size(rect.center(), galley.size());
        view.ui.painter().galley(at.min, galley, color);
    };
    let Some(now) = now else {
        note(view, &gettext(app.locale, "Nothing playing"));
        return;
    };
    // Ask when the panel opens or the song changes. A failure retries on the
    // app's own clock.
    if app.lyrics_uri.as_deref() != Some(now.uri.as_str())
        || matches!(app.lyrics, Loadable::NotLoaded)
    {
        app.request_lyrics();
    }
    let lyrics = match &app.lyrics {
        Loadable::Loaded(Some(lyrics)) if !lyrics.instrumental => lyrics.clone(),
        Loadable::Loaded(Some(_)) => {
            note(view, &gettext(app.locale, "Instrumental"));
            return;
        }
        Loadable::Loaded(None) | Loadable::Failed(_) => {
            note(view, &gettext(app.locale, "No lyrics"));
            return;
        }
        Loadable::NotLoaded | Loadable::Loading => {
            note(view, &gettext(app.locale, "Loading…"));
            return;
        }
    };
    let id = Id::unique(("winamp-lyrics", &now.uri));
    let song = karaoke::Song {
        lyrics: &lyrics,
        position_ms: now.position_ms,
        duration_ms: now.duration_ms,
    };
    if let Some(at_ms) = karaoke::column(view.ui, rect, id, &song, size, Color32::WHITE) {
        app.actions.push(Action::Seek(at_ms));
    }
    if lyrics.has_words() {
        karaoke::animate(view.ui.ctx(), now.playing);
    }
}

/// The corner that makes the panel taller, in whole skin pixels so the
/// frame's tiles stay crisp.
fn grip(app: &mut App, view: &mut View, width: u32, height: u32) {
    let response = view
        .interact(generic::grip(width, height), "lyrics-grip", Sense::drag())
        .on_hover_cursor(egui::CursorIcon::ResizeVertical);
    if response.dragged() {
        app.winamp.lyrics_resize += response.drag_delta().y / view.unit;
        let steps = app.winamp.lyrics_resize.trunc();
        app.winamp.lyrics_resize -= steps;
        if steps != 0.0 {
            let wanted = (i64::from(height) + steps as i64).max(0) as u32;
            app.actions
                .push(Action::SetWinampLyricsHeight(super::clamped_panel(wanted)));
        }
    }
    if response.drag_stopped() {
        app.winamp.lyrics_resize = 0.0;
    }
}

/// The panel as a window beside a Windows Media Player skin.
pub(super) fn window(app: &mut App, ctx: &egui::Context) {
    if !app.settings.winamp_lyrics_open {
        return;
    }
    let unit = super::unit(app, ctx);
    let height = super::clamped_panel(app.settings.winamp_lyrics_height);
    let size = vec2(layout::WINDOW_WIDTH as f32, height as f32) * unit;
    let mut builder = egui::ViewportBuilder::default()
        .with_title("Spotifast lyrics")
        .with_decorations(false)
        .with_resizable(false)
        .with_inner_size(size)
        .with_min_inner_size(size)
        .with_max_inner_size(size)
        .with_taskbar(false);
    if app.settings.winamp_on_top && app.window_level_supported {
        builder = builder.with_always_on_top();
    }
    let skin = app.winamp.skin.clone();
    let textures = app.winamp.textures(ctx);
    let now = app.now_playing();
    ctx.show_viewport_immediate(
        egui::ViewportId::from_hash_of("winamp-lyrics"),
        builder,
        |ui, _class| {
            let ctx = ui.ctx().clone();
            let focused = ctx.input(|input| input.viewport().focused.unwrap_or(true));
            if ctx.input(|input| input.viewport().close_requested()) {
                app.actions.push(Action::ToggleWinampLyrics);
            }
            super::super::keys::handle(app, &ctx);
            let origin = ui.max_rect().min;
            let mut view = View {
                ui,
                origin,
                unit,
                skin: &skin,
                textures: &textures,
                mask: None,
            };
            show(app, &mut view, now.as_ref(), focused);
        },
    );
}
