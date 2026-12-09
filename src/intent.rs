//! Rule-based parser turning a (wake-word-stripped) transcript into an [`Intent`].

#[derive(Debug, Clone, PartialEq)]
pub enum VolumeChange {
    Up,
    Down,
    Set(u8),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Intent {
    OpenApp {
        name: String,
    },
    Play {
        query: String,
        artist: Option<String>,
    },
    PlayAlbum {
        name: String,
    },
    PlayArtist {
        name: String,
    },
    PlayPlaylist {
        name: String,
        mine: bool,
    },
    Pause,
    Resume,
    Next,
    Previous,
    Volume(VolumeChange),
    Shuffle(bool),
    NowPlaying,
    Unknown,
}

/// Politeness and hesitation before the command: "uh, hey, can you please
/// open firefox".
const LEADING_FILLERS: [&[&str]; 7] = [
    &["uh"],
    &["um"],
    &["hey"],
    &["please"],
    &["can", "you"],
    &["could", "you"],
    &["would", "you"],
];
/// Politeness after it, and the redundant "on spotify".
const TRAILING_FILLERS: [&[&str]; 3] = [&["please"], &["for", "me"], &["on", "spotify"]];

/// Lowercase, strip punctuation (keeping apostrophes, curly ones made
/// straight), then drop fillers before the verb and at the end. Fillers
/// inside a title stay: "play hey jude", "play please please me".
fn normalize(text: &str) -> Vec<String> {
    let cleaned: String = text
        .to_lowercase()
        .chars()
        .map(|c| match c {
            '\'' | '\u{2018}' | '\u{2019}' => '\'',
            c if c.is_alphanumeric() => c,
            _ => ' ',
        })
        .collect();
    // '%' is replaced by a space above, so "80%" already reads as "80".
    let all: Vec<&str> = cleaned.split_whitespace().collect();
    let mut words = all.as_slice();
    while let Some(f) = LEADING_FILLERS.iter().find(|f| words.starts_with(f)) {
        words = &words[f.len()..];
    }
    while let Some(f) = TRAILING_FILLERS.iter().find(|f| words.ends_with(f)) {
        words = &words[..words.len() - f.len()];
    }
    words.iter().map(|w| w.to_string()).collect()
}

fn number_word(w: &str) -> Option<u32> {
    const UNITS: [&str; 20] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
    ];
    const TENS: [&str; 8] = [
        "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
    ];
    if let Some(n) = UNITS.iter().position(|u| *u == w) {
        return Some(n as u32);
    }
    TENS.iter()
        .position(|t| *t == w)
        .map(|n| (n as u32 + 2) * 10)
}

/// Parse digits or number words ("55", "fifty five", "one hundred") into a number.
fn parse_number(words: &[String]) -> Option<u32> {
    let w: Vec<&str> = words.iter().map(String::as_str).collect();
    match w.as_slice() {
        [d] if !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()) => {
            // Saturate absurdly long digit strings; the caller clamps anyway.
            Some(d.parse().unwrap_or(u32::MAX))
        }
        ["hundred"] | ["one", "hundred"] => Some(100),
        [one] => number_word(one),
        [tens, unit] => {
            let t = number_word(tens).filter(|t| *t >= 20 && t % 10 == 0)?;
            let u = number_word(unit).filter(|u| (1..=9).contains(u))?;
            Some(t + u)
        }
        _ => None,
    }
}

fn join(words: &[String]) -> String {
    words.join(" ")
}

fn nonempty(name: String, make: impl FnOnce(String) -> Intent) -> Intent {
    if name.is_empty() {
        Intent::Unknown
    } else {
        make(name)
    }
}

fn parse_play(rest: &[String]) -> Intent {
    let strs: Vec<&str> = rest.iter().map(String::as_str).collect();
    match strs.as_slice() {
        [] => Intent::Resume,
        ["the" | "my", "playlist", name @ ..] | ["playlist", name @ ..] => {
            let mine = strs[0] == "my";
            nonempty(join_strs(name), |name| Intent::PlayPlaylist { name, mine })
        }
        ["my", name @ .., "playlist"] => nonempty(join_strs(name), |name| Intent::PlayPlaylist {
            name,
            mine: true,
        }),
        ["the", "album", name @ ..] | ["album", name @ ..] => {
            nonempty(join_strs(name), |name| Intent::PlayAlbum { name })
        }
        ["the", "artist", name @ ..] | ["artist", name @ ..] => {
            nonempty(join_strs(name), |name| Intent::PlayArtist { name })
        }
        ["songs" | "music", "by", name @ ..] => {
            nonempty(join_strs(name), |name| Intent::PlayArtist { name })
        }
        _ => match rest.iter().position(|w| w == "by") {
            Some(i) => {
                let query = join(&rest[..i]);
                let artist = join(&rest[i + 1..]);
                nonempty(query, |query| Intent::Play {
                    query,
                    artist: Some(artist).filter(|a| !a.is_empty()),
                })
            }
            None => Intent::Play {
                query: join(rest),
                artist: None,
            },
        },
    }
}

