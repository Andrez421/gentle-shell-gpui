//! The player as it shows: the ♪ button in the title bar and the island it
//! opens (the piece over a moving equalizer, controls, volume and the mood
//! field).

use crate::shared::button::ActionButton;
use gentle_core::spotify::Provider;
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, Textarea};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::slider::Slider;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Selectable, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Job, Music};
use crate::shared::language;
use crate::shared::ui;

/// The equalizer's height and bar count.
const EQ_H: f32 = 40.;
const EQ_BARS: usize = 34;

/// A stable 0..1 per bar, so each bar keeps its own pace.
fn bar_seed(i: usize, salt: u32) -> f32 {
    let mut x = (i as u32).wrapping_mul(0x9E37_79B9) ^ salt.wrapping_mul(0x85EB_CA6B);
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    (x & 0xFFFF) as f32 / 65536.
}

/// Bar `i`'s height (0..1) at time `t`: two slow waves rolling across the
/// bars and a quicker flicker of its own. gentle-stream's `ctl --json`
/// reports no levels, so this follows the music's pulse, not its sound.
fn bar_level(i: usize, t: f32) -> f32 {
    let x = i as f32 / EQ_BARS as f32;
    let swell = 0.5 + 0.5 * (t * 1.1 - x * 5.5).sin();
    let roll = 0.5 + 0.5 * (t * 0.6 + x * 9.0 + 1.3).sin();
    let own = 0.5 + 0.5 * (t * (2.2 + 2.6 * bar_seed(i, 1)) + 6.3 * bar_seed(i, 2)).sin();
    // Lower in the middle-low range less, so the shape reads as music.
    let tilt = 0.75 + 0.25 * (std::f32::consts::PI * x).sin();
    ((0.15 + 0.45 * swell * roll + 0.4 * own * swell) * tilt).clamp(0.06, 1.)
}

