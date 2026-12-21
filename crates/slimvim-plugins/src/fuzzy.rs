//! Panic-free multi-term fuzzy path matcher with DP alignment and greedy fallback.

const DP_CELL_BUDGET: usize = 16_384;

fn is_word_boundary(prev: Option<char>, curr: char) -> bool {
    match prev {
        None => true,
        Some('/' | '\\' | '_' | '-' | '.' | ' ') => true,
        Some(p) => p.is_ascii_lowercase() && curr.is_ascii_uppercase(),
    }
}

fn char_score(
    path_chars: &[char],
    idx: usize,
    query_char: char,
    filename_start: usize,
    consecutive: bool,
) -> i64 {
    let mut score = 1_i64;
    if consecutive {
        score = score.saturating_add(10);
    }
    let prev = idx.checked_sub(1).and_then(|p| path_chars.get(p).copied());
    let curr = path_chars.get(idx).copied().unwrap_or('\0');
    if is_word_boundary(prev, curr) {
        score = score.saturating_add(8);
    }
    if idx >= filename_start {
        score = score.saturating_add(6);
    }
    if curr == query_char {
        score = score.saturating_add(2);
    }
    score
}

fn lowercase_chars(chars: &[char]) -> Vec<char> {
    chars
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect()
}

/// Pre-split candidate path buffers for repeated fuzzy matching.
#[derive(Debug, Clone)]
pub struct PreparedCandidate {
    pub path_chars: Vec<char>,
    pub path_lower: Vec<char>,
    pub filename_start: usize,
}

impl PreparedCandidate {
    #[must_use]
    pub fn new(path: &str) -> Self {
        let (path_chars, path_lower, filename_start) = prepare_path_chars(path);
        Self {
            path_chars,
            path_lower,
            filename_start,
        }
    }

    #[must_use]
    pub fn match_query(
        &self,
        query: &PreparedQuery,
        scratch: &mut FuzzyScratch,
    ) -> Option<(i64, Vec<usize>)> {
        fuzzy_match_prepared(
            query,
            &self.path_chars,
            &self.path_lower,
            self.filename_start,
            scratch,
        )
    }
}

/// Split `path` into `(path_chars, path_lower, filename_start)` for fuzzy matching.
#[must_use]
pub fn prepare_path_chars(path: &str) -> (Vec<char>, Vec<char>, usize) {
    let path_chars: Vec<char> = path.chars().collect();
    let path_lower = lowercase_chars(&path_chars);
    let filename_start = path_chars
        .iter()
        .rposition(|&c| c == '/' || c == '\\')
        .map_or(0, |idx| idx.saturating_add(1));
    (path_chars, path_lower, filename_start)
}

#[derive(Debug, Clone)]
struct PreparedTerm {
    q_chars: Vec<char>,
    q_lower: Vec<char>,
}

/// Pre-tokenized and lowercased whitespace-delimited fuzzy query.
#[derive(Debug, Clone, Default)]
pub struct PreparedQuery {
    terms: Vec<PreparedTerm>,
}

impl PreparedQuery {
    #[must_use]
    pub fn new(query: &str) -> Self {
        let terms = query
            .split_whitespace()
            .filter(|t| !t.is_empty())
            .map(|term| {
                let q_chars: Vec<char> = term.chars().collect();
                let q_lower = lowercase_chars(&q_chars);
                PreparedTerm { q_chars, q_lower }
            })
            .collect();
        Self { terms }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }
}

/// Reusable scratch buffers for zero-allocation repeated fuzzy scoring.
#[derive(Debug, Default)]
pub struct FuzzyScratch {
    match_score: Vec<i64>,
    back_ptr: Vec<usize>,
    term_positions: Vec<usize>,
    all_positions: Vec<usize>,
}

fn match_term_greedy(
    term: &PreparedTerm,
    path_chars: &[char],
    path_lower: &[char],
    filename_start: usize,
    scratch: &mut FuzzyScratch,
) -> Option<i64> {
    let m = term.q_chars.len();
    let mut qi = 0_usize;
    let mut score = 0_i64;
    let mut last_match: Option<usize> = None;

    for (pi, &pl) in path_lower.iter().enumerate() {
        let target_lower = term.q_lower.get(qi).copied()?;
        let target_raw = term.q_chars.get(qi).copied()?;
        if pl == target_lower {
            let consecutive = last_match.is_some_and(|prev| prev.saturating_add(1) == pi);
            if let Some(prev) = last_match {
                let gap = pi.saturating_sub(prev).saturating_sub(1);
                score = score.saturating_sub(i64::try_from(gap).unwrap_or(i64::MAX));
            }
            score = score.saturating_add(char_score(
                path_chars,
                pi,
                target_raw,
                filename_start,
                consecutive,
            ));
            scratch.term_positions.push(pi);
            last_match = Some(pi);
            qi = qi.saturating_add(1);
            if qi == m {
                return Some(score);
            }
        }
    }
    None
}

