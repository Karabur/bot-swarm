//! Aho-Corasick secret scrubber for strings and streaming `AsyncRead` outputs.

use crate::store::{SecretStore, VaultError};
use aho_corasick::automaton::Automaton;
use aho_corasick::nfa::contiguous::NFA as PrefixNfa;
use aho_corasick::{AhoCorasick, Anchored, MatchKind};
use base64::engine::general_purpose::{
    STANDARD as BASE64_STANDARD, STANDARD_NO_PAD as BASE64_STANDARD_NO_PAD,
    URL_SAFE as BASE64_URL_SAFE, URL_SAFE_NO_PAD as BASE64_URL_SAFE_NO_PAD,
};
use base64::Engine;
use std::collections::VecDeque;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, BufReader, ReadBuf};
use zeroize::{Zeroize, Zeroizing};

/// Minimum plaintext byte length for a secret to be indexed by [`SecretScrubber`].
pub const MIN_SCRUB_SECRET_LEN: usize = 6;

/// The encoded forms of one secret value that the scrubber looks for.
///
/// Raw bytes; standard and URL-safe Base64 (padded and unpadded); URL percent-encoding;
/// lower- and upper-case hex; the JSON string escape (`\"`, `\\`, `\n`) and the escape of
/// that escape (JSON inside JSON). A value with surrounding whitespace (a PEM file's final
/// newline) is also indexed trimmed, and a multi-line value also with `\r\n` line ends.
fn secret_variants(raw: &str) -> Vec<Zeroizing<Vec<u8>>> {
    let mut forms: Vec<Zeroizing<String>> = vec![Zeroizing::new(raw.to_owned())];
    let trimmed = raw.trim();
    if trimmed != raw && trimmed.len() >= MIN_SCRUB_SECRET_LEN {
        forms.push(Zeroizing::new(trimmed.to_owned()));
    }
    if trimmed.contains('\n') && !trimmed.contains("\r\n") {
        forms.push(Zeroizing::new(trimmed.replace('\n', "\r\n")));
    }

    let mut out = Vec::new();
    for form in &forms {
        let bytes = form.as_bytes();
        out.push(Zeroizing::new(bytes.to_vec()));
        for engine in [
            &BASE64_STANDARD,
            &BASE64_STANDARD_NO_PAD,
            &BASE64_URL_SAFE,
            &BASE64_URL_SAFE_NO_PAD,
        ] {
            out.push(Zeroizing::new(engine.encode(bytes).into_bytes()));
        }
        out.push(Zeroizing::new(
            urlencoding::encode(form).into_owned().into_bytes(),
        ));
        let lower_hex = Zeroizing::new(hex::encode(bytes));
        out.push(Zeroizing::new(lower_hex.to_ascii_uppercase().into_bytes()));
        out.push(Zeroizing::new(lower_hex.as_bytes().to_vec()));
        let escaped = json_escape(form);
        out.push(Zeroizing::new(json_escape(&escaped).as_bytes().to_vec()));
        out.push(Zeroizing::new(escaped.as_bytes().to_vec()));
    }
    out
}

/// The JSON string escape of `value`, without the surrounding quotes.
fn json_escape(value: &str) -> Zeroizing<String> {
    let quoted = Zeroizing::new(serde_json::to_string(value).unwrap_or_default());
    let inner = quoted
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(value);
    Zeroizing::new(inner.to_owned())
}

/// Redacts raw, Base64-encoded, and URL-percent-encoded secrets using Aho-Corasick.
#[derive(Debug, Clone)]
pub struct SecretScrubber {
    ac: Option<AhoCorasick>,
    /// The same patterns as a trie, walked anchored to tell whether the end of a stream chunk
    /// could be the start of a secret (see [`ChunkScrubber`]).
    prefixes: Option<PrefixNfa>,
    replacements: Vec<String>,
    replacement_bytes: Vec<Vec<u8>>,
    max_pattern_len: usize,
    /// Why this scrubber may miss a known secret (one could not be read). See
    /// [`Self::incomplete`].
    incomplete: Option<String>,
}

