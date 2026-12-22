//! nyaa.si RSS search backing the Playlist pane's explicit browse
//! import (`n`).
//!
//! The query is free-form user text against the Anime category; each
//! candidate's `.torrent` metadata is inspected before display so only
//! safe single-file payloads are offered, and the selected payload is
//! still ed2k-hashed after download before it becomes a playlist entry.
//! Blocking by design — call from `spawn_blocking`, exactly like the
//! server's anime-titles fetch.

use std::io::Read;
use std::path::{Component, Path};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use librqbit::{TorrentMetaV1Owned, torrent_from_bytes};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use quick_xml::Reader;
use quick_xml::events::Event;

/// One `<item>` from the nyaa RSS feed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NyaaItem {
    /// Release title (usually the exact filename for single-file torrents).
    pub title: String,
    /// The `.torrent` download URL (`https://nyaa.si/download/N.torrent`).
    pub torrent_url: String,
    /// BitTorrent info hash, lowercase hex.
    pub info_hash: String,
    /// Current seeder count.
    pub seeders: u32,
}

/// A selected search result, ready to hand to the torrent engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NyaaMatch {
    /// Release title.
    pub title: String,
    /// The `.torrent` download URL.
    pub torrent_url: String,
    /// Info hash, lowercase hex (magnet fallback, dedup).
    pub info_hash: String,
}

/// Single-file BitTorrent piece hashes from `.torrent` metainfo.
///
/// Proves a locally acquired file is byte-for-byte identical to a pending
/// Nyaa import even when the local copy has a different filename (such as
/// a hash-addressed cache file or a renamed release).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TorrentPieces {
    /// Byte length of each piece except possibly the final one.
    pub piece_length: u32,
    /// 20-byte SHA-1 digests for each piece in order.
    pub hashes: Vec<[u8; 20]>,
}

impl TorrentPieces {
    /// Compute the piece table of an in-memory buffer (for tests and
    /// fixture construction).
    pub fn from_bytes(data: &[u8], piece_length: u32) -> Option<Self> {
        let piece_len = usize::try_from(piece_length).ok().filter(|&n| n > 0)?;
        let hashes = data.chunks(piece_len).map(sha1_digest).collect();
        Some(Self {
            piece_length,
            hashes,
        })
    }

    /// Stream `path` piece-by-piece and return whether its size and every
    /// BitTorrent SHA-1 piece hash match this table. Rejects on the first
    /// mismatched piece and aborts early if `cancel` becomes true.
    pub fn matches_file(
        &self,
        path: &Path,
        expected_size: u64,
        cancel: &AtomicBool,
    ) -> std::io::Result<bool> {
        let piece_len = usize::try_from(self.piece_length).unwrap_or(0);
        if piece_len == 0 || self.hashes.is_empty() {
            return Ok(false);
        }
        let mut file = std::fs::File::open(path)?;
        if file.metadata()?.len() != expected_size {
            return Ok(false);
        }
        let mut buf = vec![0u8; piece_len.min(64 * 1024)];
        let mut total_read: u64 = 0;
        for expected in &self.hashes {
            if cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            let remaining_file = expected_size.saturating_sub(total_read);
            if remaining_file == 0 {
                return Ok(false);
            }
            let target = remaining_file.min(u64::from(self.piece_length));
            let mut hasher = Sha1::new();
            let mut piece_read: u64 = 0;
            while piece_read < target {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(false);
                }
                let want = usize::try_from(target - piece_read)
                    .unwrap_or(buf.len())
                    .min(buf.len());
                let n = file.read(&mut buf[..want])?;
                if n == 0 {
                    return Ok(false);
                }
                hasher.update(&buf[..n]);
                piece_read += n as u64;
            }
            if hasher.finalize() != *expected {
                return Ok(false);
            }
            total_read += piece_read;
        }
        Ok(total_read == expected_size)
    }
}

/// A user-selected search result whose `.torrent` metadata proves it has
/// exactly one safe payload file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NyaaBrowseResult {
    /// Release title from the RSS feed.
    pub title: String,
    /// Actual single-file payload name from the torrent metainfo.
    pub filename: String,
    /// Exact payload size from the torrent metainfo.
    pub size_bytes: u64,
    /// Current seeder count from the RSS feed.
    pub seeders: u32,
    /// Torrent identity and download location.
    pub chosen: NyaaMatch,
    /// BitTorrent piece hashes from the `.torrent` metainfo, when valid.
    pub pieces: Option<Arc<TorrentPieces>>,
}

