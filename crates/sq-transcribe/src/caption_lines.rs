// SPDX-License-Identifier: GPL-3.0-or-later
//! Captions cut for the picture they are shown in: a line ends where its drawn width ends, a caption has at most the
//! preset's lines, no word stands alone where the speech allows it, and words that belong together stay together.
//!
//! Every way to cut a stretch of speech without a pause is weighed (dynamic program over the words), so a good first
//! caption is not paid for by a bad last one.

use crate::caption_preset::CaptionPreset;
use crate::caption_segmenter::{Caption, CaptionSegmenter};
use crate::transcript::{Transcript, TranscriptWord, has_letter_or_number};
use sq_core_time::text::graphemes;
use sq_core_time::{Time, word_segmentation};

/// The room a caption line has in the picture.
pub struct LineRoom<'a> {
    /// Widest line, in the unit `measure` answers in.
    pub width: f64,
    /// The drawn width of a line of text.
    pub measure: &'a dyn Fn(&str) -> f64,
    /// An upright picture: large captions that change with the speech. None stands longer than `UPRIGHT_DURATION` while
    /// somebody speaks, none runs over the end of a sentence, and no word stands alone on one of two lines.
    pub upright: bool,
}

/// Longest caption in an upright picture.
const UPRIGHT_DURATION: Time = Time::new(3, 1);

/// What a cut costs. Only the relations count: a lone word is worse than a cut inside a phrase, that is worse than an
/// uneven pair of lines.
mod cost {
    pub const CAPTION: f64 = 10.0;
    pub const EMPTY_ROOM: f64 = 10.0;
    pub const LONE_CAPTION: f64 = 40.0;
    pub const LONE_LINE: f64 = 30.0;
    pub const TWO_WORDS_TWO_LINES: f64 = 10.0;
    pub const SENTENCE_INSIDE: f64 = 25.0;
    pub const CUT_AT_COMMA: f64 = 2.0;
    pub const CUT_IN_SENTENCE: f64 = 8.0;
    pub const CUT_IN_PHRASE: f64 = 20.0;
    pub const UNEVEN_LINES: f64 = 10.0;
    pub const LINE_IN_PHRASE: f64 = 8.0;
    pub const LINE_AT_COMMA: f64 = -4.0;
}

/// German and English words that lead to the next word (articles, prepositions, conjunctions, possessives): no line ends on
/// one when it can be helped.
const LEADING: &str = "der die das den dem des ein eine einen einem einer eines kein keine keinen keinem keiner mein meine \
    meinen meinem meiner dein deine deinen deinem deiner sein seine seinen seinem seiner ihr ihre ihren ihrem ihrer unser \
    unsere unseren euer eure euren im in am an auf aus bei beim mit nach von vom vor zu zum zur für über unter durch gegen \
    ohne um bis seit während wegen und oder aber denn dass weil wenn ob als wie sehr diese dieser dieses diesen diesem \
    the a of to at on for with or but my your his her our their this that these those by from";

fn char_count(text: &str) -> usize {
    graphemes(text).count()
}

fn ends_with_mark(word: &str) -> bool {
    word.ends_with(['.', ',', ';', ':', '!', '?', '\u{2026}'])
}

/// Whether a break between `a` and `b` tears a phrase: after an article or preposition, between a number and its unit, or
/// between a German adjective and its noun ("neuen Fernseher").
fn holds(a: &str, b: &str) -> bool {
    if ends_with_mark(a) || a.is_empty() {
        return false;
    }
    let lower = a.to_lowercase();
    if LEADING.split_whitespace().any(|w| w == lower) || a.chars().all(char::is_numeric) {
        return true;
    }
    a.chars().next().is_some_and(char::is_lowercase)
        && ["e", "en", "er", "es", "em"].iter().any(|end| a.ends_with(end))
        && b.chars().next().is_some_and(char::is_uppercase)
}

/// Abbreviations of German and English speech whose full stop ends no sentence.
const ABBREVIATIONS: &str = "ca bzw nr dr st inkl evtl ggf mr mrs vs";