impl SecretScrubber {
    /// Creates an empty no-op scrubber.
    pub fn empty() -> Self {
        Self {
            ac: None,
            prefixes: None,
            replacements: Vec::new(),
            replacement_bytes: Vec::new(),
            max_pattern_len: 0,
            incomplete: None,
        }
    }

    /// Builds a [`SecretScrubber`] from an iterator of `(secret_name, secret_value)` pairs.
    ///
    /// Secrets shorter than [`MIN_SCRUB_SECRET_LEN`] bytes are skipped to avoid redacting
    /// trivial short substrings.
    pub fn from_secrets<I, N, V>(secrets: I) -> Result<Self, VaultError>
    where
        I: IntoIterator<Item = (N, V)>,
        N: AsRef<str>,
        V: AsRef<str>,
    {
        let mut patterns: Vec<Zeroizing<Vec<u8>>> = Vec::new();
        let mut replacements: Vec<String> = Vec::new();
        let mut max_pattern_len = 0usize;

        for (name, value) in secrets {
            let name_str = name.as_ref();
            let raw = value.as_ref();
            if raw.len() < MIN_SCRUB_SECRET_LEN {
                continue;
            }

            let tag = format!("<REDACTED:{name_str}>");
            for variant in secret_variants(raw) {
                if variant.len() < MIN_SCRUB_SECRET_LEN
                    || patterns
                        .iter()
                        .any(|existing| existing.as_slice() == variant.as_slice())
                {
                    continue;
                }
                max_pattern_len = max_pattern_len.max(variant.len());
                patterns.push(variant);
                replacements.push(tag.clone());
            }
        }

        if patterns.is_empty() {
            return Ok(Self::empty());
        }

        let ac = AhoCorasick::builder()
            .match_kind(MatchKind::LeftmostLongest)
            .build(patterns.iter().map(|p| p.as_slice()))
            .map_err(|err| VaultError::Scrubber(err.to_string()))?;
        let prefixes = PrefixNfa::builder()
            .match_kind(MatchKind::Standard)
            .build(patterns.iter().map(|p| p.as_slice()))
            .map_err(|err| VaultError::Scrubber(err.to_string()))?;

        let replacement_bytes = replacements.iter().map(|r| r.as_bytes().to_vec()).collect();

        Ok(Self {
            ac: Some(ac),
            prefixes: Some(prefixes),
            replacements,
            replacement_bytes,
            max_pattern_len,
            incomplete: None,
        })
    }

    /// Builds a [`SecretScrubber`] from all secrets currently stored in `store`.
    pub fn from_store(store: &dyn SecretStore) -> Result<Self, VaultError> {
        let names = store.list_secret_names()?;
        let mut entries: Vec<(String, Zeroizing<String>)> = Vec::with_capacity(names.len());
        for name in names {
            let val = store.get_secret(&name)?;
            entries.push((name, val));
        }
        Self::from_secrets(entries)
    }

    /// Returns the maximum byte length among all indexed secret patterns.
    pub fn max_pattern_len(&self) -> usize {
        self.max_pattern_len
    }

    /// Marks this scrubber as missing a known secret, with the reason. It still redacts what
    /// it has, but a caller that must not run with partial redaction (an agent turn) refuses.
    #[must_use]
    pub fn with_incomplete(mut self, reason: impl Into<String>) -> Self {
        self.incomplete = Some(reason.into());
        self
    }

    /// Why this scrubber may miss a known secret, or `None` when it covers every secret of its
    /// source.
    pub fn incomplete(&self) -> Option<&str> {
        self.incomplete.as_deref()
    }

    /// The first position in `buf` from which the rest of `buf` could still be the start of
    /// a secret pattern (or `buf.len()` if none). Bytes before it can never become part of a
    /// match that more input completes.
    fn holdback_start(&self, buf: &[u8]) -> usize {
        let Some(nfa) = self.prefixes.as_ref() else {
            return buf.len();
        };
        let Ok(start) = nfa.start_state(Anchored::Yes) else {
            // Cannot tell: hold back as much as the longest pattern.
            return buf.len().saturating_sub(self.max_pattern_len);
        };
        let first = buf.len().saturating_sub(self.max_pattern_len);
        for i in first..buf.len() {
            let mut sid = start;
            let mut alive = true;
            for &byte in &buf[i..] {
                sid = nfa.next_state(Anchored::Yes, sid, byte);
                if nfa.is_dead(sid) {
                    alive = false;
                    break;
                }
            }
            if alive {
                return i;
            }
        }
        buf.len()
    }