/// Source of raw RSS and torrent metadata for a browse search. Mocked in
/// tests; HTTP in production. Blocking by design — call from
/// `spawn_blocking`.
pub trait NyaaSource: Send + Sync + 'static {
    /// Fetch the RSS results for `query` in the Anime category (`c=1_0`).
    fn search_anime(&self, query: &str) -> std::io::Result<String>;

    /// Fetch raw `.torrent` metadata for browse-result inspection.
    fn fetch_torrent(&self, url: &str) -> std::io::Result<Vec<u8>>;
}

/// The real thing: one GET against nyaa.si.
pub struct HttpNyaaSource;

/// An agent with a hard 30s per-call timeout. ureq's default has *no*
/// timeout, so a connected-but-silent host would park the blocking
/// thread until TCP gives up, and leaked threads accumulate across
/// repeated searches.
pub(super) fn http_agent() -> ureq::Agent {
    ureq::Agent::from(
        ureq::config::Config::builder()
            .timeout_global(Some(std::time::Duration::from_secs(30)))
            .build(),
    )
}

/// Build the RSS search URL for an Anime-category query.
pub fn anime_search_url(query: &str) -> String {
    format!(
        "https://nyaa.si/?page=rss&q={}&c=1_0&f=0",
        utf8_percent_encode(query, NON_ALPHANUMERIC),
    )
}

impl NyaaSource for HttpNyaaSource {
    fn search_anime(&self, query: &str) -> std::io::Result<String> {
        let response = http_agent()
            .get(anime_search_url(query))
            .header("User-Agent", "dessplay/1")
            .call()
            .map_err(std::io::Error::other)?;
        let body = response
            .into_body()
            .with_config()
            // A results feed is a few KB; anything past 8MB is not it.
            .limit(8 * 1024 * 1024)
            .read_to_vec()
            .map_err(std::io::Error::other)?;
        String::from_utf8(body).map_err(std::io::Error::other)
    }

    fn fetch_torrent(&self, url: &str) -> std::io::Result<Vec<u8>> {
        let response = http_agent()
            .get(url)
            .header("User-Agent", "dessplay/1")
            .call()
            .map_err(std::io::Error::other)?;
        response
            .into_body()
            .with_config()
            .limit(16 * 1024 * 1024)
            .read_to_vec()
            .map_err(std::io::Error::other)
    }
}

/// Search work reported before and during metadata inspection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NyaaSearchProgress {
    /// Waiting for Nyaa's RSS response; the result count is not known yet.
    Fetching,
    /// Entries inspected, including skipped or invalid entries.
    Inspecting {
        /// Number of entries inspected so far.
        done: usize,
        /// Number of entries in the capped feed prefix.
        total: usize,
    },
}

/// Keep the most recent 100 distinct, nonblank queries, newest first.
pub fn remember_search(history: &mut Vec<String>, query: &str) {
    let query = query.trim();
    if query.is_empty() {
        return;
    }
    history.retain(|old| old != query);
    history.insert(0, query.to_string());
    history.truncate(100);
}

/// Search the anime category and inspect at most `limit` RSS entries,
/// returning only safe, single-file torrents in feed order. A bad individual
/// result is skipped so one removed or malformed torrent does not fail the
/// whole search.
pub fn browse_single_file_results(
    source: &dyn NyaaSource,
    query: &str,
    limit: usize,
    mut progress: impl FnMut(NyaaSearchProgress),
) -> std::io::Result<Vec<NyaaBrowseResult>> {
    progress(NyaaSearchProgress::Fetching);
    let xml = source.search_anime(query)?;
    let mut results = Vec::new();
    let items: Vec<_> = parse_rss(&xml).into_iter().take(limit).collect();
    let total = items.len();
    progress(NyaaSearchProgress::Inspecting { done: 0, total });
    for (index, item) in items.into_iter().enumerate() {
        // Count every inspected entry, including unseeded, failed and batch entries.
        let result = (|| {
            if item.seeders == 0 {
                return None;
            }
            let Ok(bytes) = source.fetch_torrent(&item.torrent_url) else {
                return None;
            };
            let (filename, size_bytes, pieces) = single_file_payload(&bytes)?;
            Some(NyaaBrowseResult {
                title: item.title.clone(),
                filename,
                size_bytes,
                seeders: item.seeders,
                chosen: NyaaMatch {
                    title: item.title,
                    torrent_url: item.torrent_url,
                    info_hash: item.info_hash,
                },
                pieces,
            })
        })();
        results.extend(result);
        progress(NyaaSearchProgress::Inspecting {
            done: index + 1,
            total,
        });
    }
    Ok(results)
}

