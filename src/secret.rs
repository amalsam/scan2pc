//! Unguessable values used for pairing and for recognising a paired phone.

use std::fmt;

const BYTES: usize = 24;

/// 192 random bits, written as hex so they fit in a URL.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Secret(String);

impl Secret {
    /// Creates a new random secret.
    ///
    /// # Panics
    /// If the operating system cannot supply random bytes. Carrying on without
    /// them would make pairing guessable.
    #[must_use]
    pub fn random() -> Self {
        let mut bytes = [0_u8; BYTES];
        getrandom::fill(&mut bytes).expect("the operating system must supply random bytes");
        let mut text = String::with_capacity(BYTES * 2);
        for byte in bytes {
            for nibble in [byte >> 4, byte & 0xf] {
                text.push(char::from_digit(u32::from(nibble), 16).expect("a nibble is one digit"));
            }
        }
        Self(text)
    }

    /// Compares without stopping at the first difference.
    #[must_use]
    pub fn matches(&self, candidate: &str) -> bool {
        self.0.len() == candidate.len()
            && self
                .0
                .bytes()
                .zip(candidate.bytes())
                .fold(0, |diff, (a, b)| diff | (a ^ b))
                == 0
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Keeps secrets out of logs.
impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(..)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_unique_and_only_match_themselves() {
        let (a, b) = (Secret::random(), Secret::random());
        assert_eq!(a.as_str().len(), BYTES * 2);
        assert!(a.matches(a.as_str()));
        assert!(!a.matches(b.as_str()));
        assert!(!a.matches(""));
        assert_eq!(format!("{a:?}"), "Secret(..)");
    }
}
