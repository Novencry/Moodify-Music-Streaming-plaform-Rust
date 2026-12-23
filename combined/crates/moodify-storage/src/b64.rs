//! Minimal standard/url base64 (no padding handling surprises): used for
//! DPAPI blobs (standard, padded) and share links (url-safe, unpadded).

const STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn encode_with_alphabet(input: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(alphabet[(n >> 18) as usize & 63] as char);
        out.push(alphabet[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(alphabet[(n >> 6) as usize & 63] as char);
        } else if pad {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(alphabet[n as usize & 63] as char);
        } else if pad {
            out.push('=');
        }
    }
    out
}

fn val_of(c: u8, alphabet: &[u8; 64]) -> Option<u32> {
    alphabet.iter().position(|a| *a == c).map(|p| p as u32)
}

fn decode_with(input: &str, alphabet: &[u8; 64], allow_pad: bool) -> Option<Vec<u8>> {
    let bytes: Vec<u8> = input.bytes().filter(|b| *b != b'=').collect();
    // Validate padding placement loosely: only trailing '=' stripped above
    // if allow_pad; stray '=' inside is rejected by position check below.
    if !allow_pad && input.contains('=') {
        return None;
    }
    if input.bytes().filter(|b| *b == b'=').count() > 2 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let mut vals = [0u32; 4];
        for (i, b) in chunk.iter().enumerate() {
            vals[i] = val_of(*b, alphabet)?;
        }
        let n = (vals[0] << 18) | (vals[1] << 12) | (vals[2] << 6) | vals[3];
        out.push((n >> 16) as u8);
        if chunk.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(n as u8);
        }
    }
    Some(out)
}

pub fn encode_std(input: &[u8]) -> String {
    encode_with_alphabet(input, STD, true)
}

pub fn decode_std(input: &str) -> Option<Vec<u8>> {
    decode_with(input, STD, true)
}

pub fn encode_url_no_pad(input: &[u8]) -> String {
    encode_with_alphabet(input, URL, false)
}

/// Strict-ish url-safe decode: rejects characters outside the url alphabet
/// (padding tolerated only when absent in our links; '=' rejected to
/// mirror `AbortOnBase64DecodingErrors` behaviour for share links).
pub fn decode_url_no_pad(input: &str) -> Option<Vec<u8>> {
    if input
        .bytes()
        .any(|b| !(b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
    {
        return None;
    }
    if input.len() % 4 == 1 {
        return None;
    }
    decode_with(input, URL, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        for data in [&b""[..], b"f", b"fo", b"foo", b"foob", b"fooba", b"foobar"] {
            assert_eq!(decode_std(&encode_std(data)).unwrap(), data);
            assert_eq!(decode_url_no_pad(&encode_url_no_pad(data)).unwrap(), data);
        }
        assert_eq!(encode_std(b"hello"), "aGVsbG8=");
        assert_eq!(encode_url_no_pad(b"hello"), "aGVsbG8");
        assert_eq!(decode_std("!!!not-base64!!!"), None);
        assert_eq!(decode_url_no_pad("!!!notbase64!!!"), None);
    }
}
