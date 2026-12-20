pub const MAX_LENGTH: usize = 100;
pub const DISPLAY_FLOOR: f64 = 1e-12;
const RESIDUE_ULPS: f64 = 4.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Separators {
    pub dot: bool,
    pub comma: bool,
}

impl Separators {
    fn join(&mut self, other: Separators) {
        self.dot |= other.dot;
        self.comma |= other.comma;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Evaluated {
    pub value: f64,
    pub separators: Separators,
}

pub fn evaluate(text: &str) -> Option<Evaluated> {
    if text.chars().count() > MAX_LENGTH {
        return None;
    }
    let mut parser = Parser {
        text,
        at: 0,
        separators: Separators::default(),
        operators: 0,
    };
    let value = parser.sum()?;
    let whole = parser.peek().is_none() && parser.operators > 0;
    whole.then_some(Evaluated {
        value,
        separators: parser.separators,
    })
}

pub fn number(text: &str) -> Option<(f64, Separators, &str)> {
    let bytes = text.as_bytes();
    let digits = |from: usize| {
        bytes[from..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count()
    };
    let mut end = digits(0);
    let mut separators = Separators::default();
    if let Some(&mark @ (b'.' | b',')) = bytes.get(end) {
        let fraction = digits(end + 1);
        if fraction > 0 {
            separators.dot = mark == b'.';
            separators.comma = mark == b',';
            end += 1 + fraction;
        }
    }
    if end == 0 {
        return None;
    }
    let value = text[..end].replace(',', ".").parse().ok()?;
    Some((value, separators, &text[end..]))
}

pub fn add(a: f64, b: f64) -> Option<f64> {
    let sum = finite(a + b)?;
    let residue = sum.abs() < DISPLAY_FLOOR
        && sum.abs() <= RESIDUE_ULPS * f64::EPSILON * a.abs().max(b.abs());
    Some(if residue { 0.0 } else { sum })
}

fn finite(value: f64) -> Option<f64> {
    value.is_finite().then_some(value)
}

struct Parser<'a> {
    text: &'a str,
    at: usize,
    separators: Separators,
    operators: usize,
}

impl Parser<'_> {
    fn peek(&mut self) -> Option<char> {
        let rest = &self.text[self.at..];
        let trimmed = rest.trim_start();
        self.at += rest.len() - trimmed.len();
        trimmed.chars().next()
    }

    fn take(&mut self, symbol: char) {
        self.at += symbol.len_utf8();
    }

    fn operator(&mut self, symbol: char) {
        self.take(symbol);
        self.operators += 1;
    }

    fn sum(&mut self) -> Option<f64> {
        let mut value = self.product()?;
        while let Some(symbol @ ('+' | '-')) = self.peek() {
            self.operator(symbol);
            let right = self.product()?;
            value = add(value, if symbol == '+' { right } else { -right })?;
        }
        Some(value)
    }

    fn product(&mut self) -> Option<f64> {
        let mut value = self.unary()?;
        loop {
            let divides = match self.peek() {
                Some(symbol @ ('*' | '×')) => {
                    self.operator(symbol);
                    false
                }
                Some(symbol @ ('/' | '÷')) => {
                    self.operator(symbol);
                    true
                }
                _ => return Some(value),
            };
            let right = self.unary()?;
            value = if divides {
                if right == 0.0 {
                    return None;
                }
                finite(value / right)?
            } else {
                finite(value * right)?
            };
        }
    }

    fn unary(&mut self) -> Option<f64> {
        match self.peek() {
            Some(symbol @ ('+' | '-')) => {
                self.take(symbol);
                let value = self.unary()?;
                Some(if symbol == '-' { -value } else { value })
            }
            _ => self.power(),
        }
    }

    fn power(&mut self) -> Option<f64> {
        let base = self.atom()?;
        if self.peek() != Some('^') {
            return Some(base);
        }
        self.operator('^');
        let exponent = self.unary()?;
        finite(base.powf(exponent))
    }

    fn atom(&mut self) -> Option<f64> {
        if self.peek()? == '(' {
            self.take('(');
            let value = self.sum()?;
            if self.peek()? != ')' {
                return None;
            }
            self.take(')');
            return Some(value);
        }
        let (value, separators, rest) = number(&self.text[self.at..])?;
        self.at = self.text.len() - rest.len();
        self.separators.join(separators);
        Some(value)
    }
}

#[cfg(test)]
mod tests;
