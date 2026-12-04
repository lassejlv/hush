//! Finds sensitive spans in a line of recognised text.

use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Email,
    Phone,
    Card,
    Iban,
    Cpr,
    Ssn,
    Ip,
    Secret,
    Password,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Email => "Email",
            Kind::Phone => "Phone",
            Kind::Card => "Card number",
            Kind::Iban => "IBAN",
            Kind::Cpr => "CPR number",
            Kind::Ssn => "SSN",
            Kind::Ip => "IP address",
            Kind::Secret => "Key or token",
            Kind::Password => "Password",
        }
    }

    /// What a list shows of a match: enough to recognise it, never the part that matters.
    pub fn preview(self, text: &str) -> String {
        const DOTS: &str = "••••";
        let text = text.trim();
        match self {
            Kind::Email => match text.split_once('@') {
                Some((user, domain)) => {
                    let first = user.chars().next().map(String::from).unwrap_or_default();
                    format!("{first}{DOTS}@{}", domain.trim())
                }
                None => DOTS.into(),
            },
            Kind::Card => {
                let d = digits(text);
                let last: String = d[d.len().saturating_sub(4)..]
                    .iter()
                    .filter_map(|n| char::from_digit(*n, 10))
                    .collect();
                format!("{DOTS} {last}")
            }
            Kind::Phone | Kind::Ssn => mask(text, |i, n| i + 4 >= n),
            Kind::Iban => mask(text, |i, n| i < 4 || i + 2 >= n),
            Kind::Cpr => mask(text, |i, _| i < 6),
            Kind::Ip => {
                let parts: Vec<&str> = text.split('.').collect();
                parts
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        if i < 2 {
                            (*p).to_string()
                        } else {
                            "•".repeat(p.len())
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(".")
            }
            Kind::Secret => format!("{}{DOTS}", text.chars().take(3).collect::<String>()),
            Kind::Password => "••••••".into(),
        }
    }
}

/// `text` with each letter and digit not kept by `keep(index, count)` turned into a dot.
fn mask(text: &str, keep: impl Fn(usize, usize) -> bool) -> String {
    let n = text.chars().filter(char::is_ascii_alphanumeric).count();
    let mut i = 0;
    text.chars()
        .map(|c| {
            if !c.is_ascii_alphanumeric() {
                return c;
            }
            i += 1;
            if keep(i - 1, n) { c } else { '•' }
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub kind: Kind,
    pub range: Range<usize>,
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

static JWT: LazyLock<Regex> =
    LazyLock::new(|| re(r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}"));
static KEY: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\b(?:sk-(?:proj-|ant-)?[A-Za-z0-9_-]{16,}|[spr]k_(?:live|test)_[A-Za-z0-9]{16,}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|glpat-[A-Za-z0-9_-]{20,}|A[KS]IA[0-9A-Z]{16}|xox[abprs]-[A-Za-z0-9-]{10,}|AIza[0-9A-Za-z_-]{30,}|hf_[A-Za-z0-9]{30,}|npm_[A-Za-z0-9]{30,})",
    )
});
static TOKEN: LazyLock<Regex> = LazyLock::new(|| re(r"[A-Za-z0-9_+/=-]{24,}"));
static PASSWORD: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(?:password|passwd|pwd|passcode|pin|secret|token|api[ _-]?key|adgangskode|kodeord)\b\s*[:=]\s*(\S+)",
    )
});
static EMAIL: LazyLock<Regex> =
    LazyLock::new(|| re(r"[A-Za-z0-9._%+-]+ ?@ ?(?:[A-Za-z0-9-]+\.{1,2})+[A-Za-z]{2,}"));