fn match_term_dp(
    term: &PreparedTerm,
    path_chars: &[char],
    path_lower: &[char],
    filename_start: usize,
    scratch: &mut FuzzyScratch,
) -> Option<i64> {
    scratch.term_positions.clear();
    let m = term.q_chars.len();
    if m == 0 {
        return Some(0);
    }
    let n = path_chars.len();
    if m > n {
        return None;
    }

    if m.saturating_mul(n) > DP_CELL_BUDGET {
        return match_term_greedy(term, path_chars, path_lower, filename_start, scratch);
    }

    const NEG_INF: i64 = i64::MIN / 4;
    let total = m.saturating_mul(n);
    scratch.match_score.clear();
    scratch.match_score.resize(total, NEG_INF);
    scratch.back_ptr.clear();
    scratch.back_ptr.resize(total, usize::MAX);

    let first_lower = term.q_lower.first().copied()?;
    let first_raw = term.q_chars.first().copied()?;
    for (j, &pl) in path_lower.iter().enumerate().take(n) {
        if pl == first_lower
            && let Some(cell) = scratch.match_score.get_mut(j)
        {
            let pos_penalty = i64::try_from(j).unwrap_or(i64::MAX) / 4;
            *cell = char_score(path_chars, j, first_raw, filename_start, false)
                .saturating_sub(pos_penalty);
        }
    }

    for i in 1..m {
        let prev_row = i.saturating_sub(1).saturating_mul(n);
        let cur_row = i.saturating_mul(n);
        let q_lower = term.q_lower.get(i).copied()?;
        let q_raw = term.q_chars.get(i).copied()?;
        let mut best_prev_score = NEG_INF;
        let mut best_prev_idx = usize::MAX;

        for (j, &pl) in path_lower.iter().enumerate().take(n).skip(i) {
            let prev_j = j.saturating_sub(1);
            let prev_score = scratch
                .match_score
                .get(prev_row.saturating_add(prev_j))
                .copied()
                .unwrap_or(NEG_INF);

            if prev_score > NEG_INF / 2 {
                if best_prev_idx != usize::MAX {
                    best_prev_score = best_prev_score.saturating_sub(1);
                }
                if prev_score > best_prev_score {
                    best_prev_score = prev_score;
                    best_prev_idx = prev_j;
                }
            } else if best_prev_idx != usize::MAX {
                best_prev_score = best_prev_score.saturating_sub(1);
            }

            if pl != q_lower || best_prev_idx == usize::MAX {
                continue;
            }

            let consec_score = if prev_score > NEG_INF / 2 {
                Some(
                    prev_score.saturating_add(char_score(
                        path_chars,
                        j,
                        q_raw,
                        filename_start,
                        true,
                    )),
                )
            } else {
                None
            };
            let gap_score = best_prev_score.saturating_add(char_score(
                path_chars,
                j,
                q_raw,
                filename_start,
                best_prev_idx == prev_j,
            ));

            let cell_idx = cur_row.saturating_add(j);
            if let Some(cs) = consec_score
                && cs >= gap_score
            {
                if let Some(cell) = scratch.match_score.get_mut(cell_idx) {
                    *cell = cs;
                }
                if let Some(bp) = scratch.back_ptr.get_mut(cell_idx) {
                    *bp = prev_j;
                }
                continue;
            }
            if let Some(cell) = scratch.match_score.get_mut(cell_idx) {
                *cell = gap_score;
            }
            if let Some(bp) = scratch.back_ptr.get_mut(cell_idx) {
                *bp = best_prev_idx;
            }
        }
    }

    let last_row = m.saturating_sub(1).saturating_mul(n);
    let last_slice = scratch
        .match_score
        .get(last_row..last_row.saturating_add(n))?;
    let (best_end_j, &best_total) = last_slice.iter().enumerate().max_by_key(|&(_, s)| *s)?;
    if best_total <= NEG_INF / 2 {
        return None;
    }

    scratch.term_positions.resize(m, 0);
    let mut cur_j = best_end_j;
    for i in (0..m).rev() {
        if let Some(pos) = scratch.term_positions.get_mut(i) {
            *pos = cur_j;
        }
        if i > 0 {
            cur_j = scratch
                .back_ptr
                .get(i.saturating_mul(n).saturating_add(cur_j))
                .copied()
                .unwrap_or(usize::MAX);
            if cur_j == usize::MAX {
                return None;
            }
        }
    }
    Some(best_total)
}

/// Scores a pre-split candidate path against a `PreparedQuery`.
#[must_use]
pub fn fuzzy_match_prepared(
    query: &PreparedQuery,
    path_chars: &[char],
    path_lower: &[char],
    filename_start: usize,
    scratch: &mut FuzzyScratch,
) -> Option<(i64, Vec<usize>)> {
    if query.terms.is_empty() {
        return Some((0, Vec::new()));
    }

    let mut total_score = 0_i64;
    scratch.all_positions.clear();
    for term in &query.terms {
        let score = match_term_dp(term, path_chars, path_lower, filename_start, scratch)?;
        total_score = total_score.saturating_add(score);
        scratch.all_positions.extend_from_slice(&scratch.term_positions);
    }
    scratch.all_positions.sort_unstable();
    scratch.all_positions.dedup();
    Some((total_score, scratch.all_positions.clone()))
}

/// Convenience wrapper for scoring a single `rel_path` string against `query`.
#[must_use]
pub fn fuzzy_match_path(query: &str, rel_path: &str) -> Option<(i64, Vec<usize>)> {
    let prepared = PreparedQuery::new(query);
    if prepared.terms.is_empty() {
        return Some((0, Vec::new()));
    }

    let candidate = PreparedCandidate::new(rel_path);
    let mut scratch = FuzzyScratch::default();
    candidate.match_query(&prepared, &mut scratch)
}
