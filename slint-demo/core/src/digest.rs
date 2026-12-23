//! HTTP digest authentication (RFC 7616), for the WebDAV servers that ask for it.

use crate::config::random_hex;
use sha2::{Digest as _, Sha256};
use std::{collections::HashMap, io};

pub(crate) struct Challenge {
    fields: HashMap<String, String>,
    count: u32,
}

/// The fields of a `Digest` challenge in a WWW-Authenticate header, whatever else is in it.
fn fields(header: &str) -> Option<HashMap<String, String>> {
    let lower = header.to_ascii_lowercase();
    let start = lower.match_indices("digest ").map(|(i, _)| i).find(|i| *i == 0 || matches!(lower.as_bytes()[i - 1], b' ' | b','))?;
    let mut rest = header.get(start + 7..)?;
    let mut found = HashMap::new();
    while let Some((key, after)) = rest.split_once('=') {
        let key = key.trim_matches([' ', ',', '\t']).to_ascii_lowercase();
        if key.contains(' ') {
            break; // the next scheme
        }
        let value;
        if let Some(quoted) = after.strip_prefix('"') {
            let mut text = String::new();
            let mut chars = quoted.char_indices();
            let mut end = quoted.len();
            while let Some((i, c)) = chars.next() {
                match c {
                    '\\' => text.extend(chars.next().map(|c| c.1)),
                    '"' => {
                        end = i + 1;
                        break;
                    }
                    c => text.push(c),
                }
            }
            (value, rest) = (text, &quoted[end..]);
        } else {
            let end = after.find(',').unwrap_or(after.len());
            (value, rest) = (after[..end].trim().to_owned(), &after[end..]);
        }
        found.entry(key).or_insert(value);
    }
    Some(found)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn quoted(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

impl Challenge {
    /// `None` if this is not a challenge that can be answered.
    pub fn new(header: &str) -> Option<Self> {
        let fields = fields(header)?;
        let get = |key: &str| fields.get(key).map(String::as_str).unwrap_or_default();
        let known = ["", "md5", "md5-sess", "sha-256", "sha-256-sess"].contains(&get("algorithm").to_ascii_lowercase().as_str());
        let qop = get("qop");
        let auth = qop.is_empty() || qop.split(',').any(|q| q.trim().eq_ignore_ascii_case("auth"));
        (known && auth && !get("nonce").is_empty()).then_some(Self { fields, count: 0 })
    }

    pub fn answer(&mut self, method: &str, uri: &str, user: &str, password: &str) -> io::Result<String> {
        self.count += 1;
        Ok(self.answer_with(method, uri, user, password, &random_hex::<8>()?))
    }

    fn answer_with(&self, method: &str, uri: &str, user: &str, password: &str, cnonce: &str) -> String {
        let get = |key: &str| self.fields.get(key).map(String::as_str).unwrap_or_default();
        let (realm, nonce, algorithm) = (get("realm"), get("nonce"), get("algorithm"));
        let kind = algorithm.to_ascii_lowercase();
        let hash = |text: String| if kind.starts_with("sha-256") { hex(&Sha256::digest(text)) } else { hex(&md5(text.as_bytes())) };
        let mut secret = hash(format!("{user}:{realm}:{password}"));
        if kind.ends_with("-sess") {
            secret = hash(format!("{secret}:{nonce}:{cnonce}"));
        }
        let request = hash(format!("{method}:{uri}"));
        let count = format!("{:08x}", self.count);
        let with_qop = !get("qop").is_empty();
        let response = if with_qop {
            hash(format!("{secret}:{nonce}:{count}:{cnonce}:auth:{request}"))
        } else {
            hash(format!("{secret}:{nonce}:{request}"))
        };
        let mut out = format!(
            "Digest username=\"{}\", realm=\"{}\", nonce=\"{}\", uri=\"{uri}\", response=\"{response}\"",
            quoted(user),
            quoted(realm),
            quoted(nonce)
        );
        if !algorithm.is_empty() {
            out += &format!(", algorithm={algorithm}");
        }
        if let Some(opaque) = self.fields.get("opaque") {
            out += &format!(", opaque=\"{}\"", quoted(opaque));
        }
        if with_qop {
            out += &format!(", qop=auth, nc={count}");
        }
        if with_qop || kind.ends_with("-sess") {
            out += &format!(", cnonce=\"{cnonce}\"");
        }
        out
    }
}

/// RFC 1321. Only for answering such servers.
fn md5(data: &[u8]) -> [u8; 16] {
    const SHIFTS: [[u32; 4]; 4] = [[7, 12, 17, 22], [5, 9, 14, 20], [4, 11, 16, 23], [6, 10, 15, 21]];
    let mut state = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    let mut padded = data.to_vec();
    padded.push(0x80);
    let end = (data.len() / 64 + if data.len() % 64 >= 56 { 2 } else { 1 }) * 64;
    padded.resize(end - 8, 0);
    padded.extend((data.len() as u64).wrapping_mul(8).to_le_bytes());
    for block in padded.chunks_exact(64) {
        let words: Vec<u32> = block.chunks_exact(4).map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]])).collect();
        let [mut a, mut b, mut c, mut d] = state;
        for i in 0..64 {
            let (mix, word) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let constant = (((i + 1) as f64).sin().abs() * 4294967296.) as u32;
            let sum = a.wrapping_add(mix).wrapping_add(constant).wrapping_add(words[word]);
            (a, d, c) = (d, c, b);
            b = b.wrapping_add(sum.rotate_left(SHIFTS[i / 16][i % 4]));
        }
        for (s, v) in state.iter_mut().zip([a, b, c, d]) {
            *s = s.wrapping_add(v);
        }
    }
    let mut out = [0; 16];
    out.chunks_exact_mut(4).zip(state).for_each(|(o, s)| o.copy_from_slice(&s.to_le_bytes()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_of_known_texts() {
        assert_eq!(hex(&md5(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex(&md5(b"abc")), "900150983cd24fb0d6963f7d28e17f72");
        let digits = "1234567890".repeat(8);
        assert_eq!(hex(&md5(digits.as_bytes())), "57edf4a22be3c955ac49da2e2107b67a");
        // Around the length where the padding needs another block.
        assert_eq!(hex(&md5(&[b'a'; 56])), "3b0c8ac703f828b04c6c197006d17218");
        assert_eq!(hex(&md5(&[b'a'; 64])), "014842d480b571495a4a0363793f7367");
    }

    #[test]
    fn answers_of_the_standard() {
        let header = r#"Basic realm="x", Digest realm="http-auth@example.org", qop="auth, auth-int", algorithm=MD5, nonce="7ypf/xlj9XXwfDPEoM4URrv/xwf94BcCAzFZH4GiTo0v", opaque="FQhe/qaU925kfnzjCev0ciny7QMkPqMAFRtzCUYo5tdS""#;
        let answer = |header: &str| {
            let mut c = Challenge::new(header).unwrap();
            c.count = 1;
            c.answer_with("GET", "/dir/index.html", "Mufasa", "Circle of Life", "f2/wE4q74E6zIJEtWaHKaf5wv/H5QzzpXusqGemxURZJ")
        };
        let md5 = answer(header);
        assert!(md5.contains(r#"response="8ca523f5e9506fed4657c9700eebdbec""#), "{md5}");
        assert!(md5.contains("qop=auth, nc=00000001") && md5.contains("opaque=\"FQhe/"));
        let sha = answer(&header.replace("MD5", "SHA-256"));
        assert!(sha.contains(r#"response="753927fa0e85d155564e2e272a28d1802ca10daf4496794697cf8db5856cb6c1""#), "{sha}");
        assert!(Challenge::new("Basic realm=\"digest x\"").is_none());
        assert!(Challenge::new("Digest realm=\"x\", nonce=\"\"").is_none());
    }
}