    /// Redacts all matching raw, Base64, and URL-encoded secrets in `input`.
    pub fn scrub_str(&self, input: &str) -> String {
        match &self.ac {
            Some(ac) => ac.replace_all(input, &self.replacements),
            None => input.to_owned(),
        }
    }

    /// Redacts all matching raw, Base64, and URL-encoded secrets in `input` bytes.
    pub fn scrub_bytes(&self, input: &[u8]) -> Vec<u8> {
        match &self.ac {
            Some(ac) => ac.replace_all_bytes(input, &self.replacement_bytes),
            None => input.to_vec(),
        }
    }
}

/// Scrubs a byte stream that arrives in chunks.
///
/// Keeps back the end of each chunk while it could be the start of a secret (at most
/// `max_pattern_len` bytes), so a secret split across chunks or lines is still found and
/// ordinary output is not delayed. Call [`ChunkScrubber::finish`] at the end of the stream.
pub struct ChunkScrubber {
    scrubber: Arc<SecretScrubber>,
    in_buf: Vec<u8>,
}

impl Drop for ChunkScrubber {
    fn drop(&mut self) {
        self.in_buf.zeroize();
    }
}

impl ChunkScrubber {
    /// A scrubber for one stream.
    pub fn new(scrubber: Arc<SecretScrubber>) -> Self {
        Self {
            scrubber,
            in_buf: Vec::new(),
        }
    }

    /// Adds `chunk` and returns the scrubbed bytes that are safe to pass on now.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        self.in_buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        let Some(ac) = self.scrubber.ac.as_ref() else {
            out.append(&mut self.in_buf);
            return out;
        };

        // Hold back only the tail that could still grow into a secret. `buf[safe_limit..]` is
        // the longest suffix that is a prefix of some pattern; no suffix starting earlier is.
        // So a pattern starting before `safe_limit` lies completely inside `self.in_buf` and
        // cannot be superseded by a longer match arriving in future chunks.
        let safe_limit = self.scrubber.holdback_start(&self.in_buf);
        if safe_limit == 0 {
            return out;
        }
        let mut cursor = 0usize;
        for mat in ac.find_iter(&self.in_buf) {
            if mat.start() >= safe_limit {
                break;
            }
            if mat.start() > cursor {
                out.extend_from_slice(&self.in_buf[cursor..mat.start()]);
            }
            out.extend_from_slice(&self.scrubber.replacement_bytes[mat.pattern().as_usize()]);
            cursor = mat.end();
            if cursor >= safe_limit {
                break;
            }
        }

        if cursor < safe_limit {
            out.extend_from_slice(&self.in_buf[cursor..safe_limit]);
            cursor = safe_limit;
        }

        self.in_buf.drain(..cursor);
        out
    }

    /// Ends the stream and returns the scrubbed bytes that were held back.
    pub fn finish(&mut self) -> Vec<u8> {
        if self.in_buf.is_empty() {
            return Vec::new();
        }
        let flushed = self.scrubber.scrub_bytes(&self.in_buf);
        self.in_buf.zeroize();
        self.in_buf.clear();
        flushed
    }
}

/// Streaming [`AsyncRead`] adapter that scrubs secrets even when split across read chunks.
///
/// Maintains a sliding overlap holdback buffer of `max_pattern_len` bytes across `poll_read`
/// calls so patterns straddling chunk boundaries are always detected and redacted.
pub struct ScrubbingReader<R> {
    inner: R,
    chunks: ChunkScrubber,
    out_buf: VecDeque<u8>,
    eof: bool,
}

impl<R: AsyncRead + Unpin> ScrubbingReader<R> {
    /// Wraps `inner` with streaming secret redaction using `scrubber`.
    pub fn new(inner: R, scrubber: Arc<SecretScrubber>) -> Self {
        Self {
            inner,
            chunks: ChunkScrubber::new(scrubber),
            out_buf: VecDeque::new(),
            eof: false,
        }
    }

