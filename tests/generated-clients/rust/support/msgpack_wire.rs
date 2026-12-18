//! Small MessagePack wire-construction helpers for generated-client tests.

/// Encode a MessagePack fixstr from raw bytes (allowing invalid UTF-8 in negative tests).
pub fn fixstr(value: &[u8]) -> Vec<u8> {
    assert!(value.len() < 32, "fixstr supports at most 31 bytes");
    let mut bytes = vec![0xa0 | value.len() as u8];
    bytes.extend_from_slice(value);
    bytes
}

/// Encode a MessagePack fixmap from string keys and pre-encoded value bytes.
pub fn fixmap(entries: &[(&str, &[u8])]) -> Vec<u8> {
    assert!(entries.len() < 16, "fixmap supports at most 15 entries");
    let mut bytes = vec![0x80 | entries.len() as u8];
    for (key, value) in entries {
        bytes.extend(fixstr(key.as_bytes()));
        bytes.extend_from_slice(value);
    }
    bytes
}

/// Whether `needle` occurs as a contiguous byte slice inside `haystack`.
pub fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|part| part == needle)
}