/// Extract a safe single payload (and its BitTorrent piece hashes) from
/// `.torrent` bytes.
fn single_file_payload(bytes: &[u8]) -> Option<(String, u64, Option<Arc<TorrentPieces>>)> {
    let torrent: TorrentMetaV1Owned = torrent_from_bytes(bytes).ok()?;
    let length = torrent.info.length?;
    if length == 0 {
        return None;
    }
    if torrent.info.files.is_some() {
        return None;
    }
    let raw_name = torrent.info.name?;
    let raw = raw_name.as_ref();
    let name = std::str::from_utf8(raw).ok()?.trim();
    if name.is_empty() || name.contains(['/', '\\']) {
        return None;
    }
    let mut components = Path::new(name).components();
    if !matches!(components.next(), Some(Component::Normal(_))) || components.next().is_some() {
        return None;
    }
    let piece_length = torrent.info.piece_length;
    let pieces = if piece_length > 0 {
        let raw_pieces = torrent.info.pieces.as_ref();
        let expected_pieces = length.div_ceil(u64::from(piece_length));
        if raw_pieces.len() as u64 == expected_pieces.saturating_mul(20) {
            let hashes = raw_pieces
                .chunks_exact(20)
                .map(|chunk| {
                    let mut h = [0u8; 20];
                    h.copy_from_slice(chunk);
                    h
                })
                .collect();
            Some(Arc::new(TorrentPieces {
                piece_length,
                hashes,
            }))
        } else {
            None
        }
    } else {
        None
    };
    Some((name.to_string(), length, pieces))
}

/// Minimal streaming SHA-1 (RFC 3174) for BitTorrent v1 piece verification.
/// Keeps the dependency graph unchanged (no new Cargo.lock entry).
struct Sha1 {
    state: [u32; 5],
    block: [u8; 64],
    block_len: usize,
    total_bytes: u64,
}

impl Sha1 {
    fn new() -> Self {
        Self {
            state: [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0],
            block: [0u8; 64],
            block_len: 0,
            total_bytes: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bytes += data.len() as u64;
        if self.block_len > 0 {
            let take = (64 - self.block_len).min(data.len());
            self.block[self.block_len..self.block_len + take].copy_from_slice(&data[..take]);
            self.block_len += take;
            data = &data[take..];
            if self.block_len == 64 {
                let block = self.block;
                self.compress(&block);
                self.block_len = 0;
            }
        }
        for chunk in data.chunks_exact(64) {
            let mut block = [0u8; 64];
            block.copy_from_slice(chunk);
            self.compress(&block);
        }
        let rem = data.chunks_exact(64).remainder();
        if !rem.is_empty() {
            self.block[..rem.len()].copy_from_slice(rem);
            self.block_len = rem.len();
        }
    }

    fn finalize(mut self) -> [u8; 20] {
        let bit_len = self.total_bytes.wrapping_mul(8);
        self.block[self.block_len] = 0x80;
        self.block_len += 1;
        if self.block_len > 56 {
            self.block[self.block_len..].fill(0);
            let block = self.block;
            self.compress(&block);
            self.block_len = 0;
        }
        self.block[self.block_len..56].fill(0);
        self.block[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.block;
        self.compress(&block);
        let mut out = [0u8; 20];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 80];
        for (i, chunk) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = self.state;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
    }
}

fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h = Sha1::new();
    h.update(data);
    h.finalize()
}

/// Parse a nyaa RSS feed into items. Malformed items are skipped — the
/// feed is machine-generated; a bad item means format drift we'd rather
/// survive than die on.
pub fn parse_rss(xml: &str) -> Vec<NyaaItem> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut items = Vec::new();
    let mut in_item = false;
    let mut field: Option<Field> = None;
    let mut current = PartialItem::default();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = e.name();
                let name = name.as_ref();
                if name == b"item" {
                    in_item = true;
                    current = PartialItem::default();
                } else if in_item {
                    field = Field::from_tag(name);
                }
            }
            Ok(Event::End(e)) => {
                let name = e.name();
                let name = name.as_ref();
                if name == b"item" {
                    in_item = false;
                    if let Some(item) = current.take() {
                        items.push(item);
                    }
                } else {
                    field = None;
                }
            }
            Ok(Event::Text(t)) => {
                if let (true, Some(field)) = (in_item, field)
                    && let Ok(text) = t.unescape()
                {
                    current.set(field, &text);
                }
            }
            Ok(Event::CData(t)) => {
                if let (true, Some(field)) = (in_item, field) {
                    let text = String::from_utf8_lossy(&t.into_inner()).into_owned();
                    current.set(field, &text);
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            // Malformed XML past this point: keep what parsed cleanly.
            Err(_) => break,
        }
    }
    items
}

