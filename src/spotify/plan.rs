use strsim::jaro_winkler;

use crate::intent::Intent;
use crate::spotify::web::{ArtistItem, Named, PlaylistItem, SearchResults, SearchType, TrackItem};

const PLAYLIST_SIMILARITY: f64 = 0.85;

#[derive(Debug, PartialEq)]
pub enum PlayTarget {
    Track { uri: String },
    Context { uri: String },
}

#[derive(Debug, PartialEq)]
pub struct PlayChoice {
    pub target: PlayTarget,
    pub label: String,
}

/// The search query and result types an intent needs.
pub fn search_request(intent: &Intent) -> (String, Vec<SearchType>) {
    match intent {
        Intent::Play {
            query,
            artist: Some(artist),
        } => (
            format!("track:{query} artist:{artist}"),
            vec![SearchType::Track],
        ),
        Intent::Play {
            query,
            artist: None,
        } => (query.clone(), vec![SearchType::Track, SearchType::Artist]),
        Intent::PlayAlbum { name } => (name.clone(), vec![SearchType::Album]),
        Intent::PlayArtist { name } => (name.clone(), vec![SearchType::Artist]),
        Intent::PlayPlaylist { name, .. } => (name.clone(), vec![SearchType::Playlist]),
        _ => (String::new(), Vec::new()),
    }
}

/// Lowercase, keep only `[a-z0-9 ]`, collapse whitespace.
fn normalize(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn by_artist(name: &str, artists: &[Named]) -> String {
    match artists.first() {
        Some(a) => format!("{name} by {}", a.name),
        None => name.to_string(),
    }
}

fn track_choice(t: &TrackItem) -> PlayChoice {
    PlayChoice {
        target: PlayTarget::Track { uri: t.uri.clone() },
        label: by_artist(&t.name, &t.artists),
    }
}

fn artist_choice(a: &ArtistItem) -> PlayChoice {
    PlayChoice {
        target: PlayTarget::Context { uri: a.uri.clone() },
        label: a.name.clone(),
    }
}

/// An exact normalized match wins outright; otherwise the closest name at or above
/// the similarity threshold, so "gym" picks "Gym" over "Gym Bangers".
fn find_mine<'a>(name: &str, mine: &'a [PlaylistItem]) -> Option<&'a PlaylistItem> {
    let wanted = normalize(name);
    if let Some(p) = mine.iter().find(|p| normalize(&p.name) == wanted) {
        return Some(p);
    }
    mine.iter()
        .map(|p| (jaro_winkler(&normalize(&p.name), &wanted), p))
        .filter(|(score, _)| *score >= PLAYLIST_SIMILARITY)
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, p)| p)
}