impl Music {
    /// The piece: a petal disc with a note, its name and what it is, and the
    /// stop button; or the invitation to start.
    fn render_header(&self, cx: &mut Context<Self>) -> Div {
        let (title, details) = match &self.state {
            Some(state) => {
                let mut details = state.details();
                if !state.mood.is_empty() {
                    details = format!("{details} · \u{201c}{}\u{201d}", state.mood);
                }
                (state.name.clone(), details)
            }
            None => match self.provider {
                Provider::Gentle => (
                    language::text(cx, "music.title"),
                    language::text(cx, "music.subtitle"),
                ),
                Provider::Spotify => (
                    language::text(cx, "music.spotify.title"),
                    if !self.spotify_client_configured {
                        language::text(cx, "music.spotify.client.subtitle")
                    } else if self.spotify_connected {
                        language::text(cx, "music.spotify.subtitle")
                    } else {
                        language::text(cx, "music.spotify.connect_hint")
                    },
                ),
                Provider::Youtube => (
                    language::text(cx, "music.youtube.title"),
                    if self.youtube_connected {
                        language::text(cx, "music.youtube.subtitle")
                    } else {
                        language::text(cx, "music.youtube.connect_hint")
                    },
                ),
            },
        };
        h_flex()
            .gap_2p5()
            .child(
                div()
                    .size(rems(36. / 16.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(rems(ui::ISLAND_ROW / 16.))
                    .bg(ui::petal().opacity(0.14))
                    .text_color(ui::petal())
                    .child(Icon::new(IconName::Music).small()),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ui::fg())
                            .truncate()
                            .child(title),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(ui::muted())
                            .truncate()
                            .child(details),
                    ),
            )
            .when(self.state.is_some(), |d| {
                d.child(
                    ActionButton::new("music-stop")
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(IconName::Square))
                        .tooltip(language::text(cx, "music.stop_tip"))
                        .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                )
            })
    }

    /// The simple provider toggle: Gentle Music or Spotify.
    fn render_provider(&self, cx: &mut Context<Self>) -> Div {
        let labels: Vec<String> = [
            language::text(cx, "music.provider.gentle"),
            language::text(cx, "music.provider.spotify"),
            language::text(cx, "music.provider.youtube"),
        ]
        .to_vec();
        let selected = Provider::ALL.iter().position(|p| *p == self.provider);
        h_flex().w_full().min_w_0().child(ui::segmented(
            "music-provider",
            language::text(cx, "music.provider.label"),
            &labels,
            selected,
            cx.listener(|this, index: &usize, window, cx| {
                this.set_provider(Provider::ALL[*index], window, cx);
            }),
        ))
    }

    /// First-run Spotify setup: each user creates their own Spotify app and
    /// pastes its Client ID here; the redirect URI below goes in that app.
    fn render_spotify_client_setup(&self, cx: &mut Context<Self>) -> Div {
        let step = |text: String| div().w_full().text_xs().text_color(ui::muted()).child(text);
        v_flex()
            .w_full()
            .gap_2()
            .child(step(language::text(cx, "music.spotify.client.step1")))
            .child(step(language::text(cx, "music.spotify.client.step2")))
            .child(
                div()
                    .w_full()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(ui::well())
                    .font_family(ui::mono())
                    .text_xs()
                    .text_color(ui::fg())
                    .child("http://127.0.0.1:8888/callback"),
            )
            .child(step(language::text(cx, "music.spotify.client.step3")))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        ui::field().flex_1().child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.client_id_input).appearance(false).small()),
                        ),
                    )
                    .child(
                        ActionButton::new("music-spotify-client-save")
                            .small()
                            .primary()
                            .label(language::text(cx, "music.spotify.client.save"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save_spotify_client_id(window, cx)
                            })),
                    ),
            )
            .child(
                ActionButton::new("music-spotify-dashboard")
                    .ghost()
                    .small()
                    .icon(Icon::new(IconName::ArrowUpRight))
                    .label(language::text(cx, "music.spotify.client.dashboard"))
                    .on_click(cx.listener(|this, _, _, cx| this.open_spotify_dashboard(cx))),
            )
            .when_some(self.note.clone(), |d, (text, ok)| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(if ok { ui::success() } else { ui::danger() })
                        .child(text),
                )
            })
    }

    /// Spotify login: open consent in the browser and wait for the loopback.
    fn render_spotify_connect(&self, cx: &mut Context<Self>) -> Div {
        v_flex()
            .gap_2()
            .items_center()
            .child(
                ActionButton::new("music-spotify-connect")
                    .small()
                    .primary()
                    .icon(Icon::new(IconName::LogIn))
                    .label(language::text(cx, "music.spotify.connect"))
                    .disabled(self.spotify_login)
                    .on_click(cx.listener(|this, _, _, cx| this.start_spotify_login(cx))),
            )
            .when(self.spotify_login, |d| {
                d.child(
                    h_flex()
                        .gap_2()
                        .text_xs()
                        .text_color(ui::muted())
                        .child(Spinner::new().xsmall().color(ui::accent()))
                        .child(language::text(cx, "music.spotify.waiting")),
                )
            })
            .when(self.spotify_login && self.login_url.is_some(), |d| {
                d.child(
                    ActionButton::new("music-spotify-reopen")
                        .ghost()
                        .small()
                        .icon(Icon::new(IconName::ArrowUpRight))
                        .label(language::text(cx, "music.spotify.reopen"))
                        .on_click(cx.listener(|this, _, _, cx| this.reopen_spotify_login(cx))),
                )
            })
            .when_some(self.note.clone(), |d, (text, ok)| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(if ok { ui::success() } else { ui::danger() })
                        .child(text),
                )
            })
    }

    /// Attribution for Spotify content shown in the panel: the Spotify logo
    /// beside the text, clickable to open the current track on Spotify.
    fn render_spotify_attribution(&self, cx: &mut Context<Self>) -> Div {
        let label = language::text(cx, "music.spotify.attribution");
        let clickable = self
            .state
            .as_ref()
            .is_some_and(|state| !state.link.is_empty());
        let row = h_flex()
            .id("music-spotify-attribution")
            .role(Role::Button)
            .aria_label(label.clone())
            .gap_1()
            .items_center()
            .rounded_md()
            .px_1()
            .py(px(2.))
            .text_xs()
            .text_color(ui::faint())
            .when(clickable, |d| {
                d.cursor_pointer()
                    .hover(|d| d.bg(ui::surface_hover()))
                    .on_click(cx.listener(|this, _, _, cx| this.open_spotify_link(cx)))
            })
            .when_some(super::spotify::logo_path(), |d, path| {
                d.child(img(path).size(px(13.)).flex_none())
            })
            .child(label);
        h_flex().w_full().justify_center().child(row)
    }

    /// YouTube Music setup. Primary flow: open music.youtube.com, sign in,
    /// then Connect reads the browser's YouTube session (one click, like
    /// Spotify). Manual request headers stay as a fallback.
    fn render_youtube_setup(&self, cx: &mut Context<Self>) -> Div {
        let step = |text: String| div().w_full().text_xs().text_color(ui::muted()).child(text);
        let note = self.note.clone();
        if !self.youtube_manual {
            return v_flex()
                .w_full()
                .gap_2()
                .child(step(language::text(cx, "music.youtube.setup.step1")))
                .child(step(language::text(cx, "music.youtube.setup.step2")))
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .flex_wrap()
                        .child(
                            ActionButton::new("music-youtube-connect")
                                .small()
                                .primary()
                                .icon(Icon::new(IconName::LogIn))
                                .label(language::text(cx, "music.youtube.setup.connect"))
                                .disabled(self.youtube_busy)
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.connect_youtube_browser(cx)),
                                ),
                        )
                        .child(
                            ActionButton::new("music-youtube-open")
                                .ghost()
                                .small()
                                .icon(Icon::new(IconName::ArrowUpRight))
                                .label(language::text(cx, "music.youtube.setup.open"))
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.open_youtube_music(cx)),
                                ),
                        )
                        .when(self.youtube_connected, |d| {
                            d.child(
                                ActionButton::new("music-youtube-cancel")
                                    .ghost()
                                    .small()
                                    .label(language::text(cx, "music.youtube.setup.cancel"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.cancel_youtube_setup(window, cx)
                                    })),
                            )
                        }),
                )
                .when(self.youtube_busy, |d| {
                    d.child(
                        h_flex()
                            .gap_2()
                            .text_xs()
                            .text_color(ui::muted())
                            .child(Spinner::new().xsmall().color(ui::accent()))
                            .child(language::text(cx, "music.youtube.setup.busy")),
                    )
                })
                .when_some(note, |d, (text, ok)| {
                    d.child(
                        div()
                            .w_full()
                            .text_xs()
                            .text_color(if ok { ui::success() } else { ui::danger() })
                            .child(text),
                    )
                })
                .child(
                    ActionButton::new("music-youtube-manual-open")
                        .ghost()
                        .xsmall()
                        .label(language::text(cx, "music.youtube.setup.manual"))
                        .on_click(cx.listener(|this, _, _, cx| this.show_youtube_manual(cx))),
                );
        }
        v_flex()
            .w_full()
            .gap_2()
            .child(step(language::text(cx, "music.youtube.setup.manual.step1")))
            .child(step(language::text(cx, "music.youtube.setup.manual.step2")))
            .child(step(language::text(cx, "music.youtube.setup.manual.step3")))
            .child(
                ui::field().h_auto().py_1p5().items_start().child(
                    Textarea::new(&self.youtube_headers_input)
                        .appearance(false)
                        .h(px(92.)),
                ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        ActionButton::new("music-youtube-manual-connect")
                            .small()
                            .primary()
                            .icon(Icon::new(IconName::LogIn))
                            .label(language::text(cx, "music.youtube.setup.manual.connect"))
                            .disabled(self.youtube_busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save_youtube_headers(window, cx)
                            })),
                    )
                    .child(
                        ActionButton::new("music-youtube-open")
                            .ghost()
                            .small()
                            .icon(Icon::new(IconName::ArrowUpRight))
                            .label(language::text(cx, "music.youtube.setup.open"))
                            .on_click(cx.listener(|this, _, _, cx| this.open_youtube_music(cx))),
                    )
                    .child(
                        ActionButton::new("music-youtube-manual-back")
                            .ghost()
                            .small()
                            .label(language::text(cx, "music.youtube.setup.manual.back"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_youtube_manual(window, cx)
                            })),
                    ),
            )
            .when(self.youtube_busy, |d| {
                d.child(
                    h_flex()
                        .gap_2()
                        .text_xs()
                        .text_color(ui::muted())
                        .child(Spinner::new().xsmall().color(ui::accent()))
                        .child(language::text(cx, "music.youtube.setup.busy")),
                )
            })
            .when_some(note, |d, (text, ok)| {
                d.child(
                    div()
                        .w_full()
                        .text_xs()
                        .text_color(if ok { ui::success() } else { ui::danger() })
                        .child(text),
                )
            })
    }

    /// Attribution for YouTube Music content: links to the current track.
    fn render_youtube_attribution(&self, cx: &mut Context<Self>) -> Div {
        let label = language::text(cx, "music.youtube.attribution");
        let clickable = self
            .state
            .as_ref()
            .is_some_and(|state| !state.link.is_empty());
        let row = h_flex()
            .id("music-youtube-attribution")
            .role(Role::Button)
            .aria_label(label.clone())
            .gap_1()
            .items_center()
            .rounded_md()
            .px_1()
            .py(px(2.))
            .text_xs()
            .text_color(ui::faint())
            .when(clickable, |d| {
                d.cursor_pointer()
                    .hover(|d| d.bg(ui::surface_hover()))
                    .on_click(cx.listener(|this, _, _, cx| this.open_youtube_link(cx)))
            })
            .child(Icon::new(IconName::Music).small())
            .child(label);
        v_flex()
            .w_full()
            .items_center()
            .gap_1()
            .child(h_flex().w_full().justify_center().child(row))
            .child(
                ActionButton::new("music-youtube-change-session")
                    .ghost()
                    .xsmall()
                    .label(language::text(cx, "music.youtube.setup.change"))
                    .on_click(cx.listener(|this, _, _, cx| this.open_youtube_setup(cx))),
            )
    }

    /// The YouTube Music playlists (library or search results); clicking one
    /// loads its songs and starts playback.
    fn render_youtube_playlists(&self, cx: &mut Context<Self>) -> Div {
        let list =
            v_flex()
                .id("youtube-playlists")
                .w_full()
                .pr_1()
                .max_h(px(220.))
                .overflow_y_scroll()
                .track_scroll(&self.playlist_scroll)
                .gap_0p5()
                .children(self.youtube_playlists.iter().take(100).enumerate().map(
                    |(i, playlist)| {
                        let id = playlist.id.clone();
                        let name = playlist.title.clone();
                        let mut meta = Vec::new();
                        if !playlist.author.is_empty() {
                            meta.push(playlist.author.clone());
                        }
                        if !playlist.count.is_empty() {
                            meta.push(playlist.count.clone());
                        }
                        let meta = meta.join(" · ");
                        h_flex()
                            .id(("youtube-playlist", i))
                            .role(Role::Button)
                            .aria_label(playlist.title.clone())
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .items_center()
                            .px_2()
                            .py_1p5()
                            .rounded_md()
                            .cursor_pointer()
                            .hover(|d| d.bg(ui::surface_hover()))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.play_youtube_playlist(id.clone(), name.clone(), cx);
                            }))
                            .child(Icon::new(IconName::Music).small().text_color(ui::faint()))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(ui::fg())
                                            .truncate()
                                            .child(playlist.title.clone()),
                                    )
                                    .when(!meta.is_empty(), |d| {
                                        d.child(
                                            div()
                                                .text_xs()
                                                .text_color(ui::muted())
                                                .truncate()
                                                .child(meta.clone()),
                                        )
                                    }),
                            )
                    },
                ));
        v_flex()
            .w_full()
            .gap_0p5()
            .child(
                div()
                    .px_1()
                    .pb_1()
                    .text_xs()
                    .text_color(ui::faint())
                    .child(language::text(cx, "music.youtube.playlists.title")),
            )
            .child(
                div()
                    .relative()
                    .child(list)
                    .vertical_scrollbar(&self.playlist_scroll),
            )
    }

    /// The songs of the YouTube Music playlist being played.
    fn render_youtube_playlist(&self, cx: &mut Context<Self>) -> Div {
        let header = h_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .items_center()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ui::fg())
                            .truncate()
                            .child(format!(
                                "{} ({})",
                                language::text(cx, "music.spotify.playlist.title"),
                                self.youtube_tracks.len()
                            )),
                    )
                    .when(!self.youtube_playlist_name.is_empty(), |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(ui::muted())
                                .truncate()
                                .child(self.youtube_playlist_name.clone()),
                        )
                    }),
            )
            .child(
                ActionButton::new("music-youtube-library")
                    .ghost()
                    .xsmall()
                    .label(language::text(cx, "music.youtube.playlists.button"))
                    .on_click(cx.listener(|this, _, _, cx| this.load_youtube_library(cx))),
            )
            .child(
                ActionButton::new("music-playlist-toggle")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(if self.playlist_open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    }))
                    .label(language::text(
                        cx,
                        if self.playlist_open {
                            "music.spotify.playlist.hide"
                        } else {
                            "music.spotify.playlist.show"
                        },
                    ))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_playlist(cx))),
            );
        v_flex()
            .w_full()
            .gap_1()
            .child(header)
            .when(self.playlist_open, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(ui::faint())
                        .child(language::text(cx, "music.spotify.playlist.hint")),
                )
                .child(
                    div()
                        .relative()
                        .child(
                            v_flex()
                                .id("youtube-playlist-tracks")
                                .w_full()
                                .pr_1()
                                .max_h(px(220.))
                                .overflow_y_scroll()
                                .track_scroll(&self.playlist_scroll)
                                .gap_0p5()
                                .children(self.youtube_tracks.iter().take(100).enumerate().map(
                                    |(index, track)| {
                                        let details = track.details();
                                        v_flex()
                                            .id(("youtube-track", index))
                                            .role(Role::Button)
                                            .aria_label(track.title.clone())
                                            .w_full()
                                            .min_w_0()
                                            .px_1()
                                            .py_1()
                                            .rounded_md()
                                            .cursor_pointer()
                                            .hover(|d| d.bg(ui::surface_hover()))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.play_youtube_track(index, cx);
                                            }))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(ui::fg())
                                                    .truncate()
                                                    .child(track.title.clone()),
                                            )
                                            .when(!details.is_empty(), |d| {
                                                d.child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(ui::muted())
                                                        .truncate()
                                                        .child(details),
                                                )
                                            })
                                    },
                                )),
                        )
                        .vertical_scrollbar(&self.playlist_scroll),
                )
            })
    }

    /// The equalizer, in a sunken well: bars moving with the music while it
    /// plays (at the slow live rate, still with reduced motion), resting low
    /// when paused.
    fn render_equalizer(&self, playing: bool, cx: &App) -> Div {
        let moving = playing && !cx.reduce_motion();
        let t = ui::live_clock();
        div()
            .px_3()
            .py_2p5()
            .rounded(rems(ui::ISLAND_ROW / 16.))
            .bg(ui::well())
            .child(
                h_flex()
                    .h(px(EQ_H))
                    .items_center()
                    .gap(px(3.))
                    .children((0..EQ_BARS).map(move |i| {
                        let level = if moving {
                            bar_level(i, t)
                        } else if playing {
                            bar_level(i, 0.)
                        } else {
                            0.08
                        };
                        // Centered bars, mirrored up and down like a waveform.
                        div()
                            .flex_1()
                            .h(px(3. + level * (EQ_H - 3.)))
                            .rounded_full()
                            .bg(if playing {
                                ui::petal().opacity(0.4 + 0.6 * level)
                            } else {
                                ui::faint().opacity(0.5)
                            })
                    }))
                    .when(moving, |d| {
                        d.child(
                            canvas(
                                |_, window, cx| ui::request_slow_frame(window, cx),
                                |_, _, _, _| {},
                            )
                            .size_0(),
                        )
                    }),
            )
    }

    fn render_now(&self, cx: &mut Context<Self>) -> Div {
        let Some(state) = &self.state else {
            return v_flex()
                .py_2()
                .gap_2()
                .items_center()
                .child(self.render_equalizer(false, cx).w_full())
                .child(
                    ActionButton::new("music-start")
                        .small()
                        .primary()
                        .icon(Icon::new(IconName::Play))
                        .label(language::text(cx, "music.start"))
                        .disabled(self.job.is_some())
                        .on_click(cx.listener(|this, _, _, cx| this.start(cx))),
                );
        };
        let playing = state.playing;
        let volume = self.volume.read(cx).value().start();
        v_flex()
            .gap_3()
            .child(self.render_equalizer(playing, cx))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        // The main control: a round petal button.
                        div()
                            .id("music-toggle")
                            .role(Role::Button)
                            .aria_label(if playing {
                                language::text(cx, "music.pause_tip")
                            } else {
                                language::text(cx, "music.play_tip")
                            })
                            .size(rems(32. / 16.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .cursor_pointer()
                            .bg(ui::petal())
                            .text_color(ui::popover_bg())
                            .hover(|d| d.bg(ui::petal_active()))
                            .tooltip(move |window, cx| {
                                Tooltip::new(if playing {
                                    language::text(cx, "music.pause_tip")
                                } else {
                                    language::text(cx, "music.play_tip")
                                })
                                .build(window, cx)
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.toggle(cx)))
                            .child(
                                Icon::new(if playing {
                                    IconName::Pause
                                } else {
                                    IconName::Play
                                })
                                .small(),
                            )
                            .test_support(),
                    )
                    .child(
                        ActionButton::new("music-next")
                            .ghost()
                            .small()
                            .icon(Icon::new(IconName::SkipForward))
                            .tooltip(language::text(cx, "music.next_tip"))
                            .on_click(cx.listener(|this, _, _, cx| this.next(cx))),
                    )
                    .child(div().w(px(1.)).h(rems(1.)).mx_1().bg(ui::border()))
                    .child(Icon::new(IconName::Volume2).small().text_color(ui::faint()))
                    .child(
                        div().flex_1().child(
                            Slider::new(&self.volume)
                                .horizontal()
                                .accessibility_label(language::text(cx, "music.volume_label")),
                        ),
                    )
                    .child(
                        div()
                            .w(rems(30. / 16.))
                            .text_right()
                            .text_size(ui::code_rems(12.))
                            .font_family(ui::mono())
                            .text_color(ui::faint())
                            .child(format!("{volume:.0}%")),
                    ),
            )
    }

    fn render_mood(&self, cx: &mut Context<Self>) -> Div {
        v_flex()
            .gap_1p5()
            .child(
                ui::field()
                    .child(
                        Icon::new(match self.provider {
                            Provider::Gentle => IconName::Sparkles,
                            Provider::Spotify | Provider::Youtube => IconName::Search,
                        })
                        .small()
                        .text_color(ui::faint()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.mood).appearance(false).small()),
                    )
                    .child(
                        ui::key_button("music-mood-send", "↵")
                            .aria_label(language::text(cx, "session.composer.send"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.submit_mood(window, cx)),
                            )
                            .test_support(),
                    ),
            )
            .child(match (&self.job, &self.note) {
                (Some(job), _) => h_flex()
                    .gap_2()
                    .text_xs()
                    .text_color(ui::muted())
                    .child(Spinner::new().xsmall().color(ui::accent()))
                    .child(match job {
                        Job::Starting => language::text(cx, "music.job.starting"),
                        Job::Composing(mood) => format!(
                            "{} “{mood}”…",
                            language::text(cx, "music.job.composing.prefix")
                        ),
                        Job::Searching(mood) => format!(
                            "{} “{mood}”…",
                            language::text(
                                cx,
                                if self.provider == Provider::Youtube {
                                    "music.youtube.job.searching.prefix"
                                } else {
                                    "music.spotify.job.searching.prefix"
                                }
                            )
                        ),
                        Job::OpeningPlaylist(name) => format!(
                            "{} “{name}”…",
                            language::text(cx, "music.spotify.job.opening.prefix")
                        ),
                        Job::YoutubeLibrary => language::text(cx, "music.youtube.job.playlists"),
                    }),
                (None, Some((text, ok))) => div()
                    .text_xs()
                    .text_color(if *ok { ui::success() } else { ui::danger() })
                    .child(text.clone()),
                (None, None) => div()
                    .text_xs()
                    .text_color(ui::faint())
                    .child(language::text(
                        cx,
                        match self.provider {
                            Provider::Gentle => "music.mood.hint",
                            Provider::Spotify => "music.spotify.mood.hint",
                            Provider::Youtube => "music.youtube.mood.hint",
                        },
                    )),
            })
            .when(
                self.provider == Provider::Spotify && !self.spotify_playlists.is_empty(),
                |d| d.child(self.render_spotify_playlists(cx)),
            )
            .when(
                self.provider == Provider::Spotify
                    && self.spotify_playlists.is_empty()
                    && !self.spotify_tracks.is_empty(),
                |d| d.child(self.render_spotify_playlist(cx)),
            )
            .when(
                self.provider == Provider::Youtube && !self.youtube_playlists.is_empty(),
                |d| d.child(self.render_youtube_playlists(cx)),
            )
            .when(
                self.provider == Provider::Youtube
                    && self.youtube_playlists.is_empty()
                    && !self.youtube_tracks.is_empty(),
                |d| d.child(self.render_youtube_playlist(cx)),
            )
    }

    /// The ordered songs of the playlist being played: header with a
    /// show/hide toggle, a hint, and the reorderable rows.
    fn render_spotify_playlist(&self, cx: &mut Context<Self>) -> Div {
        let header = h_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .items_center()
            .child(
                v_flex().flex_1().min_w_0().child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(ui::fg())
                        .truncate()
                        .child(format!(
                            "{} ({})",
                            language::text(cx, "music.spotify.playlist.title"),
                            self.spotify_tracks.len()
                        )),
                ),
            )
            .child(
                ActionButton::new("music-playlist-toggle")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(if self.playlist_open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    }))
                    .label(language::text(
                        cx,
                        if self.playlist_open {
                            "music.spotify.playlist.hide"
                        } else {
                            "music.spotify.playlist.show"
                        },
                    ))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_playlist(cx))),
            );
        v_flex()
            .w_full()
            .gap_1()
            .child(header)
            .when(self.playlist_open, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(ui::faint())
                        .child(language::text(cx, "music.spotify.playlist.hint")),
                )
                .child(
                    div()
                        .relative()
                        .child(
                            v_flex()
                                .id("spotify-playlist-tracks")
                                .w_full()
                                .pr_1()
                                .max_h(px(220.))
                                .overflow_y_scroll()
                                .track_scroll(&self.playlist_scroll)
                                .gap_0p5()
                                .children(self.spotify_tracks.iter().take(100).enumerate().map(
                                    |(index, track)| {
                                        let up = index > 0;
                                        let down = index + 1 < self.spotify_tracks.len();
                                        h_flex()
                                            .w_full()
                                            .min_w_0()
                                            .gap_1()
                                            .items_center()
                                            .child(
                                                div()
                                                    .id(("spotify-track", index))
                                                    .role(Role::Button)
                                                    .aria_label(track.name.clone())
                                                    .flex_1()
                                                    .min_w_0()
                                                    .px_1()
                                                    .py_1()
                                                    .rounded_md()
                                                    .cursor_pointer()
                                                    .hover(|d| d.bg(ui::surface_hover()))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.play_spotify_track(index, cx);
                                                    }))
                                                    .child(
                                                        v_flex()
                                                            .min_w_0()
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(ui::fg())
                                                                    .truncate()
                                                                    .child(track.name.clone()),
                                                            )
                                                            .when(!track.artists.is_empty(), |d| {
                                                                d.child(
                                                                    div()
                                                                        .text_xs()
                                                                        .text_color(ui::muted())
                                                                        .truncate()
                                                                        .child(
                                                                            track.artists.clone(),
                                                                        ),
                                                                )
                                                            }),
                                                    ),
                                            )
                                            .child(playlist_move_button(
                                                "spotify-track-up",
                                                index,
                                                up,
                                                IconName::ArrowUp,
                                                cx,
                                                -1,
                                            ))
                                            .child(playlist_move_button(
                                                "spotify-track-down",
                                                index,
                                                down,
                                                IconName::ArrowDown,
                                                cx,
                                                1,
                                            ))
                                    },
                                )),
                        )
                        .vertical_scrollbar(&self.playlist_scroll),
                )
            })
    }

    /// The Spotify playlist results under the search field; clicking one
    /// plays it.
    fn render_spotify_playlists(&self, cx: &mut Context<Self>) -> Div {
        v_flex().w_full().gap_0p5().children(
            self.spotify_playlists
                .iter()
                .take(super::spotify::SEARCH_LIMIT as usize)
                .enumerate()
                .map(|(i, playlist)| {
                    let uri = playlist.uri.clone();
                    let name = playlist.name.clone();
                    h_flex()
                        .id(("spotify-playlist", i))
                        .role(Role::Button)
                        .aria_label(playlist.name.clone())
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .px_2()
                        .py_1p5()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(|d| d.bg(ui::surface_hover()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.play_spotify_playlist(uri.clone(), name.clone(), cx);
                        }))
                        .child(Icon::new(IconName::Music).small().text_color(ui::faint()))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(ui::fg())
                                        .truncate()
                                        .child(playlist.name.clone()),
                                )
                                .when(!playlist.owner.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .text_xs()
                                            .text_color(ui::muted())
                                            .truncate()
                                            .child(playlist.owner.clone()),
                                    )
                                }),
                        )
                }),
        )
    }
}

