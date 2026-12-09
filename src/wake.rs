const FRAME_MS: u64 = 20;

/// Gate 1 word check: `bro`, `bruh` or `brow`, case-insensitive, punctuation ignored.
pub fn is_wake_word(word: &str) -> bool {
    let w = word.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
    matches!(w.as_str(), "bro" | "bruh" | "brow")
}

/// Gate 2: if the first word is a wake word, return the rest with leading
/// punctuation and whitespace removed.
pub fn strip_wake_word(transcript: &str) -> Option<String> {
    let t = transcript.trim_start();
    let end = t.find(char::is_whitespace).unwrap_or(t.len());
    if !is_wake_word(&t[..end]) {
        return None;
    }
    let rest = t[end..].trim_start_matches(|c: char| !c.is_alphanumeric());
    Some(rest.to_string())
}

#[derive(Debug, Clone, Copy)]
pub struct WakeTimings {
    pub min_silence_before_ms: u64,
    pub end_silence_ms: u64,
    pub max_utterance_ms: u64,
    pub command_wait_ms: u64,
    pub preroll_ms: u64,
    /// Gate 1 ignores a wake word heard longer than this after its phrase
    /// onset, so a stale onset can never start an utterance.
    pub max_wake_lag_ms: u64,
}

impl Default for WakeTimings {
    fn default() -> Self {
        Self {
            min_silence_before_ms: 500,
            end_silence_ms: 800,
            max_utterance_ms: 10_000,
            command_wait_ms: 5_000,
            preroll_ms: 200,
            max_wake_lag_ms: 2_000,
        }
    }
}

pub enum WakeEvent {
    /// The 20 ms frame ending at `t_ms`.
    Frame { t_ms: u64, speech: bool },
    /// Vosk's words, heard by the end of the frame ending at `t_ms`.
    Words {
        t_ms: u64,
        words: Vec<String>,
        is_final: bool,
    },
}

#[derive(Debug, PartialEq)]
pub enum WakeAction {
    Wake,
    Finish { start_ms: u64, end_ms: u64 },
    Drop,
}

enum State {
    Idle,
    Awake {
        start: u64,
        /// Phrase onset of the utterance that woke bro; the max-utterance cap
        /// runs from here.
        wake_onset: u64,
        heard_command: bool,
        final_seen: bool,
        /// Set once the end-of-speech silence passed with only a lone wake word.
        waiting_since: Option<u64>,
    },
}

pub struct WakeTracker {
    timings: WakeTimings,
    state: State,
    in_speech: bool,
    /// Start of the current phrase: the first speech after the most recent
    /// silence of at least `min_silence_before_ms` (or after no speech at all).
    /// Shorter gaps inside a phrase, such as the comma in "bro, open firefox",
    /// never move it, because Vosk's words arrive a few hundred ms late and
    /// must be judged against the phrase they start. A phrase can run on for
    /// a long time, so gate 1 only trusts it for `max_wake_lag_ms`.
    phrase_onset: Option<u64>,
    last_speech_end: Option<u64>,
}