    /// Converts this reader into a buffered [`ScrubbingLineReader`].
    pub fn into_line_reader(self) -> ScrubbingLineReader<R> {
        ScrubbingLineReader::from_scrubbing_reader(self)
    }

    fn flush_out_buf(&mut self, buf: &mut ReadBuf<'_>) {
        let to_copy = buf.remaining().min(self.out_buf.len());
        if to_copy == 0 {
            return;
        }
        let (first, second) = self.out_buf.as_slices();
        if first.len() >= to_copy {
            buf.put_slice(&first[..to_copy]);
        } else {
            buf.put_slice(first);
            let rem = to_copy - first.len();
            buf.put_slice(&second[..rem]);
        }
        self.out_buf.drain(..to_copy);
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for ScrubbingReader<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }

        if !this.out_buf.is_empty() {
            this.flush_out_buf(buf);
            return Poll::Ready(Ok(()));
        }

        if this.eof {
            return Poll::Ready(Ok(()));
        }

        let mut scratch = [0u8; 4096];
        loop {
            let mut read_buf = ReadBuf::new(&mut scratch);
            match Pin::new(&mut this.inner).poll_read(cx, &mut read_buf) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(err)) => return Poll::Ready(Err(err)),
                Poll::Ready(Ok(())) => {
                    let filled = read_buf.filled();
                    if filled.is_empty() {
                        this.eof = true;
                        let flushed = this.chunks.finish();
                        this.out_buf.extend(flushed);
                        this.flush_out_buf(buf);
                        return Poll::Ready(Ok(()));
                    }

                    let out = this.chunks.push(filled);
                    this.out_buf.extend(out);
                    if !this.out_buf.is_empty() {
                        this.flush_out_buf(buf);
                        return Poll::Ready(Ok(()));
                    }
                }
            }
        }
    }
}

/// Buffered [`AsyncBufRead`] + line-reading wrapper over [`ScrubbingReader`].
pub struct ScrubbingLineReader<R> {
    inner: BufReader<ScrubbingReader<R>>,
}

impl<R: AsyncRead + Unpin> ScrubbingLineReader<R> {
    /// Creates a new [`ScrubbingLineReader`] wrapping `inner` and scrubbing with `scrubber`.
    pub fn new(inner: R, scrubber: Arc<SecretScrubber>) -> Self {
        Self::from_scrubbing_reader(ScrubbingReader::new(inner, scrubber))
    }

    /// Wraps an existing [`ScrubbingReader`] in a buffered line reader.
    pub fn from_scrubbing_reader(reader: ScrubbingReader<R>) -> Self {
        Self {
            inner: BufReader::new(reader),
        }
    }