/// What to play for an intent, and how to say it. `None` when nothing matched.
pub fn choose(
    intent: &Intent,
    results: &SearchResults,
    mine: &[PlaylistItem],
) -> Option<PlayChoice> {
    match intent {
        Intent::Play {
            artist: Some(_), ..
        } => results.tracks.first().map(track_choice),
        Intent::Play {
            query,
            artist: None,
        } => {
            let exact_artist = results
                .artists
                .first()
                .filter(|a| normalize(&a.name) == normalize(query));
            match (exact_artist, results.tracks.first()) {
                (Some(a), _) => Some(artist_choice(a)),
                (None, Some(t)) => Some(track_choice(t)),
                (None, None) => results.artists.first().map(artist_choice),
            }
        }
        Intent::PlayAlbum { .. } => results.albums.first().map(|a| PlayChoice {
            target: PlayTarget::Context { uri: a.uri.clone() },
            label: by_artist(&a.name, &a.artists),
        }),
        Intent::PlayArtist { .. } => results.artists.first().map(artist_choice),
        Intent::PlayPlaylist { name, .. } => {
            if let Some(p) = find_mine(name, mine) {
                return Some(PlayChoice {
                    target: PlayTarget::Context { uri: p.uri.clone() },
                    label: format!("your {} playlist", p.name),
                });
            }
            results.playlists.first().map(|p| PlayChoice {
                target: PlayTarget::Context { uri: p.uri.clone() },
                label: format!("the {} playlist", p.name),
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(name: &str, artist: &str, uri: &str) -> TrackItem {
        TrackItem {
            name: name.into(),
            uri: uri.into(),
            artists: vec![Named {
                name: artist.into(),
            }],
        }
    }

    fn playlist(name: &str, uri: &str) -> PlaylistItem {
        PlaylistItem {
            name: name.into(),
            uri: uri.into(),
        }
    }

    #[test]
    fn query_shapes() {
        assert_eq!(
            search_request(&Intent::Play {
                query: "blinding lights".into(),
                artist: Some("the weeknd".into())
            }),
            (
                "track:blinding lights artist:the weeknd".into(),
                vec![SearchType::Track]
            )
        );
        assert_eq!(
            search_request(&Intent::PlayPlaylist {
                name: "gym".into(),
                mine: true
            })
            .1,
            vec![SearchType::Playlist]
        );
        assert_eq!(
            search_request(&Intent::Play {
                query: "drake".into(),
                artist: None
            }),
            ("drake".into(), vec![SearchType::Track, SearchType::Artist])
        );
        assert_eq!(
            search_request(&Intent::PlayAlbum {
                name: "after hours".into()
            })
            .1,
            vec![SearchType::Album]
        );
        assert_eq!(
            search_request(&Intent::PlayArtist {
                name: "drake".into()
            })
            .1,
            vec![SearchType::Artist]
        );
    }

    #[test]
    fn track_label() {
        let results = SearchResults {
            tracks: vec![track("Blinding Lights", "The Weeknd", "spotify:track:t1")],
            ..Default::default()
        };
        let intent = Intent::Play {
            query: "blinding lights".into(),
            artist: Some("the weeknd".into()),
        };
        assert_eq!(
            choose(&intent, &results, &[]),
            Some(PlayChoice {
                target: PlayTarget::Track {
                    uri: "spotify:track:t1".into()
                },
                label: "Blinding Lights by The Weeknd".into(),
            })
        );
    }

    #[test]
    fn artist_wins_on_exact_name() {
        let results = SearchResults {
            tracks: vec![track("Drake Interlude", "Someone", "spotify:track:t1")],
            artists: vec![ArtistItem {
                name: "Drake".into(),
                uri: "spotify:artist:d".into(),
            }],
            ..Default::default()
        };
        let intent = Intent::Play {
            query: "drake".into(),
            artist: None,
        };
        assert_eq!(
            choose(&intent, &results, &[]),
            Some(PlayChoice {
                target: PlayTarget::Context {
                    uri: "spotify:artist:d".into()
                },
                label: "Drake".into(),
            })
        );
    }

    #[test]
    fn my_playlist_first() {
        let mine = [
            playlist("Gym Bangers", "spotify:playlist:a"),
            playlist("Gym", "spotify:playlist:b"),
        ];
        let intent = Intent::PlayPlaylist {
            name: "gym".into(),
            mine: true,
        };
        assert_eq!(
            choose(&intent, &SearchResults::default(), &mine),
            Some(PlayChoice {
                target: PlayTarget::Context {
                    uri: "spotify:playlist:b".into()
                },
                label: "your Gym playlist".into(),
            })
        );
    }

    #[test]
    fn public_playlist_label() {
        let results = SearchResults {
            playlists: vec![playlist("Chill Vibes", "spotify:playlist:c")],
            ..Default::default()
        };
        let intent = Intent::PlayPlaylist {
            name: "chill vibes".into(),
            mine: false,
        };
        assert_eq!(
            choose(&intent, &results, &[]),
            Some(PlayChoice {
                target: PlayTarget::Context {
                    uri: "spotify:playlist:c".into()
                },
                label: "the Chill Vibes playlist".into(),
            })
        );
    }

    #[test]
    fn nothing_found() {
        let intents = [
            Intent::Play {
                query: "x".into(),
                artist: None,
            },
            Intent::PlayAlbum { name: "x".into() },
            Intent::PlayArtist { name: "x".into() },
            Intent::PlayPlaylist {
                name: "x".into(),
                mine: false,
            },
        ];
        for intent in &intents {
            assert_eq!(choose(intent, &SearchResults::default(), &[]), None);
        }
    }
}