static IBAN: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b[A-Z]{2}\d{2}(?: ?[A-Z0-9]{4}){2,7}(?: ?[A-Z0-9]{1,3})?\b"));
static CARD: LazyLock<Regex> = LazyLock::new(|| re(r"\b(?:\d[ -]?){12,18}\d\b"));
static CPR: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b(?:0[1-9]|[12]\d|3[01])(?:0[1-9]|1[0-2])\d{2}[- ]?\d{4}\b"));
static SSN: LazyLock<Regex> = LazyLock::new(|| re(r"\b\d{3}-\d{2}-\d{4}\b"));
static IP: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)\b"));
static PHONE: LazyLock<Regex> = LazyLock::new(|| re(r"(?:\+\d|\(\d|\b\d)[\d ().-]{6,}\d\b"));
static DATE: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(?:\d{4}[-./]\d{1,2}[-./]\d{1,2}|\d{1,2}[-./]\d{1,2}[-./]\d{4})$"));

/// A pattern, the kind it finds and the check a match must pass.
type Rule = (&'static LazyLock<Regex>, Kind, fn(&str) -> bool);

fn digits(s: &str) -> Vec<u32> {
    s.chars().filter_map(|c| c.to_digit(10)).collect()
}

fn luhn(s: &str) -> bool {
    let d = digits(s);
    let sum: u32 = d
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &n)| {
            if i % 2 == 1 {
                if n * 2 > 9 { n * 2 - 9 } else { n * 2 }
            } else {
                n
            }
        })
        .sum();
    (13..=19).contains(&d.len()) && sum.is_multiple_of(10)
}

fn iban(s: &str) -> bool {
    let compact: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if !(15..=34).contains(&compact.len()) {
        return false;
    }
    let (head, tail) = compact.split_at(4);
    let mut rem = 0u32;
    for c in tail.chars().chain(head.chars()) {
        let v = match c.to_digit(36) {
            Some(v) => v,
            None => return false,
        };
        rem = if v < 10 {
            (rem * 10 + v) % 97
        } else {
            (rem * 100 + v) % 97
        };
    }
    rem == 1
}

fn looks_like_token(s: &str) -> bool {
    let has = |f: fn(&char) -> bool| s.chars().any(|c| f(&c));
    has(char::is_ascii_digit) && has(char::is_ascii_lowercase) && has(char::is_ascii_uppercase)
}

fn phone(s: &str) -> bool {
    let n = digits(s).len();
    (8..=15).contains(&n) && !DATE.is_match(s.trim())
}