/// Whether a sentence ends with the word `a`; "3. Januar", "z. B." and "ca. zehn" go on.
fn sentence_ends(a: &str) -> bool {
    let bare = a.trim_end_matches('.');
    let goes_on = a.ends_with('.')
        && (char_count(bare) == 1
            || (char_count(bare) == 2 && bare.chars().all(char::is_numeric))
            || ABBREVIATIONS.split_whitespace().any(|x| x == bare.to_lowercase()));
    CaptionSegmenter::ends_sentence(a) && !goes_on
}

/// How the words of a caption can be shown.
enum Fit {
    Lines(Lines),
    /// They have the room, but only with a word alone on a line.
    LoneWord,
    TooLong,
}

struct Lines {
    cost: f64,
    lines: Vec<String>,
}

struct Cutter<'a> {
    words: Vec<&'a str>,
    preset: &'a CaptionPreset,
    room: &'a LineRoom<'a>,
}

impl Cutter<'_> {
    /// The words `lo..hi` on one line, `None` when the line is too long. A word is never split: alone it always fits.
    fn line(&self, lo: usize, hi: usize) -> Option<String> {
        let text = word_segmentation::join(&self.words[lo..hi]);
        let fits =
            char_count(&text) as i64 <= self.preset.max_chars_per_line && (self.room.measure)(&text) <= self.room.width;
        (fits || self.units(lo, hi) <= 1).then_some(text)
    }

    /// Words with a letter or digit (a dash belongs to the word before it).
    fn units(&self, lo: usize, hi: usize) -> usize {
        self.words[lo..hi].iter().filter(|w| has_letter_or_number(w)).count()
    }

    /// The best way to show the words `lo..hi` in one caption.
    fn lines(&self, lo: usize, hi: usize) -> Fit {
        if let Some(one) = self.line(lo, hi) {
            return Fit::Lines(Lines { cost: 0.0, lines: vec![one] });
        }
        if self.preset.max_lines < 2 {
            return Fit::TooLong;
        }
        let mut fits = false;
        let few = self.units(lo, hi) <= 2;
        let mut best: Option<Lines> = None;
        for at in lo + 1..hi {
            if !has_letter_or_number(self.words[at]) {
                continue;
            }
            // A longer first line does not fit either.
            let Some(first) = self.line(lo, at) else { break };
            let Some(second) = self.line(at, hi) else { continue };
            fits = true;
            let lone = usize::from(self.units(lo, at) == 1) + usize::from(self.units(at, hi) == 1);
            if self.room.upright && lone > 0 {
                continue;
            }
            let before = self.words[at - 1];
            let (a, b) = (char_count(&first) as f64, char_count(&second) as f64);
            let mut cost = cost::UNEVEN_LINES * (a - b).abs() / self.preset.max_chars_per_line.max(1) as f64;
            if holds(before, self.words[at]) {
                cost += cost::LINE_IN_PHRASE;
            }
            if ends_with_mark(before) {
                cost += cost::LINE_AT_COMMA;
            }
            if few {
                cost += cost::TWO_WORDS_TWO_LINES;
            } else {
                cost += cost::LONE_LINE * lone as f64;
            }
            if best.as_ref().is_none_or(|l| cost < l.cost) {
                best = Some(Lines { cost, lines: vec![first, second] });
            }
        }
        match best {
            Some(l) => Fit::Lines(l),
            None if fits => Fit::LoneWord,
            None => Fit::TooLong,
        }
    }

    /// The cost of a caption of the words `lo..hi` in the stretch that ends at `end`, without its lines.
    fn caption_cost(&self, lo: usize, hi: usize, (start, end): (usize, usize)) -> f64 {
        let chars = char_count(&word_segmentation::join(&self.words[lo..hi])) as f64;
        let room = (self.preset.max_chars_per_line * self.preset.max_lines).max(1) as f64;
        let mut cost = cost::CAPTION + cost::EMPTY_ROOM * (1.0 - (chars / room).min(1.0)).powi(2);
        if self.units(lo, hi) == 1 && self.units(start, end) > 1 {
            cost += cost::LONE_CAPTION;
        }
        let inside = self.words[lo..hi - 1].iter().filter(|w| CaptionSegmenter::ends_sentence(w)).count();
        cost += cost::SENTENCE_INSIDE * inside as f64;
        let last = self.words[hi - 1];
        if hi < end && !CaptionSegmenter::ends_sentence(last) {
            cost += if ends_with_mark(last) { cost::CUT_AT_COMMA } else { cost::CUT_IN_SENTENCE };
            if holds(last, self.words[hi]) {
                cost += cost::CUT_IN_PHRASE;
            }
        }
        cost
    }

    /// The captions (first word, word after the last, lines) of the stretch `start..end`.
    fn cut(&self, timed: &[TranscriptWord], start: usize, end: usize) -> Vec<(usize, usize, Vec<String>)> {
        // best[k]: the cheapest cut of start..start + k: its cost, where its last caption starts, that caption's lines.
        let longest =
            if self.room.upright { self.preset.max_duration.min(UPRIGHT_DURATION) } else { self.preset.max_duration };
        let mut best: Vec<(f64, usize, Vec<String>)> = vec![(0.0, start, Vec::new())];
        for hi in start + 1..=end {
            let mut here: Option<(f64, usize, Vec<String>)> = None;
            for lo in (start..hi).rev() {
                let alone = self.units(lo, hi) <= 1;
                let long = timed[hi - 1].range.end() - timed[lo].range.start > longest;
                let full = self.preset.max_words_per_caption.is_some_and(|n| (hi - lo) as i64 > n);
                if (long || full) && !alone {
                    break;
                }
                if self.room.upright && lo + 1 < hi && sentence_ends(self.words[lo]) {
                    break;
                }
                let l = match self.lines(lo, hi) {
                    Fit::Lines(l) => l,
                    Fit::LoneWord => continue,
                    Fit::TooLong => break, // more words never need fewer lines
                };
                if lo > start && !has_letter_or_number(self.words[lo]) {
                    continue;
                }
                let cost = best[lo - start].0 + l.cost + self.caption_cost(lo, hi, (start, end));
                if here.as_ref().is_none_or(|h| cost < h.0) {
                    here = Some((cost, lo, l.lines));
                }
            }
            // No cut ends here (the next word is a dash that belongs to this one): never the cheapest way.
            best.push(here.unwrap_or((f64::INFINITY, hi - 1, Vec::new())));
        }
        let mut out = Vec::new();
        let mut hi = end;
        while hi > start {
            let (_, lo, lines) = std::mem::take(&mut best[hi - start]);
            out.push((lo, hi, lines));
            hi = lo;
        }
        out.reverse();
        out
    }
}

