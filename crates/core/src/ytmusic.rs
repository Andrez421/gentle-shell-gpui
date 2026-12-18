//! YouTube Music support for the Music panel: the pure shapes exchanged
//! with the local helper and used by the UI.
//!
//! Account access and playback run through a local Python helper
//! (`ytmusicapi`, `yt-dlp`) and mpv; nothing here talks to the network.

use serde::{Deserialize, Serialize};

/// A YouTube Music playlist from the account library or a search.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Playlist {
    /// Playlist id (`PL…` or the `VL…` browse id from a search).
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub author: String,
    /// Human readable count ("12", "1.2K", …), empty when unknown.
    #[serde(default)]
    pub count: String,
}

/// One song of a playlist.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Track {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artists: String,
    #[serde(default)]
    pub duration: String,
}

/// A playlist opened from the account library.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistDetail {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub tracks: Vec<Track>,
}

impl Track {
    /// The public YouTube Music page of this track.
    pub fn link(&self) -> String {
        if self.id.is_empty() {
            String::new()
        } else {
            format!("https://music.youtube.com/watch?v={}", self.id)
        }
    }

    /// Artist and duration for the secondary line, each part omitted when
    /// empty.
    pub fn details(&self) -> String {
        let mut parts = Vec::new();
        if !self.artists.is_empty() {
            parts.push(self.artists.as_str());
        }
        if !self.duration.is_empty() {
            parts.push(self.duration.as_str());
        }
        parts.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_playlists_and_tracks_from_the_helper_shape() {
        let playlists: Vec<Playlist> = serde_json::from_str(
            r#"[{"id":"PL1","title":"Favoritas","author":"Tú","count":"12"},
                {"id":"VL2","title":"Lofi"}]"#,
        )
        .unwrap();
        assert_eq!(playlists.len(), 2);
        assert_eq!(playlists[0].title, "Favoritas");
        assert_eq!(playlists[0].count, "12");
        assert_eq!(playlists[1].author, "");

        let detail: PlaylistDetail = serde_json::from_str(
            r#"{"title":"Favoritas","tracks":[{"id":"v1","title":"Song","artists":"A, B","duration":"3:20"}]}"#,
        )
        .unwrap();
        assert_eq!(detail.title, "Favoritas");
        assert_eq!(detail.tracks[0].details(), "A, B · 3:20");
        assert_eq!(
            detail.tracks[0].link(),
            "https://music.youtube.com/watch?v=v1"
        );
    }

    #[test]
    fn empty_fields_are_omitted_from_details_and_links() {
        let track = Track::default();
        assert_eq!(track.details(), "");
        assert_eq!(track.link(), "");
        let only_artist = Track {
            artists: "Solo".into(),
            ..Track::default()
        };
        assert_eq!(only_artist.details(), "Solo");
        let only_duration = Track {
            duration: "1:02".into(),
            ..Track::default()
        };
        assert_eq!(only_duration.details(), "1:02");
    }
}
