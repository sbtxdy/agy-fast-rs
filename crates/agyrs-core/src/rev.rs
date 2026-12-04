//! Short revision of decoded, BOM-stripped text with CRLF normalized to LF.
pub struct ContentRevHasher(gix_hash::Hasher);

impl Default for ContentRevHasher {
    fn default() -> Self {
        Self(gix_hash::hasher(gix_hash::Kind::Sha256))
    }
}

impl ContentRevHasher {
    pub fn update(&mut self, normalized_lf: &str) {
        self.0.update(normalized_lf.as_bytes());
    }

    pub fn finish(self) -> String {
        self.0
            .try_finalize()
            .expect("SHA-256 finalization is infallible")
            .to_hex_with_len(12)
            .to_string()
    }
}

pub fn content_rev(normalized_lf: &str) -> String {
    let mut hash = ContentRevHasher::default();
    hash.update(normalized_lf);
    hash.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revision_uses_standard_sha256_without_git_blob_header() {
        assert_eq!(content_rev("abc"), "ba7816bf8f01");
        assert_eq!(content_rev(""), "e3b0c44298fc");
    }
}