impl WakeTracker {
    pub fn new(t: WakeTimings) -> Self {
        Self {
            timings: t,
            state: State::Idle,
            in_speech: false,
            phrase_onset: None,
            last_speech_end: None,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new(self.timings);
    }

    /// Resets after a stretch of not listening that ends at `now_ms`. What
    /// came before is unknown, so it counts as speech rather than silence:
    /// talk already under way when listening resumes can't open a phrase.
    pub fn reset_at(&mut self, now_ms: u64) {
        self.reset();
        self.last_speech_end = Some(now_ms);
    }

    pub fn is_awake(&self) -> bool {
        matches!(self.state, State::Awake { .. })
    }

    pub fn feed(&mut self, ev: WakeEvent) -> Option<WakeAction> {
        match ev {
            WakeEvent::Frame { t_ms, speech } => self.on_frame(t_ms, speech),
            WakeEvent::Words {
                t_ms,
                words,
                is_final,
            } => self.on_words(t_ms, &words, is_final),
        }
    }

    fn on_frame(&mut self, t_ms: u64, speech: bool) -> Option<WakeAction> {
        if speech {
            if !self.in_speech {
                let onset = t_ms.saturating_sub(FRAME_MS);
                let silence_before = self
                    .last_speech_end
                    .map_or(u64::MAX, |end| onset.saturating_sub(end));
                if silence_before >= self.timings.min_silence_before_ms {
                    self.phrase_onset = Some(onset);
                }
                self.in_speech = true;
            }
            self.last_speech_end = Some(t_ms);
        } else {
            self.in_speech = false;
        }
        let State::Awake {
            start,
            wake_onset,
            heard_command,
            waiting_since,
            ..
        } = &mut self.state
        else {
            return None;
        };
        let onset = *wake_onset;
        let last_end = self.last_speech_end.unwrap_or(onset);
        let action = if speech {
            *waiting_since = None;
            if t_ms.saturating_sub(onset) >= self.timings.max_utterance_ms {
                Some(Self::finish(*heard_command, *start, t_ms))
            } else {
                None
            }
        } else if t_ms.saturating_sub(onset) >= self.timings.max_utterance_ms {
            Some(Self::finish(*heard_command, *start, t_ms))
        } else if t_ms - last_end >= self.timings.end_silence_ms {
            if *heard_command {
                let end = last_end + self.timings.preroll_ms;
                Some(Self::finish(true, *start, end))
            } else {
                let since = *waiting_since.get_or_insert(last_end);
                (t_ms - since >= self.timings.command_wait_ms).then_some(WakeAction::Drop)
            }
        } else {
            None
        };
        if action.is_some() {
            self.state = State::Idle;
            self.in_speech = false;
            self.phrase_onset = None;
        }
        action
    }

    fn finish(heard_command: bool, start: u64, end: u64) -> WakeAction {
        if heard_command {
            WakeAction::Finish {
                start_ms: start,
                end_ms: end,
            }
        } else {
            WakeAction::Drop
        }
    }

    fn on_words(&mut self, t_ms: u64, words: &[String], is_final: bool) -> Option<WakeAction> {
        match &mut self.state {
            State::Idle => {
                // The phrase onset had the required silence before it by construction.
                let onset = self.phrase_onset?;
                let first = words.first()?;
                let fresh = t_ms.saturating_sub(onset) <= self.timings.max_wake_lag_ms;
                if is_wake_word(first) && fresh {
                    self.state = State::Awake {
                        start: onset.saturating_sub(self.timings.preroll_ms),
                        wake_onset: onset,
                        heard_command: words.len() >= 2,
                        final_seen: is_final,
                        waiting_since: None,
                    };
                    return Some(WakeAction::Wake);
                }
                None
            }
            State::Awake {
                heard_command,
                final_seen,
                ..
            } => {
                if words.len() >= 2 || (*final_seen && !words.is_empty()) {
                    *heard_command = true;
                }
                if is_final {
                    *final_seen = true;
                }
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drive(
        tr: &mut WakeTracker,
        spans: &[(u64, u64, bool)],
        words: &[(u64, &[&str], bool)],
    ) -> Vec<(u64, WakeAction)> {
        drive_from(tr, 20, spans, words)
    }

    /// Feeds the frames ending at `from` and later.
    fn drive_from(
        tr: &mut WakeTracker,
        from: u64,
        spans: &[(u64, u64, bool)],
        words: &[(u64, &[&str], bool)],
    ) -> Vec<(u64, WakeAction)> {
        let end = spans.iter().map(|s| s.1).max().unwrap();
        let mut out = Vec::new();
        let mut t = from;
        while t <= end {
            let speech = spans.iter().any(|&(a, b, sp)| sp && t > a && t <= b);
            let frame = WakeEvent::Frame { t_ms: t, speech };
            if let Some(a) = tr.feed(frame) {
                out.push((t, a));
            }
            for &(wt, w, is_final) in words {
                if wt == t {
                    let words = w.iter().map(|s| s.to_string()).collect();
                    let ev = WakeEvent::Words {
                        t_ms: t,
                        words,
                        is_final,
                    };
                    if let Some(a) = tr.feed(ev) {
                        out.push((t, a));
                    }
                }
            }
            t += 20;
        }
        out
    }

    fn run(spans: &[(u64, u64, bool)], words: &[(u64, &[&str], bool)]) -> Vec<(u64, WakeAction)> {
        drive(&mut WakeTracker::new(WakeTimings::default()), spans, words)
    }

    #[test]
    fn gate2_strips_variants() {
        assert_eq!(strip_wake_word("Bro, open Firefox."), Some("open Firefox.".into()));
        assert_eq!(strip_wake_word("bruh play drake"), Some("play drake".into()));
        assert_eq!(strip_wake_word("Brother, open it"), None);
        assert_eq!(strip_wake_word("That's crazy, bro."), None);
        assert_eq!(strip_wake_word("Bro."), Some("".into()));
    }

    #[test]
    fn wake_word_variants() {
        assert!(is_wake_word("Bro,"));
        assert!(is_wake_word("bro."));
        assert!(is_wake_word("BRUH"));
        assert!(is_wake_word("brow"));
        assert!(!is_wake_word("brother"));
    }

    #[test]
    fn wake_then_finish() {
        let acts = run(
            &[(0, 1000, false), (1000, 2500, true), (2500, 4000, false)],
            &[(1300, &["bro"], false), (1800, &["bro", "open", "firefox"], false)],
        );
        assert_eq!(
            acts,
            vec![
                (1300, WakeAction::Wake),
                (
                    3300,
                    WakeAction::Finish {
                        start_ms: 800,
                        end_ms: 2700
                    }
                )
            ]
        );
    }

    #[test]
    fn speech_right_after_a_reply_did_not_follow_silence() {
        // bro was busy until 5000 ms and heard nothing; the user was already
        // talking when it started listening again.
        let speech = [(5000, 6000, true), (6000, 8000, false)];
        let words: &[(u64, &[&str], bool)] = &[(5300, &["bro", "open", "firefox"], false)];
        let mut tr = WakeTracker::new(WakeTimings::default());
        tr.reset_at(5000);
        assert_eq!(drive_from(&mut tr, 5020, &speech, words), vec![]);
        // After a real pause it wakes as usual.
        let speech = [(5000, 5600, false), (5600, 6600, true), (6600, 8000, false)];
        let words: &[(u64, &[&str], bool)] = &[(5900, &["bro", "open", "firefox"], false)];
        let mut tr = WakeTracker::new(WakeTimings::default());
        tr.reset_at(5000);
        let acts = drive_from(&mut tr, 5020, &speech, words);
        assert_eq!(acts.first(), Some(&(5900, WakeAction::Wake)));
    }

    #[test]
    fn no_wake_without_pause() {
        let acts = run(
            &[(1000, 1600, true), (1600, 1900, false), (1900, 2300, true)],
            &[(1300, &["so"], false), (2000, &["so", "bro", "open"], false)],
        );
        assert!(acts.iter().all(|(_, a)| *a != WakeAction::Wake));
    }

    #[test]
    fn wake_with_comma_pause() {
        let acts = run(
            &[
                (0, 1000, false),
                (1000, 1250, true),
                (1250, 1400, false),
                (1400, 2400, true),
                (2400, 4000, false),
            ],
            &[(1500, &["bro"], false), (2000, &["bro", "open", "firefox"], false)],
        );
        assert_eq!(
            acts,
            vec![
                (1500, WakeAction::Wake),
                (
                    3200,
                    WakeAction::Finish {
                        start_ms: 800,
                        end_ms: 2600
                    }
                )
            ]
        );
    }

    #[test]
    fn pause_ge_500_resets_phrase_onset() {
        let acts = run(
            &[
                (1000, 1600, true),
                (1600, 2200, false),
                (2200, 3000, true),
                (3000, 4500, false),
            ],
            &[(1500, &["so"], false), (2400, &["bro", "open"], false)],
        );
        assert_eq!(
            acts,
            vec![
                (2400, WakeAction::Wake),
                (
                    3800,
                    WakeAction::Finish {
                        start_ms: 2000,
                        end_ms: 3200
                    }
                )
            ]
        );
    }

    #[test]
    fn stale_phrase_onset_does_not_wake() {
        // One phrase from 1000 ms: 900 ms of speech then a 100 ms gap, eleven times.
        let mut spans = vec![(0, 1000, false)];
        for k in 0..11u64 {
            spans.push((1000 + 1000 * k, 1900 + 1000 * k, true));
            spans.push((1900 + 1000 * k, 2000 + 1000 * k, false));
        }
        spans.push((12000, 13000, false));
        let acts = run(&spans, &[(11500, &["bro", "open"], false)]);
        assert!(acts.is_empty(), "{acts:?}");
    }

    #[test]
    fn wake_lag_boundary() {
        let spans = [(0, 1000, false), (1000, 3500, true), (3500, 5000, false)];
        // Phrase onset 1000: words 2000 ms later still wake...
        let acts = run(&spans, &[(3000, &["bro", "open"], false)]);
        assert_eq!(acts.first(), Some(&(3000, WakeAction::Wake)));
        // ...but 2020 ms later they do not.
        let acts = run(&spans, &[(3020, &["bro", "open"], false)]);
        assert!(acts.is_empty(), "{acts:?}");
    }

    #[test]
    fn no_wake_mid_sentence() {
        let acts = run(&[(1000, 3000, true)], &[(2800, &["that's", "crazy", "bro"], false)]);
        assert!(acts.is_empty());
    }

    #[test]
    fn lone_bro_then_command() {
        let acts = run(
            &[
                (0, 1000, false),
                (1000, 1300, true),
                (1300, 3000, false),
                (3000, 4000, true),
                (4000, 5000, false),
            ],
            &[(1300, &["bro"], true), (3500, &["open", "obsidian"], false)],
        );
        assert_eq!(
            acts,
            vec![
                (1300, WakeAction::Wake),
                (
                    4800,
                    WakeAction::Finish {
                        start_ms: 800,
                        end_ms: 4200
                    }
                )
            ]
        );
    }

    #[test]
    fn lone_bro_then_nothing() {
        let acts = run(
            &[(1000, 1300, true), (1300, 7000, false)],
            &[(1300, &["bro"], true)],
        );
        assert_eq!(acts, vec![(1300, WakeAction::Wake), (6300, WakeAction::Drop)]);
    }

    #[test]
    fn max_length() {
        let acts = run(
            &[(0, 1000, false), (1000, 12000, true)],
            &[(1300, &["bro", "play"], false)],
        );
        assert_eq!(
            acts.last(),
            Some(&(
                11000,
                WakeAction::Finish {
                    start_ms: 800,
                    end_ms: 11000
                }
            ))
        );
    }

    #[test]
    fn max_length_with_gaps() {
        let mut spans = vec![(0, 1000, false)];
        for k in 0..22u64 {
            let start = 1000 + 500 * k + if k > 0 { 40 } else { 0 };
            spans.push((start, 1500 + 500 * k, true));
        }
        let acts = run(&spans, &[(1300, &["bro", "play"], false)]);
        assert_eq!(
            acts.last(),
            Some(&(
                11000,
                WakeAction::Finish {
                    start_ms: 800,
                    end_ms: 11000
                }
            ))
        );
    }

    #[test]
    fn lone_bro_then_one_word() {
        let acts = run(
            &[
                (0, 1000, false),
                (1000, 1300, true),
                (1300, 3000, false),
                (3000, 3600, true),
                (3600, 5000, false),
            ],
            &[(1300, &["bro"], true), (3300, &["open"], false)],
        );
        assert_eq!(
            acts,
            vec![
                (1300, WakeAction::Wake),
                (
                    4400,
                    WakeAction::Finish {
                        start_ms: 800,
                        end_ms: 3800
                    }
                )
            ]
        );
    }
}
