use super::KeptKeys;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Bound {
    Open,
    Inclusive(String),
    Exclusive(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Span {
    pub(super) low: Bound,
    pub(super) high: Bound,
}

impl Span {
    pub(super) fn condition(&self) -> (String, Vec<&str>) {
        let mut terms = Vec::new();
        let mut values = Vec::new();
        for (bound, inclusive, exclusive) in [(&self.low, ">=", ">"), (&self.high, "<=", "<")] {
            match bound {
                Bound::Open => {}
                Bound::Inclusive(key) => {
                    terms.push(format!("key {inclusive} ?{}", values.len() + 1));
                    values.push(key.as_str());
                }
                Bound::Exclusive(key) => {
                    terms.push(format!("key {exclusive} ?{}", values.len() + 1));
                    values.push(key.as_str());
                }
            }
        }
        match terms.is_empty() {
            true => ("1".to_owned(), values),
            false => (terms.join(" AND "), values),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Piece<'a> {
    Below(&'a str),
    At(&'a str),
    Between(&'a str, &'a str),
    Above(&'a str),
}

impl KeptKeys {
    pub(super) fn unkept_spans(&self) -> Vec<Span> {
        let mut bounds: Vec<&str> = self
            .roots
            .0
            .iter()
            .chain(&self.inside.0)
            .flat_map(|(key, lower, upper)| [key.as_str(), lower.as_str(), upper.as_str()])
            .collect();
        if bounds.is_empty() {
            return vec![Span {
                low: Bound::Open,
                high: Bound::Open,
            }];
        }
        bounds.sort_unstable();
        bounds.dedup();
        let mut pieces = vec![Piece::Below(bounds[0])];
        for (at, &bound) in bounds.iter().enumerate() {
            pieces.push(Piece::At(bound));
            pieces.push(match bounds.get(at + 1) {
                Some(&next) => Piece::Between(bound, next),
                None => Piece::Above(bound),
            });
        }
        let mut spans = Vec::new();
        let mut start: Option<Piece<'_>> = None;
        let mut last: Option<Piece<'_>> = None;
        for piece in pieces {
            if self.keeps(piece) {
                if let (Some(first), Some(end)) = (start.take(), last) {
                    spans.push(span(first, end));
                }
            } else if start.is_none() {
                start = Some(piece);
            }
            last = Some(piece);
        }
        if let (Some(first), Some(end)) = (start, last) {
            spans.push(span(first, end));
        }
        spans
    }

    fn keeps(&self, piece: Piece<'_>) -> bool {
        let covers = |ranges: &[(String, String, String)]| {
            ranges.iter().any(|(key, lower, upper)| match piece {
                Piece::At(at) => at == key || (at >= lower.as_str() && at < upper.as_str()),
                Piece::Between(after, before) => {
                    after >= lower.as_str() && before <= upper.as_str()
                }
                Piece::Below(_) | Piece::Above(_) => false,
            })
        };
        covers(&self.roots.0) && !covers(&self.inside.0)
    }
}

fn span(first: Piece<'_>, end: Piece<'_>) -> Span {
    Span {
        low: match first {
            Piece::Below(_) => Bound::Open,
            Piece::At(at) => Bound::Inclusive(at.to_owned()),
            Piece::Between(after, _) | Piece::Above(after) => Bound::Exclusive(after.to_owned()),
        },
        high: match end {
            Piece::Above(_) => Bound::Open,
            Piece::At(at) => Bound::Inclusive(at.to_owned()),
            Piece::Between(_, before) | Piece::Below(before) => Bound::Exclusive(before.to_owned()),
        },
    }
}

#[cfg(test)]
mod tests;
