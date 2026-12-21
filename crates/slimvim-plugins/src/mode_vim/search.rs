/// Direction of literal buffer search (`/` vs `?`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchDirection {
    Forward,
    Backward,
}

impl SearchDirection {
    #[must_use]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Forward => Self::Backward,
            Self::Backward => Self::Forward,
        }
    }

    #[must_use]
    pub const fn prompt(self) -> &'static str {
        match self {
            Self::Forward => "/",
            Self::Backward => "?",
        }
    }
}

/// Last executed literal search pattern and direction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchQuery {
    pub pattern: String,
    pub direction: SearchDirection,
}

/// Find the `count`-th literal match starting from `from_byte` with wrap-around.
#[must_use]
pub fn find_next_match(
    text: &str,
    pattern: &str,
    from_byte: usize,
    direction: SearchDirection,
    count: usize,
) -> Option<usize> {
    if pattern.is_empty() || count == 0 {
        return None;
    }

    let matches: Vec<usize> = text.match_indices(pattern).map(|(idx, _)| idx).collect();
    if matches.is_empty() {
        return None;
    }

    let len = matches.len();
    let step = count.saturating_sub(1) % len;

    let base_idx = match direction {
        SearchDirection::Forward => matches
            .iter()
            .position(|&pos| pos > from_byte)
            .unwrap_or(0),
        SearchDirection::Backward => matches
            .iter()
            .rposition(|&pos| pos < from_byte)
            .unwrap_or(len.saturating_sub(1)),
    };

    let target_idx = match direction {
        SearchDirection::Forward => (base_idx + step) % len,
        SearchDirection::Backward => (base_idx + len - step) % len,
    };

    matches.get(target_idx).copied()
}
