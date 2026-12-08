//! Addresses from a template with a range: file*.zip from 1 to 20.

/// More than this is almost certainly a typo in the range.
pub const MAX_ADDRESSES: usize = 10_000;

/// Why a template doesn't expand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchError {
    NoPlaceholder,
    BadRange,
    TooMany(usize),
}

impl std::fmt::Display for BatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoPlaceholder => write!(f, "Put a * where the number or letter goes."),
            Self::BadRange => write!(
                f,
                "From and To must both be numbers (like 1 and 16, or 01 and 16) or both \
                 single letters (like a and z)."
            ),
            Self::TooMany(n) => write!(f, "That makes {n} addresses; the most is {MAX_ADDRESSES}."),
        }
    }
}

/// The values a range stands for, as text. Numbers are zero-padded to the
/// longer bound when either bound is written with a leading zero (`01`-`16`
/// gives `01`, `02` and so on); `step` is at least 1; a range may count down
/// (`16`-`1`).
pub fn range(from: &str, to: &str, step: u32) -> Result<Vec<String>, BatchError> {
    let (from, to) = (from.trim(), to.trim());
    let step = u64::from(step.max(1));
    let digits = |s: &str| !s.is_empty() && s.len() <= 18 && s.bytes().all(|b| b.is_ascii_digit());
    let count = |a: u64, b: u64| a.abs_diff(b) / step + 1;
    if digits(from) && digits(to) {
        let (a, b) = (
            from.parse::<u64>().map_err(|_| BatchError::BadRange)?,
            to.parse::<u64>().map_err(|_| BatchError::BadRange)?,
        );
        let n = count(a, b);
        if n > MAX_ADDRESSES as u64 {
            return Err(BatchError::TooMany(
                usize::try_from(n).unwrap_or(usize::MAX),
            ));
        }
        let padded = |s: &str| s.len() > 1 && s.starts_with('0');
        let width = if padded(from) || padded(to) {
            from.len().max(to.len())
        } else {
            0
        };
        let down = a > b;
        return Ok((0..n)
            .map(|i| {
                let v = if down { a - i * step } else { a + i * step };
                format!("{v:0width$}")
            })
            .collect());
    }
    let letter = |s: &str| {
        let mut c = s.chars();
        match (c.next(), c.next()) {
            (Some(ch), None) if ch.is_ascii_alphabetic() => Some(ch),
            _ => None,
        }
    };
    if let (Some(a), Some(b)) = (letter(from), letter(to))
        && a.is_ascii_lowercase() == b.is_ascii_lowercase()
    {
        let (a, b) = (a as u8, b as u8);
        let n = count(u64::from(a), u64::from(b));
        let down = a > b;
        return Ok((0..n)
            .map(|i| {
                let i = i * step;
                let v = if down {
                    u64::from(a) - i
                } else {
                    u64::from(a) + i
                };
                char::from(u8::try_from(v).unwrap_or(b'?')).to_string()
            })
            .collect());
    }
    Err(BatchError::BadRange)
}

/// The addresses a template makes: every `*` replaced by each value of the range.
pub fn expand(template: &str, from: &str, to: &str, step: u32) -> Result<Vec<String>, BatchError> {
    let t = template.trim();
    if !t.contains('*') {
        return Err(BatchError::NoPlaceholder);
    }
    Ok(range(from, to, step)?
        .into_iter()
        .map(|v| t.replace('*', &v))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_pad_when_written_with_a_leading_zero() {
        assert_eq!(range("1", "3", 1).unwrap(), ["1", "2", "3"]);
        assert_eq!(range("01", "3", 1).unwrap(), ["01", "02", "03"]);
        assert_eq!(range("8", "010", 1).unwrap(), ["008", "009", "010"]);
        assert_eq!(range("001", "100", 1).unwrap().len(), 100);
        assert_eq!(
            range("0", "2", 1).unwrap(),
            ["0", "1", "2"],
            "a lone 0 isn't padding"
        );
    }

    #[test]
    fn steps_and_counting_down() {
        assert_eq!(range("0", "10", 5).unwrap(), ["0", "5", "10"]);
        assert_eq!(range("0", "9", 5).unwrap(), ["0", "5"]);
        assert_eq!(range("3", "1", 1).unwrap(), ["3", "2", "1"]);
        assert_eq!(range("5", "5", 1).unwrap(), ["5"]);
    }

    #[test]
    fn letters_keep_their_case() {
        assert_eq!(range("a", "c", 1).unwrap(), ["a", "b", "c"]);
        assert_eq!(range("X", "Z", 1).unwrap(), ["X", "Y", "Z"]);
        assert_eq!(range("z", "x", 1).unwrap(), ["z", "y", "x"]);
        assert_eq!(range("a", "Z", 1), Err(BatchError::BadRange));
        assert_eq!(range("a", "3", 1), Err(BatchError::BadRange));
        assert_eq!(range("ab", "c", 1), Err(BatchError::BadRange));
        assert_eq!(range("", "3", 1), Err(BatchError::BadRange));
    }

    #[test]
    fn templates_expand_every_star() {
        assert_eq!(
            expand("http://h/f.part*.rar", "01", "03", 1).unwrap(),
            [
                "http://h/f.part01.rar",
                "http://h/f.part02.rar",
                "http://h/f.part03.rar"
            ]
        );
        assert_eq!(
            expand("http://h/s*/e*.mp4", "1", "2", 1).unwrap(),
            ["http://h/s1/e1.mp4", "http://h/s2/e2.mp4"]
        );
        assert_eq!(
            expand("http://h/f.zip", "1", "2", 1),
            Err(BatchError::NoPlaceholder)
        );
    }

    #[test]
    fn huge_ranges_are_refused() {
        assert!(matches!(
            range("1", "99999999", 1),
            Err(BatchError::TooMany(99_999_999))
        ));
        assert_eq!(range("1", "10000", 1).unwrap().len(), MAX_ADDRESSES);
    }
}