fn join_strs(words: &[&str]) -> String {
    words.join(" ")
}

fn parse_volume(rest: &[String]) -> Intent {
    // Allow "set volume to 80" / "volume to 80" / "volume 80 percent".
    let rest: Vec<String> = rest
        .iter()
        .filter(|w| *w != "to" && *w != "percent")
        .cloned()
        .collect();
    match rest.as_slice() {
        [w] if w == "up" => Intent::Volume(VolumeChange::Up),
        [w] if w == "down" => Intent::Volume(VolumeChange::Down),
        _ => match parse_number(&rest) {
            Some(n) => Intent::Volume(VolumeChange::Set(n.min(100) as u8)),
            None => Intent::Unknown,
        },
    }
}

/// Parse a transcript (wake word already stripped) into an [`Intent`].
pub fn parse(text: &str) -> Intent {
    let words = normalize(text);
    let strs: Vec<&str> = words.iter().map(String::as_str).collect();
    match strs.as_slice() {
        [] => Intent::Unknown,
        ["open" | "launch" | "start", rest @ ..] => {
            // "open the calculator", but never the whole name.
            let rest = match rest {
                ["the" | "a" | "an", name @ ..] if !name.is_empty() => name,
                _ => rest,
            };
            nonempty(join_strs(rest), |name| Intent::OpenApp { name })
        }
        ["play", ..] => parse_play(&words[1..]),
        ["pause"] | ["stop"] | ["stop", "the" | "this", "music" | "song"] | ["stop", "music"] => {
            Intent::Pause
        }
        ["resume"] | ["continue"] | ["unpause"] => Intent::Resume,
        ["next"]
        | ["skip"]
        | ["skip", "this"]
        | ["next" | "skip", "song" | "track"]
        | ["skip", "this", "song" | "track"] => Intent::Next,
        ["previous"] | ["go", "back"] | ["last" | "previous", "song" | "track"] => Intent::Previous,
        ["louder"]
        | ["turn", "it" | "the" | "volume", "up"]
        | ["turn", "up", "the", "volume" | "music"] => Intent::Volume(VolumeChange::Up),
        ["quieter"]
        | ["turn", "it" | "the" | "volume", "down"]
        | ["turn", "down", "the", "volume" | "music"] => Intent::Volume(VolumeChange::Down),
        ["set", "volume", rest @ ..]
        | ["set", "the", "volume", rest @ ..]
        | ["volume", rest @ ..] => {
            parse_volume(&rest.iter().map(|s| s.to_string()).collect::<Vec<_>>())
        }
        ["shuffle", "on"] | ["turn", "shuffle", "on"] => Intent::Shuffle(true),
        ["shuffle", "off"] | ["turn", "shuffle", "off"] => Intent::Shuffle(false),
        ["what's" | "whats" | "what", "playing"]
        | ["what", "is", "playing"]
        | ["what", "song" | "track", "is", "this" | "playing"]
        | ["what's" | "whats", "this"]
        | ["what", "is", "this"]
        | ["what's", "this", "song" | "track"] => Intent::NowPlaying,
        _ => Intent::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Intent {
        parse(s)
    }
    fn s(x: &str) -> String {
        x.to_string()
    }

    #[test]
    fn open_app() {
        assert_eq!(p("open firefox"), Intent::OpenApp { name: s("firefox") });
        assert_eq!(p("Launch Discord."), Intent::OpenApp { name: s("discord") });
        assert_eq!(
            p("can you start obsidian please"),
            Intent::OpenApp {
                name: s("obsidian")
            }
        );
    }
    #[test]
    fn play_forms() {
        assert_eq!(
            p("play blinding lights"),
            Intent::Play {
                query: s("blinding lights"),
                artist: None
            }
        );
        assert_eq!(
            p("Play Blinding Lights by The Weeknd."),
            Intent::Play {
                query: s("blinding lights"),
                artist: Some(s("the weeknd"))
            }
        );
        assert_eq!(
            p("play the album after hours"),
            Intent::PlayAlbum {
                name: s("after hours")
            }
        );
        assert_eq!(
            p("play album currents"),
            Intent::PlayAlbum {
                name: s("currents")
            }
        );
        assert_eq!(
            p("play songs by tame impala"),
            Intent::PlayArtist {
                name: s("tame impala")
            }
        );
        assert_eq!(
            p("play the artist drake"),
            Intent::PlayArtist { name: s("drake") }
        );
        assert_eq!(
            p("play my gym playlist"),
            Intent::PlayPlaylist {
                name: s("gym"),
                mine: true
            }
        );
        assert_eq!(
            p("play the playlist chill vibes"),
            Intent::PlayPlaylist {
                name: s("chill vibes"),
                mine: false
            }
        );
        assert_eq!(
            p("play playlist chill vibes on spotify"),
            Intent::PlayPlaylist {
                name: s("chill vibes"),
                mine: false
            }
        );
    }
    #[test]
    fn transport() {
        for t in ["pause", "stop", "stop the music"] {
            assert_eq!(p(t), Intent::Pause, "{t}");
        }
        for t in ["resume", "play", "continue", "unpause", "Play."] {
            assert_eq!(p(t), Intent::Resume, "{t}");
        }
        for t in ["next", "skip", "next song", "Skip."] {
            assert_eq!(p(t), Intent::Next, "{t}");
        }
        for t in ["previous", "go back", "last song"] {
            assert_eq!(p(t), Intent::Previous, "{t}");
        }
    }
    #[test]
    fn volume() {
        assert_eq!(p("volume up"), Intent::Volume(VolumeChange::Up));
        assert_eq!(p("louder"), Intent::Volume(VolumeChange::Up));
        assert_eq!(p("quieter"), Intent::Volume(VolumeChange::Down));
        assert_eq!(p("volume 50"), Intent::Volume(VolumeChange::Set(50)));
        assert_eq!(p("Volume fifty."), Intent::Volume(VolumeChange::Set(50)));
        assert_eq!(
            p("set volume to 80%"),
            Intent::Volume(VolumeChange::Set(80))
        );
        assert_eq!(
            p("volume fifty five"),
            Intent::Volume(VolumeChange::Set(55))
        );
        assert_eq!(
            p("volume one hundred"),
            Intent::Volume(VolumeChange::Set(100))
        );
        assert_eq!(p("volume 150"), Intent::Volume(VolumeChange::Set(100)));
    }
    #[test]
    fn shuffle_and_now_playing() {
        assert_eq!(p("shuffle on"), Intent::Shuffle(true));
        assert_eq!(p("turn shuffle off"), Intent::Shuffle(false));
        for t in ["what's playing", "What song is this?", "what is this"] {
            assert_eq!(p(t), Intent::NowPlaying, "{t}");
        }
    }
    #[test]
    fn unknown() {
        for t in ["did you see that", "", "hold on", "open"] {
            assert_eq!(p(t), Intent::Unknown, "{t:?}");
        }
    }
    #[test]
    fn filler_words_inside_titles_are_kept() {
        assert_eq!(
            p("play hey jude"),
            Intent::Play {
                query: s("hey jude"),
                artist: None
            }
        );
        assert_eq!(
            p("play please please me"),
            Intent::Play {
                query: s("please please me"),
                artist: None
            }
        );
        assert_eq!(
            p("play can you feel the love tonight"),
            Intent::Play {
                query: s("can you feel the love tonight"),
                artist: None
            }
        );
        assert_eq!(
            p("hey can you please play hey jude for me please"),
            Intent::Play {
                query: s("hey jude"),
                artist: None
            }
        );
    }
    #[test]
    fn everyday_phrasings() {
        let set50 = Intent::Volume(VolumeChange::Set(50));
        let set80 = Intent::Volume(VolumeChange::Set(80));
        assert_eq!(p("set the volume to 50"), set50);
        assert_eq!(p("Set the volume to fifty percent."), set50);
        assert_eq!(p("volume eighty percent"), set80);
        assert_eq!(p("volume 80 percent"), set80);
        assert_eq!(p("turn up the volume"), Intent::Volume(VolumeChange::Up));
        assert_eq!(
            p("turn down the volume"),
            Intent::Volume(VolumeChange::Down)
        );
        for t in [
            "what's this",
            "What is this?",
            "What\u{2019}s this?",
            "what\u{2019}s playing",
        ] {
            assert_eq!(p(t), Intent::NowPlaying, "{t}");
        }
        for t in ["skip this song", "skip this", "Skip this track."] {
            assert_eq!(p(t), Intent::Next, "{t}");
        }
        assert_eq!(
            p("open the calculator"),
            Intent::OpenApp {
                name: s("calculator")
            }
        );
        assert_eq!(
            p("open a terminal"),
            Intent::OpenApp {
                name: s("terminal")
            }
        );
        assert_eq!(p("uh open firefox"), Intent::OpenApp { name: s("firefox") });
        assert_eq!(p("Um, pause."), Intent::Pause);
        assert_eq!(p("um uh can you skip"), Intent::Next);
        // Only a leading article goes, and never the whole name.
        assert_eq!(p("open the"), Intent::OpenApp { name: s("the") });
        assert_eq!(
            p("play the less i know the better"),
            Intent::Play {
                query: s("the less i know the better"),
                artist: None
            }
        );
    }
    #[test]
    fn empty_targets_and_fillers() {
        for t in [
            "launch",
            "start",
            "play the album",
            "play my playlist",
            "play the playlist",
        ] {
            assert_eq!(p(t), Intent::Unknown, "{t:?}");
        }
        assert_eq!(p("hey play"), Intent::Resume);
        assert_eq!(
            p("play heyday"),
            Intent::Play {
                query: s("heyday"),
                artist: None
            }
        );
        assert_eq!(
            p("volume 99999999999999"),
            Intent::Volume(VolumeChange::Set(100))
        );
    }
}