    /// Reads the next scrubbed UTF-8 line (with trailing newline stripped), or `None` on EOF.
    pub async fn next_line(&mut self) -> io::Result<Option<String>> {
        let mut line = String::new();
        let n = self.inner.read_line(&mut line).await?;
        if n == 0 {
            return Ok(None);
        }
        if line.ends_with('\n') {
            line.pop();
            if line.ends_with('\r') {
                line.pop();
            }
        }
        Ok(Some(line))
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for ScrubbingLineReader<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl<R: AsyncRead + Unpin> AsyncBufRead for ScrubbingLineReader<R> {
    fn poll_fill_buf(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<&[u8]>> {
        Pin::new(&mut self.get_mut().inner).poll_fill_buf(cx)
    }

    fn consume(self: Pin<&mut Self>, amt: usize) {
        Pin::new(&mut self.get_mut().inner).consume(amt);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use tokio::io::AsyncReadExt;

    /// Test reader that yields at most `max_chunk` bytes per `poll_read`.
    struct ChunkedReader {
        data: Vec<u8>,
        pos: usize,
        max_chunk: usize,
    }

    impl ChunkedReader {
        fn new(data: Vec<u8>, max_chunk: usize) -> Self {
            Self {
                data,
                pos: 0,
                max_chunk,
            }
        }
    }

    impl AsyncRead for ChunkedReader {
        fn poll_read(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            let this = self.get_mut();
            if this.pos >= this.data.len() {
                return Poll::Ready(Ok(()));
            }
            let end = (this.pos + this.max_chunk)
                .min(this.pos + buf.remaining())
                .min(this.data.len());
            buf.put_slice(&this.data[this.pos..end]);
            this.pos = end;
            Poll::Ready(Ok(()))
        }
    }

    #[test]
    fn scrubs_raw_base64_and_url_encoded_forms() -> Result<()> {
        let raw_secret = "sk_live+abc/123=xyz";
        let b64_secret = BASE64_STANDARD.encode(raw_secret.as_bytes());
        let url_secret = urlencoding::encode(raw_secret).into_owned();

        let scrubber = SecretScrubber::from_secrets([
            ("stripe_prod", raw_secret),
            ("short", "12345"), // < 6 bytes: ignored
        ])?;

        let input =
            format!("raw={raw_secret} b64={b64_secret} url={url_secret} short=12345 safe=ok");
        let scrubbed = scrubber.scrub_str(&input);

        assert!(!scrubbed.contains(raw_secret));
        assert!(!scrubbed.contains(&b64_secret));
        assert!(!scrubbed.contains(&url_secret));
        assert!(scrubbed.contains("short=12345"));
        assert_eq!(
            scrubbed,
            "raw=<REDACTED:stripe_prod> b64=<REDACTED:stripe_prod> url=<REDACTED:stripe_prod> short=12345 safe=ok"
        );
        Ok(())
    }

    #[tokio::test]
    async fn streaming_reader_redacts_secret_split_across_8_byte_chunks() -> Result<()> {
        let raw_secret = "sk_live_split_secret_987654";
        let b64_secret = BASE64_STANDARD.encode(raw_secret.as_bytes());
        let url_secret = urlencoding::encode("tok+en/val=123456").into_owned();

        let scrubber = Arc::new(SecretScrubber::from_secrets([
            ("stripe_prod", raw_secret),
            ("oauth_tok", "tok+en/val=123456"),
        ])?);

        // Deliberately craft payload so secrets cross 8-byte chunk boundaries.
        let payload = format!(
            "prefix12{raw_secret}--mid--{b64_secret}--end--{url_secret}--tail\nsecond line\n"
        );

        let chunked = ChunkedReader::new(payload.into_bytes(), 8);
        let mut reader = ScrubbingReader::new(chunked, scrubber);

        let mut output = Vec::new();
        let mut small_buf = [0u8; 8];
        loop {
            let n = reader.read(&mut small_buf).await?;
            if n == 0 {
                break;
            }
            output.extend_from_slice(&small_buf[..n]);
        }

        let out_str = String::from_utf8(output)?;
        assert!(
            !out_str.contains(raw_secret),
            "raw secret leaked: {out_str}"
        );
        assert!(
            !out_str.contains(&b64_secret),
            "b64 secret leaked: {out_str}"
        );
        assert!(
            !out_str.contains(&url_secret),
            "url secret leaked: {out_str}"
        );
        assert_eq!(
            out_str,
            "prefix12<REDACTED:stripe_prod>--mid--<REDACTED:stripe_prod>--end--<REDACTED:oauth_tok>--tail\nsecond line\n"
        );
        Ok(())
    }

    /// S-M2: base64url, hex, and JSON-escaped forms of a secret are redacted too, including
    /// the escaped form of a multi-line PEM value.
    #[test]
    fn scrubs_base64url_hex_and_json_escaped_forms() -> Result<()> {
        let token = "tok?>?>~~value-123";
        let pem = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkq\"quoted\\slash\n-----END PRIVATE KEY-----\n";
        let scrubber = SecretScrubber::from_secrets([("tok", token), ("key", pem)])?;

        let b64url = BASE64_URL_SAFE_NO_PAD.encode(token);
        assert_ne!(b64url, BASE64_STANDARD.encode(token));
        let hex_lower = hex::encode(token);
        let hex_upper = hex_lower.to_ascii_uppercase();
        let escaped = serde_json::to_string(pem)?;
        let double = serde_json::to_string(&escaped)?;
        let crlf = pem.trim().replace('\n', "\r\n");
        for form in [&b64url, &hex_lower, &hex_upper, &escaped, &double, &crlf] {
            let out = scrubber.scrub_str(&format!("x {form} y"));
            assert!(
                out.contains("<REDACTED:") && !out.contains("MIIEvQIBADANBgkq"),
                "not redacted: {form} -> {out}"
            );
            assert!(!out.contains(&hex_lower) && !out.contains(&b64url), "{out}");
        }
        // A trimmed copy (no final newline) is redacted as well.
        let out = scrubber.scrub_str(&format!("key: {}", pem.trim()));
        assert_eq!(out, "key: <REDACTED:key>");
        Ok(())
    }

    /// S-M2: a multi-line secret written in small pieces is redacted, and ordinary output is
    /// passed on at once instead of being held back for the longest pattern.
    #[test]
    fn chunk_scrubber_redacts_multi_line_secret_and_holds_back_only_a_possible_prefix() -> Result<()>
    {
        let pem = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\n-----END OPENSSH PRIVATE KEY-----";
        let scrubber = Arc::new(SecretScrubber::from_secrets([("ssh_key", pem)])?);
        let mut chunks = ChunkScrubber::new(scrubber);

        // A line that cannot start the key passes at once.
        assert_eq!(
            chunks.push(b"{\"type\":\"text\"}\n"),
            b"{\"type\":\"text\"}\n"
        );

        let mut out = Vec::new();
        for line in format!("cat id: {pem}\ndone\n").split_inclusive('\n') {
            out.extend(chunks.push(line.as_bytes()));
        }
        out.extend(chunks.finish());
        let out = String::from_utf8(out)?;
        assert_eq!(out, "cat id: <REDACTED:ssh_key>\ndone\n");
        Ok(())
    }

    #[tokio::test]
    async fn streaming_reader_prefers_leftmost_longest_across_chunks() -> Result<()> {
        let short_secret = "abcdef";
        let long_secret = "abcdefghijkl";
        let scrubber = Arc::new(SecretScrubber::from_secrets([
            ("short_sec", short_secret),
            ("long_sec", long_secret),
        ])?);

        let payload = b"0123abcdefghijkl4567".to_vec();
        let chunked = ChunkedReader::new(payload, 5);
        let mut reader = ScrubbingReader::new(chunked, scrubber);

        let mut out = String::new();
        reader.read_to_string(&mut out).await?;
        assert_eq!(out, "0123<REDACTED:long_sec>4567");
        Ok(())
    }

    #[tokio::test]
    async fn line_reader_reads_scrubbed_lines() -> Result<()> {
        let secret = "my_secret_value_42";
        let scrubber = Arc::new(SecretScrubber::from_secrets([("api", secret)])?);
        let payload = format!("line1 {secret}\nline2 ok\n");
        let chunked = ChunkedReader::new(payload.into_bytes(), 8);
        let mut lines = ScrubbingLineReader::new(chunked, scrubber);

        assert_eq!(
            lines.next_line().await?,
            Some("line1 <REDACTED:api>".to_owned())
        );
        assert_eq!(lines.next_line().await?, Some("line2 ok".to_owned()));
        assert_eq!(lines.next_line().await?, None);
        Ok(())
    }

    #[tokio::test]
    async fn streaming_reader_handles_one_byte_chunks_and_from_store() -> Result<()> {
        let store = crate::store::InMemorySecretStore::new();
        store.put_secret("gh_token", Zeroizing::new("ghp_secret_987654".to_owned()))?;
        let scrubber = Arc::new(SecretScrubber::from_store(&store)?);

        let payload = b"auth=ghp_secret_987654 done".to_vec();
        let chunked = ChunkedReader::new(payload, 1);
        let mut reader = ScrubbingReader::new(chunked, scrubber);
        let mut out = String::new();
        reader.read_to_string(&mut out).await?;
        assert_eq!(out, "auth=<REDACTED:gh_token> done");
        Ok(())
    }
}
