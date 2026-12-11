use base64::Engine;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use hmac::Hmac;
use hmac::KeyInit;
use hmac::Mac;
use sha2::Sha256;

pub(crate) fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

fn uri_unescaped(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
        )
}

pub fn encode_uri_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if uri_unescaped(byte) {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX_UPPER[usize::from(byte >> 4)]));
            out.push(char::from(HEX_UPPER[usize::from(byte & 0x0f)]));
        }
    }
    out
}

pub(crate) fn sign(key: &[u8], message: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts a key of any length");
    mac.update(message);
    mac.finalize().into_bytes().to_vec()
}

pub(crate) fn decode_base64_lenient(raw: &str) -> Option<Vec<u8>> {
    let trimmed = raw.trim_end_matches('=');
    let normalized: Vec<u8> = trimmed
        .bytes()
        .map(|byte| match byte {
            b'-' => b'+',
            b'_' => b'/',
            other => other,
        })
        .collect();
    STANDARD_NO_PAD.decode(normalized).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s_encode_uri_component_table() {
        let cases: &[(&str, &str)] = &[
            ("video", "video"),
            ("a b", "a%20b"),
            ("é", "%C3%A9"),
            ("😀", "%F0%9F%98%80"),
            ("a/b\\c", "a%2Fb%5Cc"),
            ("!'()*-._~", "!'()*-._~"),
            (":", "%3A"),
            ("+", "%2B"),
            ("%", "%25"),
            ("\0", "%00"),
            ("电影.mkv", "%E7%94%B5%E5%BD%B1.mkv"),
        ];
        for (raw, expected) in cases {
            assert_eq!(encode_uri_component(raw), *expected, "{raw:?}");
        }
    }
}