impl Render for Music {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let spotify = self.provider == Provider::Spotify;
        let youtube = self.provider == Provider::Youtube;
        let needs_client = spotify && !self.spotify_client_configured;
        let needs_connect = spotify && self.spotify_client_configured && !self.spotify_connected;
        let youtube_needs_setup = youtube && (!self.youtube_connected || self.youtube_setup_open);
        let playing = !needs_client && !needs_connect && !youtube_needs_setup;
        v_flex()
            .w_full()
            .p_3()
            .gap_3()
            .child(self.render_provider(cx))
            .child(self.render_header(cx))
            .when(needs_client, |d| {
                d.child(self.render_spotify_client_setup(cx))
            })
            .when(needs_connect, |d| d.child(self.render_spotify_connect(cx)))
            .when(youtube_needs_setup, |d| {
                d.child(self.render_youtube_setup(cx))
            })
            .when(playing, |d| {
                d.child(self.render_now(cx)).child(self.render_mood(cx))
            })
            .when(spotify && !needs_client, |d| {
                d.child(self.render_spotify_attribution(cx))
            })
            .when(youtube && !youtube_needs_setup, |d| {
                d.child(self.render_youtube_attribution(cx))
            })
    }
}

fn playlist_move_button(
    prefix: &'static str,
    index: usize,
    enabled: bool,
    icon: IconName,
    cx: &mut Context<Music>,
    delta: isize,
) -> impl IntoElement {
    div()
        .id((prefix, index))
        .role(Role::Button)
        .aria_label(language::text(
            cx,
            if delta < 0 {
                "music.spotify.playlist.move_up"
            } else {
                "music.spotify.playlist.move_down"
            },
        ))
        .size(px(20.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .when(enabled, |d| {
            d.cursor_pointer().hover(|d| d.bg(ui::surface_hover()))
        })
        .text_color(ui::muted())
        .opacity(if enabled { 1. } else { 0.25 })
        .on_click(cx.listener(move |this, _, _, cx| {
            this.move_spotify_track(index, delta, cx);
        }))
        .child(Icon::new(icon).xsmall())
}

/// The title bar's ♪ button, once gentle-stream is installed. It wears a
/// small equalizer while the music plays.
pub fn title_button(music: &Entity<Music>, cx: &App) -> Option<AnyElement> {
    let model = music.read(cx);
    if !model.available() {
        return None;
    }
    let trigger = MusicTrigger {
        playing: model.playing(),
        open: model.is_open(),
    };
    let content = music.clone();
    let watch = music.clone();
    Some(
        div()
            // Clicks here are not title-bar drags.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                Popover::new("music")
                    .anchor(Anchor::TopRight)
                    .trigger(trigger)
                    .open(model.is_open())
                    .on_open_change(move |open, window, cx| {
                        watch.update(cx, |music, cx| music.set_open(*open, window, cx));
                    })
                    .w(rems(340. / 16.))
                    // The island, as the composer's menus and chip cards.
                    .appearance(false)
                    .content(move |_, _, cx| {
                        ui::island(cx).w_full().child(ui::popover_in(
                            ElementId::Name("music-in".into()),
                            div().child(content.clone()),
                        ))
                    }),
            )
            .into_any_element(),
    )
}

#[derive(IntoElement)]
struct MusicTrigger {
    playing: bool,
    open: bool,
}

impl Selectable for MusicTrigger {
    fn selected(mut self, selected: bool) -> Self {
        self.open = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.open
    }
}

impl RenderOnce for MusicTrigger {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        const BARS: [f32; 3] = [6., 11., 8.];
        div()
            .id("music-button")
            .role(Role::Button)
            .aria_label(language::text(cx, "music.title"))
            .aria_expanded(self.open)
            // The popover opens on mouse down; listening for the click lets
            // a screen reader press it.
            .on_click(|_, _, _| {})
            .size(rems(28. / 16.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .cursor_pointer()
            .hover(|s| s.bg(ui::surface_hover()))
            .when(self.open, |d| d.bg(ui::surface_hover()))
            .when(!self.open, |d| {
                d.tooltip(|window, cx| {
                    Tooltip::new(language::text(cx, "music.title")).build(window, cx)
                })
            })
            .child(if self.playing {
                h_flex()
                    .gap(px(2.))
                    .items_end()
                    .h(px(12.))
                    .children(
                        BARS.map(|h| div().w(px(2.5)).h(px(h)).rounded_full().bg(ui::petal())),
                    )
                    .into_any_element()
            } else {
                Icon::new(IconName::Music)
                    .small()
                    .text_color(ui::fg())
                    .into_any_element()
            })
            .test_support()
    }
}
