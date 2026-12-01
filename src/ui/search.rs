//! Find in the open folder (Ctrl+F). Each pane can show a search bar that filters its rows
//! as you type and ranks them by how well they match.
//!
//! Matching ignores case and accents ("acao" finds "Ação.txt"). Every word of the query must
//! match (in any order). A word matches, best first: the whole name, the name without its
//! extension, the start of the name, the start of a word inside the name ("claims" in
//! "LandClaims", "jar" in ".jar"), anywhere in the name, or as scattered letters that start
//! words ("bgint" finds "BedrockGen-Int.jar"). A word with `*` or `?` is a wildcard pattern for
//! the whole name ("*.jar", "log-??.txt").

use std::ops::Range;

use gpui::{Context, Focusable, Window, prelude::*};

use super::input::{InputEvent, TextInput};
use super::workspace::{Side, Workspace};
use crate::core::model::Entry;
use crate::i18n::tr;

/// How well a name matches a query: higher is better. `ranges` are the byte ranges of the
/// name to highlight.
#[derive(Debug, Clone, PartialEq)]
pub struct Match {
    pub score: i64,
    pub ranges: Vec<Range<usize>>,
}

/// Match `name` against `query`. An empty query matches everything with score 0.
pub fn find(name: &str, query: &str) -> Option<Match> {
    let n = Name::new(name);
    let mut score = 0;
    let mut hits: Vec<usize> = vec![];
    for word in query.split_whitespace() {
        let term: Vec<char> = word.chars().map(fold).collect();
        let (s, h) = match_term(&n, &term)?;
        score += s;
        hits.extend(h);
    }
    hits.sort_unstable();
    hits.dedup();
    Some(Match { score, ranges: n.byte_ranges(&hits) })
}