/// Every sensitive span in `text`, most specific kind first, never overlapping.
pub fn scan(text: &str) -> Vec<Hit> {
    let mut hits: Vec<Hit> = Vec::new();
    let take = |kind: Kind, range: Range<usize>, hits: &mut Vec<Hit>| {
        if range.is_empty()
            || hits
                .iter()
                .any(|h| h.range.start < range.end && range.start < h.range.end)
        {
            return;
        }
        hits.push(Hit { kind, range });
    };
    let plain: [Rule; 9] = [
        (&JWT, Kind::Secret, |_| true),
        (&KEY, Kind::Secret, |_| true),
        (&EMAIL, Kind::Email, |_| true),
        (&IBAN, Kind::Iban, iban),
        (&CARD, Kind::Card, luhn),
        (&CPR, Kind::Cpr, |_| true),
        (&SSN, Kind::Ssn, |_| true),
        (&IP, Kind::Ip, |_| true),
        (&TOKEN, Kind::Secret, looks_like_token),
    ];
    for (pattern, kind, valid) in plain {
        for m in pattern.find_iter(text) {
            if valid(m.as_str()) {
                take(kind, m.range(), &mut hits);
            }
        }
    }
    for c in PASSWORD.captures_iter(text) {
        if let Some(value) = c.get(1) {
            take(Kind::Password, value.range(), &mut hits);
        }
    }
    for m in PHONE.find_iter(text) {
        if phone(m.as_str()) {
            let s = m.as_str();
            let trimmed = s.trim_end_matches([' ', '.', '-', '(']);
            take(Kind::Phone, m.start()..m.start() + trimmed.len(), &mut hits);
        }
    }
    hits.sort_by_key(|h| h.range.start);
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Vec<(Kind, &str)> {
        scan(text)
            .into_iter()
            .map(|h| (h.kind, &text[h.range]))
            .collect()
    }

    #[test]
    fn previews_keep_only_what_recognises_a_match() {
        let cases = [
            (Kind::Email, "lasse@vestergaard.dk", "l••••@vestergaard.dk"),
            (Kind::Card, "4242 4242 4242 4242", "•••• 4242"),
            (Kind::Phone, "+45 28 91 44 07", "+•• •• •• 44 07"),
            (
                Kind::Iban,
                "DK50 0040 0440 1162 43",
                "DK50 •••• •••• •••• 43",
            ),
            (Kind::Cpr, "010190-1234", "010190-••••"),
            (Kind::Ip, "192.168.1.42", "192.168.•.••"),
            (Kind::Secret, "sk-proj-abcdefghijklmnop", "sk-••••"),
            (Kind::Password, "hunter2", "••••••"),
        ];
        for (kind, text, preview) in cases {
            assert_eq!(kind.preview(text), preview, "{kind:?}");
        }
    }

    #[test]
    fn emails() {
        assert_eq!(
            found("Contact lasse@example.com today"),
            [(Kind::Email, "lasse@example.com")]
        );
        assert_eq!(
            found("From: Jane Doe <jane.doe+news@mail.co.uk>"),
            [(Kind::Email, "jane.doe+news@mail.co.uk")]
        );
        assert_eq!(
            found("ocr split john @ acme.io here"),
            [(Kind::Email, "john @ acme.io")]
        );
        assert_eq!(
            found("<lasse@vestergaard..dk>"),
            [(Kind::Email, "lasse@vestergaard..dk")],
            "OCR doubles a dot"
        );
    }

    #[test]
    fn phones() {
        assert_eq!(
            found("Tlf: +45 12 34 56 78"),
            [(Kind::Phone, "+45 12 34 56 78")]
        );
        assert_eq!(
            found("Call (555) 123-4567 now"),
            [(Kind::Phone, "(555) 123-4567")]
        );
        assert!(found("Released 2026-12-03 at noon").is_empty());
        assert!(found("Version 1.2 has 3 bugs").is_empty());
    }

    #[test]
    fn cards_need_luhn() {
        assert_eq!(
            found("Visa 4242 4242 4242 4242 exp 12/28"),
            [(Kind::Card, "4242 4242 4242 4242")]
        );
        assert!(found("Card 4242 4242 4242 4241").is_empty());
    }

    #[test]
    fn iban_and_cpr() {
        assert_eq!(
            found("IBAN DK50 0040 0440 1162 43"),
            [(Kind::Iban, "DK50 0040 0440 1162 43")]
        );
        assert_eq!(found("CPR: 010190-1234"), [(Kind::Cpr, "010190-1234")]);
        assert_eq!(found("SSN 123-45-6789"), [(Kind::Ssn, "123-45-6789")]);
    }

    #[test]
    fn secrets() {
        assert_eq!(
            found("OPENAI_API_KEY=sk-proj-AbCdEf1234567890XyZ"),
            [(Kind::Secret, "sk-proj-AbCdEf1234567890XyZ")]
        );
        assert_eq!(
            found("token ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4"),
            [(Kind::Secret, "ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4")]
        );
        assert_eq!(found("password: hunter2!"), [(Kind::Password, "hunter2!")]);
        assert_eq!(
            found("Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N"),
            [(
                Kind::Secret,
                "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N"
            )]
        );
        assert!(found("commit 3f9a1c0d2b7e4f6a8c9d0e1f2a3b4c5d6e7f8a9b").is_empty());
    }

    #[test]
    fn ip_addresses() {
        assert_eq!(found("ssh root@10.0.12.255"), [(Kind::Ip, "10.0.12.255")]);
    }

    #[test]
    fn plain_text_is_left_alone() {
        assert!(found("The quick brown fox jumps over the lazy dog").is_empty());
        assert!(found("Meeting at 14:30 in room 4").is_empty());
    }
}