impl CaptionSegmenter {
    /// `segment` for a picture: the lines also fit `room`. A pause always starts a new caption; between pauses the cuts
    /// are the ones that read best.
    pub fn segment_in(transcript: &Transcript, preset: &CaptionPreset, room: &LineRoom<'_>) -> Vec<Caption> {
        if preset.max_words_per_caption == Some(1) {
            return Self::segment(transcript, preset); // one word is one line
        }
        let words = &transcript.words;
        let cutter = Cutter { words: words.iter().map(|w| w.text.as_str()).collect(), preset, room };
        let mut captions = Vec::new();
        let mut last_end: Option<Time> = None;
        let mut start = 0;
        for i in 1..=words.len() {
            let paused = |i: usize| words[i].range.start - words[i - 1].range.end() >= preset.pause_break;
            if i < words.len() && !paused(i) {
                continue;
            }
            for (lo, hi, lines) in cutter.cut(words, start, i) {
                if let Some(c) = Self::caption(words, lo..hi, lines, last_end, preset) {
                    last_end = Some(c.range.end());
                    captions.push(c);
                }
            }
            start = i;
        }
        captions
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::test_support::*;

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// 300 ms words, 50 ms apart.
    fn speech(text: &str) -> Transcript {
        let words = text.split(' ').enumerate().map(|(i, x)| w(x, i as i64 * 350, i as i64 * 350 + 300)).collect();
        transcript(words)
    }

    fn cut(text: &str, preset: &CaptionPreset, width: f64) -> Vec<Vec<String>> {
        // Every character is 10 wide, an M 30.
        let measure = |s: &str| s.chars().map(|c| if c == 'M' { 30.0 } else { 10.0 }).sum();
        let caps = CaptionSegmenter::segment_in(
            &speech(text),
            preset,
            &LineRoom { width, measure: &measure, upright: preset.max_chars_per_line < 32 },
        );
        let indices: Vec<usize> = caps.iter().flat_map(|c| c.word_indices.clone()).collect();
        assert_eq!(indices, (0..text.split(' ').count()).collect::<Vec<_>>(), "every word is in exactly one caption");
        caps.into_iter().map(|c| c.lines).collect()
    }

    fn upright() -> CaptionPreset {
        CaptionPreset::standard().for_frame(1080, 1920)
    }

    #[test]
    fn german_speech_breaks_where_a_reader_would() {
        let text = "Kauft ihr im Black Friday Plus keine neuen Fernseher, bevor du diese drei Dinge gecheckt hast. \
                    hell wird er? Schwarz, wirklich Schwarz und wie genau sind die Farben?";
        let caps = cut(text, &upright(), 1000.0);
        assert_eq!(caps[1], strs(&["keine neuen Fernseher,"]));
        assert_eq!(caps[3], strs(&["hell wird er?"]));
        for lines in &caps {
            assert!(lines.len() <= 2, "{lines:?}");
            for l in lines {
                assert!(char_count(l) <= 24 && l.contains(' '), "{l:?} is too long or a word alone");
                assert!(!["neuen", "die", "im", "und"].iter().any(|w| l.ends_with(&format!(" {w}"))), "{l:?}");
            }
        }
    }

    /// The recognised words of a real talk to the camera (start and end in ms), as spoken: long runs without a full stop.
    const TALK: &str = "Kauft|187|347 \
        ihr|347|507 \
        im|507|607 \
        Black|607|787 \
        Friday|787|1087 \
        Plus|1087|1467 \
        keine|1467|1927 \
        neuen|1927|2247 \
        Fernseher,|2247|2807 \
        bevor|2807|3027 \
        du|3027|3227 \
        diese|3227|3647 \
        drei|3647|4127 \
        Dinge|4127|4447 \
        gecheckt|4447|5007 \
        hast.|5047|5287 \
        hell|5600|5920 \
        wird|5920|6120 \
        er?|6120|6740 \
        Schwarz,|6740|7460 \
        wirklich|7460|7640 \
        Schwarz|7640|8320 \
        und|8413|8613 \
        wie|8613|9013 \
        genau|9013|9353 \
        sind|9353|9693 \
        die|9693|9933 \
        Farben?|9933|10533 \
        zum|10720|10800 \
        Beispiel|10800|11220 \
        der|11220|11440 \
        TCL|11440|12080 \
        C8L|12080|12780 \
        hier,|12780|13100 \
        der|13100|13240 \
        wird|13240|13520 \
        bis|13520|13720 \
        zu|13720|13960 \
        6000|13960|14560 \
        nitzhälen.|14560|15267 \
        mache|15360|15840 \
        ich|15840|16040 \
        die|16040|16160 \
        Rolladen|16160|16540 \
        jetzt|16540|16740 \
        hoch,|16740|17120 \
        es|17333|17633 \
        juckt|17633|17873 \
        ihn|17893|18033 \
        einfach|18033|18293 \
        Und|18300|18447 \
        er|18467|18967 \
        dimmt|18967|19387 \
        bis|19387|19587 \
        zu|19587|19787 \
        4032|19787|20887 \
        Zonen|20887|21327 \
        komplett|21327|21767 \
        Dadurch|22207|22467 \
        streikt|23173|23493 \
        Licht|23493|23753 \
        nicht|23753|24033 \
        in|24033|24213 \
        dunkle|24213|24553 \
        Bereiche|24553|25013 \
        rein.|25013|25433 \
        Ganz|25520|25800 \
        egal|25800|26100 \
        ob|26100|26280 \
        tagsüber|26280|26780 \
        oder|26780|27060 \
        abends|27060|27440 \
        beim|27440|27620 \
        Filmen|27620|28060 \
        und|28060|28220 \
        schwarz|28220|28680 \
        ist|28680|28980 \
        dann|29060|29240 \
        halt|29240|29440 \
        auch|29440|29660 \
        wirklich|29660|30200";

    #[test]
    fn captions_of_a_real_upright_talk_are_short_whole_and_change_with_the_speech() {
        let words: Vec<_> = TALK
            .split_whitespace()
            .map(|x| {
                let f: Vec<&str> = x.split('|').collect();
                w(f[0], f[1].parse().expect("start"), f[2].parse().expect("end"))
            })
            .collect();
        let count = words.len();
        let talk = transcript(words);
        // 24 characters fill the width; and a user's own 42 characters in an upright picture that holds about 20.
        for (preset, width) in [(upright(), 1000.0), (upright(), 200.0), (CaptionPreset::standard(), 200.0)] {
            let measure = |s: &str| s.chars().count() as f64 * 10.0;
            let room = LineRoom { width, measure: &measure, upright: true };
            let caps = CaptionSegmenter::apply_timing(&CaptionSegmenter::segment_in(&talk, &preset, &room), &preset);
            assert_eq!(caps.iter().map(|c| c.word_indices.len()).sum::<usize>(), count);
            for c in &caps {
                let units = |l: &str| l.split(' ').filter(|x| has_letter_or_number(x)).count();
                assert!(c.lines.len() <= 2, "{:?}", c.lines);
                assert!(c.lines.len() == 1 || c.lines.iter().all(|l| units(l) > 1), "a word alone: {:?}", c.lines);
                assert!(c.range.duration <= Time::new(3, 1), "stands too long: {:?} {:?}", c.lines, c.range);
                let shown: Vec<&str> = c.words.iter().map(|x| x.text.as_str()).collect();
                assert!(shown[..shown.len() - 1].iter().all(|x| !sentence_ends(x)), "two sentences: {:?}", c.lines);
            }
            let alone = caps.iter().filter(|c| c.words.len() == 1).count();
            assert!(alone <= 1, "{alone} captions of one word");
        }
    }

    #[test]
    fn a_date_or_an_abbreviation_does_not_end_a_sentence() {
        assert!(["hast.", "er?", "6000.", "C8L.", "ja!"].iter().all(|x| sentence_ends(x)));
        assert!(!["3.", "24.", "z.", "B.", "ca.", "hier,", "der"].iter().any(|x| sentence_ends(x)));
    }

    #[test]
    fn the_drawn_width_ends_a_line_not_only_the_characters() {
        let caps = cut("MMMM MMMM MMMM MMMM", &CaptionPreset::standard(), 260.0);
        assert_eq!(caps, [strs(&["MMMM MMMM", "MMMM MMMM"])], "19 characters, but 570 wide");
    }

    #[test]
    fn a_word_wider_than_the_picture_stays_whole_and_a_dash_starts_no_line() {
        let caps = cut("ja Donaudampfschifffahrtsgesellschaft - so", &upright(), 240.0);
        let lines: Vec<&String> = caps.iter().flatten().collect();
        assert!(lines.iter().any(|l| l.starts_with("Donaudampfschifffahrtsgesellschaft")), "{lines:?}");
        assert!(lines.iter().all(|l| !l.starts_with('-')), "{lines:?}");
        assert!(cut("", &upright(), 240.0).len() <= 1);
    }

    #[test]
    fn pause_length_and_word_limit_still_end_a_caption() {
        let paused = transcript(vec![w("eins", 0, 300), w("zwei", 400, 700), w("drei", 2000, 2300)]);
        let room = LineRoom { width: 1e9, measure: &|_| 1.0, upright: false };
        assert_eq!(CaptionSegmenter::segment_in(&paused, &upright(), &room).len(), 2);
        let mut three = upright();
        three.max_words_per_caption = Some(3);
        assert!(cut("a b c d e f g h", &three, 1e9).iter().all(|c| c.join(" ").split(' ').count() <= 3));
        let long = CaptionSegmenter::segment_in(&speech(&vec!["a"; 40].join(" ")), &CaptionPreset::standard(), &room);
        assert!(long.iter().all(|c| c.range.duration <= Time::new(6, 1)));
    }

    #[test]
    fn only_an_upright_picture_shortens_the_stock_lines() {
        let standard = CaptionPreset::standard();
        assert_eq!(standard.for_frame(1920, 1080), standard);
        assert_eq!(standard.for_frame(1080, 1080), standard);
        assert_eq!(upright().max_chars_per_line, CaptionPreset::UPRIGHT_CHARS);
        assert_eq!(CaptionPreset::short_video().for_frame(1080, 1920), CaptionPreset::short_video());
    }
}