/// Rows of `entries` that match `query`, best match first (folders first on a tie, then by name).
pub fn filter<'a>(entries: impl IntoIterator<Item = &'a Entry>, query: &str) -> Vec<&'a Entry> {
    let mut scored: Vec<(i64, &Entry)> = entries.into_iter().filter_map(|e| find(&e.name, query).map(|m| (m.score, e))).collect();
    scored.sort_by(|(sa, a), (sb, b)| {
        sb.cmp(sa).then(b.is_dir.cmp(&a.is_dir)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    scored.into_iter().map(|(_, e)| e).collect()
}

/// Lowercase without accents, one char in, one char out (keeps indexes aligned with the name).
fn fold(c: char) -> char {
    let l = c.to_lowercase().next().unwrap_or(c);
    match l {
        'á' | 'à' | 'â' | 'ã' | 'ä' | 'å' | 'ā' => 'a',
        'é' | 'è' | 'ê' | 'ë' | 'ē' => 'e',
        'í' | 'ì' | 'î' | 'ï' => 'i',
        'ó' | 'ò' | 'ô' | 'õ' | 'ö' | 'ø' => 'o',
        'ú' | 'ù' | 'û' | 'ü' => 'u',
        'ç' => 'c',
        'ñ' => 'n',
        'ý' | 'ÿ' => 'y',
        _ => l,
    }
}

struct Name {
    chars: Vec<char>,
    /// Byte offset of each char in the original name, plus the name's length.
    offsets: Vec<usize>,
    /// A word starts here: start of the name, after a separator, a separator itself,
    /// a lower→upper case change ("landClaims") or a letter↔digit change ("mc26").
    boundary: Vec<bool>,
}

impl Name {
    fn new(name: &str) -> Name {
        let orig: Vec<(usize, char)> = name.char_indices().collect();
        let mut offsets: Vec<usize> = orig.iter().map(|(i, _)| *i).collect();
        offsets.push(name.len());
        let boundary = (0..orig.len())
            .map(|i| {
                if i == 0 {
                    return true;
                }
                let (p, c) = (orig[i - 1].1, orig[i].1);
                !p.is_alphanumeric()
                    || !c.is_alphanumeric()
                    || (p.is_lowercase() && c.is_uppercase())
                    || (p.is_alphabetic() && c.is_numeric())
                    || (p.is_numeric() && c.is_alphabetic())
            })
            .collect();
        Name { chars: orig.iter().map(|(_, c)| fold(*c)).collect(), offsets, boundary }
    }

    fn byte_ranges(&self, hits: &[usize]) -> Vec<Range<usize>> {
        let mut out: Vec<Range<usize>> = vec![];
        for &i in hits {
            let r = self.offsets[i]..self.offsets[i + 1];
            match out.last_mut() {
                Some(last) if last.end == r.start => last.end = r.end,
                _ => out.push(r),
            }
        }
        out
    }
}

fn match_term(n: &Name, term: &[char]) -> Option<(i64, Vec<usize>)> {
    if term.is_empty() {
        return Some((0, vec![]));
    }
    if term.iter().any(|c| matches!(c, '*' | '?')) {
        return glob(&n.chars, term).then_some((5000, vec![]));
    }
    let (len, m) = (n.chars.len(), term.len());
    let span = |start: usize| (start..start + m).collect::<Vec<_>>();
    if n.chars == term {
        return Some((10_000, span(0)));
    }
    if let Some(dot) = n.chars.iter().rposition(|c| *c == '.')
        && dot > 0
        && n.chars[..dot] == *term
    {
        return Some((9000, span(0)));
    }
    if len >= m {
        let starts: Vec<usize> = (0..=len - m).filter(|&i| n.chars[i..i + m] == *term).collect();
        if let Some(&first) = starts.first() {
            if first == 0 {
                return Some((8000 - (len - m).min(999) as i64, span(0)));
            }
            if let Some(&b) = starts.iter().find(|&&i| n.boundary[i]) {
                return Some((6000 - b.min(999) as i64, span(b)));
            }
            return Some((4000 - first.min(999) as i64, span(first)));
        }
    }
    fuzzy(n, term)
}

/// Scattered letters, in order. Each run of letters that does not start a word costs, so
/// "bgint" finds "BedrockGen-Int" but random letters spread over a long name do not match.
fn fuzzy(n: &Name, term: &[char]) -> Option<(i64, Vec<usize>)> {
    // separators in the query are optional: "land-claims" finds "LandClaims"
    let t: Vec<char> = term.iter().copied().filter(|c| !matches!(c, '-' | '_')).collect();
    let (len, m) = (n.chars.len(), t.len());
    if m < 2 || m > len {
        return None;
    }
    const NONE: i64 = i64::MIN / 4;
    const CONSECUTIVE: i64 = 6;
    const BOUNDARY: i64 = 8;
    // best[i][j]: best score with t[i] matched at name position j; from[i][j]: position of t[i-1]
    let mut best = vec![vec![NONE; len]; m];
    let mut from = vec![vec![usize::MAX; len]; m];
    for i in 0..m {
        // gap: max over k <= j-2 of best[i-1][k] minus one per skipped char
        let (mut gap, mut gap_at) = (NONE, usize::MAX);
        for j in 0..len {
            if i > 0 && j >= 2 {
                let cand = best[i - 1][j - 2] - 1;
                gap = if gap > NONE { gap - 1 } else { NONE };
                if cand > gap {
                    (gap, gap_at) = (cand, j - 2);
                }
            }
            if n.chars[j] != t[i] {
                continue;
            }
            let here = 1 + if n.boundary[j] { BOUNDARY } else { 0 };
            if i == 0 {
                best[i][j] = here - (j as i64).min(8) / 2;
                continue;
            }
            let (mut b, mut at) = (gap, gap_at);
            if j >= 1 && best[i - 1][j - 1] > NONE && best[i - 1][j - 1] + CONSECUTIVE >= b {
                (b, at) = (best[i - 1][j - 1] + CONSECUTIVE, j - 1);
            }
            if b > NONE {
                best[i][j] = b + here;
                from[i][j] = at;
            }
        }
    }
    let (end, score) = best[m - 1].iter().copied().enumerate().max_by_key(|(_, s)| *s)?;
    if score <= NONE {
        return None;
    }
    let mut hits = vec![0; m];
    let mut j = end;
    for i in (0..m).rev() {
        hits[i] = j;
        j = from[i][j];
    }
    // runs of consecutive letters that start mid-word
    let stray = hits.iter().enumerate().filter(|&(i, &p)| (i == 0 || hits[i - 1] + 1 != p) && !n.boundary[p]).count();
    if stray > 1 + m / 4 {
        return None;
    }
    Some((1000 + score.clamp(-999, 2999), hits))
}

/// Whole-name wildcard match: `*` any run of chars, `?` one char.
fn glob(name: &[char], pat: &[char]) -> bool {
    let (mut n, mut p) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        if p < pat.len() && (pat[p] == '?' || pat[p] == name[n]) {
            n += 1;
            p += 1;
        } else if p < pat.len() && pat[p] == '*' {
            star = Some((p, n));
            p += 1;
        } else if let Some((sp, sn)) = star {
            p = sp + 1;
            n = sn + 1;
            star = Some((sp, sn + 1));
        } else {
            return false;
        }
    }
    pat[p..].iter().all(|c| *c == '*')
}

/// The search bar of one pane.
pub struct SearchBox {
    pub input: gpui::Entity<TextInput>,
    _sub: gpui::Subscription,
}

impl Workspace {
    /// Ctrl+F: open (or focus) the search bar of the pane used last.
    pub fn open_search(&mut self, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        let side = if self.pane(side).is_none() { Side::Local } else { side };
        self.last_side = side;
        if let Some(b) = self.search.get(&side) {
            let input = b.input.clone();
            input.update(cx, |i, cx| i.select_all_text(cx));
            window.focus(&input.focus_handle(cx));
            cx.notify();
            return;
        }
        let initial = self.pane(side).map(|p| p.filter.clone()).unwrap_or_default();
        let input = cx.new(|cx| TextInput::new(cx, tr("Search this folder (name, *.ext)")).with_text(initial));
        input.update(cx, |i, cx| i.select_all_text(cx));
        let sub = cx.subscribe_in(&input, window, move |this, input, ev: &InputEvent, window, cx| match ev {
            InputEvent::Changed => {
                let q = input.read(cx).text();
                this.set_filter(side, q, cx);
            }
            InputEvent::Submit => this.pick_first_match(side, window, cx),
            InputEvent::Cancel => this.close_search(side, Some(window), cx),
        });
        window.focus(&input.focus_handle(cx));
        self.search.insert(side, SearchBox { input, _sub: sub });
        self.menu = None;
        cx.notify();
    }

    /// Hide the search bar and show every row again. With a window, focus goes back to the pane.
    pub fn close_search(&mut self, side: Side, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let had = self.search.remove(&side).is_some();
        if let Some(p) = self.pane_mut(side) {
            p.filter.clear();
        }
        if had && let Some(window) = window {
            window.focus(match side {
                Side::Local => &self.local_focus,
                Side::Remote => &self.remote_focus,
            });
        }
        cx.notify();
    }

    fn set_filter(&mut self, side: Side, query: String, cx: &mut Context<Self>) {
        let Some(p) = self.pane_mut(side) else { return };
        p.filter = query;
        // never act on rows the filter hides (e.g. Ctrl+A, then type, then Delete)
        let shown: std::collections::HashSet<String> = p.visible().iter().map(|e| e.name.clone()).collect();
        p.selected.retain(|n| shown.contains(n));
        cx.notify();
    }

    /// Enter in the search bar: select the best match and move to the list, so Enter opens it.
    fn pick_first_match(&mut self, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.pane_mut(side) else { return };
        if let Some(first) = p.visible().first().map(|e| e.name.clone()) {
            p.selected = [first.clone()].into();
            p.anchor = Some(first);
        }
        self.last_side = side;
        window.focus(match side {
            Side::Local => &self.local_focus,
            Side::Remote => &self.remote_focus,
        });
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn score(name: &str, q: &str) -> Option<i64> {
        find(name, q).map(|m| m.score)
    }

    #[test]
    fn empty_query_matches_all() {
        assert_eq!(find("a.txt", "  "), Some(Match { score: 0, ranges: vec![] }));
    }

    #[test]
    fn ranks_match_kinds() {
        let exact = score("config.json", "config.json").unwrap();
        let stem = score("config.json", "config").unwrap();
        let prefix = score("configuration.json", "config").unwrap();
        let word = score("app-config.json", "config").unwrap();
        let inside = score("myconfig.json", "config").unwrap();
        let scattered = score("cool-new-file.txt", "cnf").unwrap();
        assert!(exact > stem && stem > prefix && prefix > word && word > inside && inside > scattered);
    }

    #[test]
    fn ignores_case_and_accents() {
        assert!(score("Relatório Ação.PDF", "relatorio acao").is_some());
        assert!(score("CAFÉ.txt", "cafe").is_some());
        assert!(score("cafe.txt", "café").is_some());
    }

    #[test]
    fn every_word_must_match() {
        assert!(score("LandClaims-1.16.0-mc26.2.jar", "claims jar").is_some());
        assert!(score("LandClaims-1.16.0-mc26.2.jar", "claims zip").is_none());
    }

    #[test]
    fn word_starts_and_initials() {
        assert!(score("LandClaims-1.16.0.jar", "claims").unwrap() >= 5000);
        assert!(score("BedrockGen-Int.jar", "bgint").is_some());
        assert!(score("LandClaims.jar", "land-claims").is_some());
        // letters sprinkled mid-word are noise, not a match
        assert!(score("abcdefghijklmnop.txt", "bdfhjl").is_none());
    }

    #[test]
    fn wildcards() {
        assert!(score("WorldGuard.jar", "*.jar").is_some());
        assert!(score("WorldGuard.jar", "*.zip").is_none());
        assert!(score("log-01.txt", "log-??.txt").is_some());
        assert!(score("log-001.txt", "log-??.txt").is_none());
        assert!(score("Land.JAR", "land*").is_some());
    }

    #[test]
    fn highlight_ranges_are_bytes() {
        let m = find("Ação.txt", "cao").unwrap();
        assert_eq!(m.ranges, vec![1..6]);
        assert_eq!(&"Ação.txt"[1..6], "ção");
        let m = find("BedrockGen-Int.jar", "bgint").unwrap();
        assert_eq!(m.ranges, vec![0..1, 7..8, 11..14]);
    }

    #[test]
    fn filter_orders_by_score() {
        let e = |name: &str, dir: bool| Entry {
            name: name.into(),
            path: name.into(),
            is_dir: dir,
            is_symlink: false,
            size: 0,
            modified: None,
            permissions: None,
        };
        let entries = vec![e("myconfig.json", false), e("config", true), e("config.json", false), e("other.txt", false)];
        let names: Vec<&str> = filter(&entries, "config").iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["config", "config.json", "myconfig.json"]);
    }
}