/// The `<item>` children we care about.
#[derive(Clone, Copy, Debug)]
enum Field {
    Title,
    Link,
    InfoHash,
    Seeders,
}

impl Field {
    fn from_tag(tag: &[u8]) -> Option<Self> {
        match tag {
            b"title" => Some(Self::Title),
            b"link" => Some(Self::Link),
            b"nyaa:infoHash" => Some(Self::InfoHash),
            b"nyaa:seeders" => Some(Self::Seeders),
            _ => None,
        }
    }
}

#[derive(Default)]
struct PartialItem {
    title: Option<String>,
    link: Option<String>,
    info_hash: Option<String>,
    seeders: Option<u32>,
}

impl PartialItem {
    fn set(&mut self, field: Field, text: &str) {
        match field {
            Field::Title => self.title = Some(text.to_string()),
            Field::Link => self.link = Some(text.to_string()),
            Field::InfoHash => self.info_hash = Some(text.to_ascii_lowercase()),
            Field::Seeders => self.seeders = text.trim().parse().ok(),
        }
    }

    fn take(&mut self) -> Option<NyaaItem> {
        Some(NyaaItem {
            title: self.title.take()?,
            torrent_url: self.link.take()?,
            info_hash: self.info_hash.take()?,
            seeders: self.seeders.unwrap_or(0),
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    const FIXTURE: &str = include_str!("../../tests/fixtures/nyaa_search.rss");

    fn fixture_items() -> Vec<NyaaItem> {
        parse_rss(FIXTURE)
    }

    #[test]
    fn parses_fixture_items() {
        let items = fixture_items();
        assert_eq!(items.len(), 3);
        assert_eq!(
            items[0].title,
            "[SubsPlease] Clevatess S2 - 01 (1080p) [6855D1F4].mkv"
        );
        assert_eq!(
            items[0].torrent_url,
            "https://nyaa.si/download/1846001.torrent"
        );
        assert_eq!(
            items[0].info_hash,
            "0123456789abcdef0123456789abcdef01234567"
        );
        assert_eq!(items[0].seeders, 412);
        // Entity-escaped title round-trips.
        assert_eq!(
            items[2].title,
            "[Judas] Foo & Bar - 01 <v2> (1080p) [ABCD1234].mkv"
        );
    }

    #[test]
    fn anime_search_url_percent_encodes() {
        let url = anime_search_url("[SubsPlease] Clevatess S2 - 01 (1080p) [6855D1F4].mkv");
        assert!(url.starts_with("https://nyaa.si/?page=rss&q="));
        assert!(url.ends_with("&c=1_0&f=0"));
        assert!(!url.contains('['));
        assert!(!url.contains(' '));
    }

    fn single_torrent(name: &str, length: u64) -> Vec<u8> {
        format!(
            "d4:infod6:lengthi{length}e4:name{}:{name}12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaaee",
            name.len()
        )
        .into_bytes()
    }

    fn multi_torrent() -> Vec<u8> {
        b"d4:infod5:filesld6:lengthi123e4:pathl8:file.mkveee4:name3:dir12:piece lengthi16384e6:pieces20:aaaaaaaaaaaaaaaaaaaaee".to_vec()
    }

    #[test]
    fn single_file_metadata_is_accepted_and_unsafe_names_are_rejected() {
        let parsed = single_file_payload(&single_torrent("file.mkv", 123)).unwrap();
        assert_eq!(parsed.0, "file.mkv");
        assert_eq!(parsed.1, 123);
        assert_eq!(
            parsed.2.as_deref(),
            Some(&TorrentPieces {
                piece_length: 16384,
                hashes: vec![[b'a'; 20]],
            })
        );
        assert_eq!(
            single_file_payload(&single_torrent("../file.mkv", 123)),
            None
        );
        assert_eq!(
            single_file_payload(&single_torrent("dir\\file.mkv", 123)),
            None
        );
        assert_eq!(single_file_payload(&multi_torrent()), None);
    }

    #[test]
    fn sha1_matches_fips_vectors_and_piece_matcher_verifies_files() {
        let hex = |bytes: [u8; 20]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(
            hex(sha1_digest(b"")),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );
        assert_eq!(
            hex(sha1_digest(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hex(sha1_digest(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
        let mut streamed = Sha1::new();
        for _ in 0..10_000 {
            streamed.update(&[b'a'; 100]);
        }
        assert_eq!(
            hex(streamed.finalize()),
            "34aa973cd4c4daa4f61eeb2bdbad27316534016f"
        );

        let dir = tempfile::tempdir().unwrap();
        let data: Vec<u8> = (0..5000).map(|i| (i % 251) as u8).collect();
        let path = dir.path().join("payload.mkv");
        std::fs::write(&path, &data).unwrap();
        let pieces = TorrentPieces::from_bytes(&data, 1024).unwrap();
        let cancel = AtomicBool::new(false);
        assert!(
            pieces
                .matches_file(&path, data.len() as u64, &cancel)
                .unwrap()
        );
        assert!(
            !pieces
                .matches_file(&path, data.len() as u64 + 1, &cancel)
                .unwrap()
        );

        let mut flipped = data.clone();
        *flipped.last_mut().unwrap() ^= 1;
        let bad = dir.path().join("flipped.mkv");
        std::fs::write(&bad, &flipped).unwrap();
        assert!(
            !pieces
                .matches_file(&bad, flipped.len() as u64, &cancel)
                .unwrap()
        );

        cancel.store(true, Ordering::Relaxed);
        assert!(
            !pieces
                .matches_file(&path, data.len() as u64, &cancel)
                .unwrap()
        );
    }

    struct BrowseSource {
        rss: String,
        torrents: std::collections::HashMap<String, Vec<u8>>,
    }

    impl NyaaSource for BrowseSource {
        fn search_anime(&self, _query: &str) -> std::io::Result<String> {
            Ok(self.rss.clone())
        }

        fn fetch_torrent(&self, url: &str) -> std::io::Result<Vec<u8>> {
            self.torrents
                .get(url)
                .cloned()
                .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "missing"))
        }
    }

    #[test]
    fn browse_keeps_feed_order_and_only_single_file_results() {
        let item = |id: u8, seeders: u32| {
            format!(
                "<item><title>Release {id}</title><link>https://nyaa.si/download/{id}.torrent</link><nyaa:infoHash>{id:040}</nyaa:infoHash><nyaa:size>123 B</nyaa:size><nyaa:seeders>{seeders}</nyaa:seeders></item>"
            )
        };
        let rss = format!(
            r#"<rss xmlns:nyaa="https://nyaa.si/xmlns/nyaa"><channel>{}{}{}{}</channel></rss>"#,
            item(1, 10),
            item(2, 20),
            item(3, 0),
            item(4, 1), // Missing metadata must advance progress too.
        );
        let source = BrowseSource {
            rss,
            torrents: [
                (
                    "https://nyaa.si/download/1.torrent".to_string(),
                    single_torrent("one.mkv", 123),
                ),
                (
                    "https://nyaa.si/download/2.torrent".to_string(),
                    multi_torrent(),
                ),
            ]
            .into(),
        };
        let mut progress = Vec::new();
        let results =
            browse_single_file_results(&source, "release", 20, |p| progress.push(p)).unwrap();
        assert_eq!(
            progress,
            [
                NyaaSearchProgress::Fetching,
                NyaaSearchProgress::Inspecting { done: 0, total: 4 },
                NyaaSearchProgress::Inspecting { done: 1, total: 4 },
                NyaaSearchProgress::Inspecting { done: 2, total: 4 },
                NyaaSearchProgress::Inspecting { done: 3, total: 4 },
                NyaaSearchProgress::Inspecting { done: 4, total: 4 },
            ]
        );
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].filename, "one.mkv");
        assert_eq!(results[0].title, "Release 1");
    }

    #[test]
    fn browse_inspects_only_the_requested_prefix() {
        let mut items = String::new();
        let mut torrents = std::collections::HashMap::new();
        for id in 0..25 {
            let url = format!("https://nyaa.si/download/{id}.torrent");
            items.push_str(&format!(
                "<item><title>R{id}</title><link>{url}</link><nyaa:infoHash>{id:040}</nyaa:infoHash><nyaa:size>1 B</nyaa:size><nyaa:seeders>1</nyaa:seeders></item>"
            ));
            torrents.insert(url, single_torrent(&format!("{id}.mkv"), 1));
        }
        let source = BrowseSource {
            rss: format!(
                r#"<rss xmlns:nyaa="https://nyaa.si/xmlns/nyaa"><channel>{items}</channel></rss>"#
            ),
            torrents,
        };
        let results = browse_single_file_results(&source, "r", 20, |_| {}).unwrap();
        assert_eq!(results.len(), 20);
        assert_eq!(results.first().unwrap().filename, "0.mkv");
        assert_eq!(results.last().unwrap().filename, "19.mkv");
    }
}
