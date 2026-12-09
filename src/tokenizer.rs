//! multilingual-e5-small's tokenizer (XLM-RoBERTa's sentencepiece Unigram), giving the same ids as Hugging Face's
//! fast tokenizer as transformers 5 builds it from `tokenizer.json`:
//!   special tokens  `<s> <pad> </s> <unk> <mask>` in the raw text become their ids (leftmost, longest)
//!   normalizer      sentencepiece's precompiled nmt_nfkc charsmap, per grapheme (tokenizers' `Precompiled`)
//!   pre-tokenizer   split on whitespace, then Metaspace: `▁` before each word, split before every `▁`
//!   model           Unigram Viterbi over the 250,002 pieces, unknown runs fused into one `<unk>`
//!   post            `<s> ... </s>`, at most 512 ids (the tail is cut)
//! The vocabulary is kept as one string plus sorted offsets (~9 MB), not a trie of maps (HF's costs ~400 MB).
use unicode_segmentation::UnicodeSegmentation;

pub const BOS: u32 = 0;
pub const EOS: u32 = 2;
pub const UNK: u32 = 3;
pub const MAX_IDS: usize = 512;
const SPECIAL: [(&str, u32); 5] = [("<s>", 0), ("<pad>", 1), ("</s>", 2), ("<unk>", 3), ("<mask>", 250_001)];
const UNK_PENALTY: f64 = 10.0;

pub struct Tokenizer {
    text: String,       // every piece, back to back
    offs: Vec<u32>,     // piece i is text[offs[i]..offs[i + 1]]
    scores: Vec<f64>,   // log-probabilities, as tokenizers reads them (f64)
    sorted: Vec<u32>,   // piece ids in byte order of their text: prefix search by binary search
    max_len: usize,     // longest piece, bytes
    unk_score: f64,     // lowest score - 10
    trie: Vec<u32>,     // the charsmap's darts-clone double array
    normalized: String, // the charsmap's replacement strings, NUL-separated
}

#[derive(serde::Deserialize)]
struct Json {
    normalizer: serde_json::Value,
    model: Model,
}
#[derive(serde::Deserialize)]
struct Model {
    vocab: Vocab,
    unk_id: u32,
}

/// `[[piece, score], ...]` read straight into one string, offsets and scores: no list of 250,002 strings.
struct Vocab {
    text: String,
    offs: Vec<u32>,
    scores: Vec<f64>,
}
impl<'de> serde::Deserialize<'de> for Vocab {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Vocab, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Vocab;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("[[piece, score], ...]")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Vocab, A::Error> {
                let mut v = Vocab { text: String::new(), offs: vec![0], scores: Vec::new() };
                while let Some((piece, score)) = seq.next_element::<(String, f64)>()? {
                    v.text.push_str(&piece);
                    v.offs.push(v.text.len() as u32);
                    v.scores.push(score);
                }
                Ok(v)
            }
        }
        d.deserialize_seq(V)
    }
}

impl Tokenizer {
    /// From `tokenizer.json` (the pieces, their scores and the precompiled charsmap), streamed.
    pub fn from_reader(r: impl std::io::Read) -> Result<Tokenizer, String> {
        let j: Json = serde_json::from_reader(r).map_err(|e| format!("tokenizer.json: {e}"))?;
        let Vocab { mut text, offs, scores } = j.model.vocab;
        let n = scores.len();
        if j.model.unk_id != UNK || n <= SPECIAL[4].1 as usize {
            return Err("tokenizer.json: not the XLM-R vocabulary".into());
        }
        let charsmap = find_charsmap(&j.normalizer).ok_or("tokenizer.json: no precompiled_charsmap")?;
        let (trie, normalized) = parse_charsmap(&base64(charsmap).ok_or("charsmap: bad base64")?)?;
        text.shrink_to_fit();
        let mut t = Tokenizer {
            max_len: offs.windows(2).map(|w| (w[1] - w[0]) as usize).max().unwrap_or(0),
            unk_score: scores.iter().copied().fold(f64::INFINITY, f64::min) - UNK_PENALTY,
            sorted: Vec::new(),
            text,
            offs,
            scores,
            trie,
            normalized,
        };
        // a repeated piece resolves to its last id, as tokenizers' piece -> id map does
        let mut sorted: Vec<u32> = (0..n as u32).collect();
        sorted.sort_by(|&a, &b| t.piece(a).cmp(t.piece(b)).then(b.cmp(&a)));
        sorted.dedup_by(|b, a| t.piece(*a) == t.piece(*b));
        t.sorted = sorted;
        Ok(t)
    }

    fn piece(&self, id: u32) -> &[u8] {
        &self.text.as_bytes()[self.offs[id as usize] as usize..self.offs[id as usize + 1] as usize]
    }

    /// `<s>`, the text's ids, `</s>`: at most MAX_IDS.
    pub fn encode(&self, text: &str) -> Vec<u32> {
        let limit = MAX_IDS - 1;
        let mut out = vec![BOS];
        let mut rest = text;
        while out.len() < limit {
            match find_special(rest) {
                Some((at, len, id)) => {
                    self.encode_plain(&rest[..at], &mut out, limit);
                    out.push(id);
                    rest = &rest[at + len..];
                }
                None => {
                    self.encode_plain(rest, &mut out, limit);
                    break;
                }
            }
        }
        out.truncate(limit);
        out.push(EOS);
        out
    }

    fn encode_plain(&self, s: &str, out: &mut Vec<u32>, limit: usize) {
        if s.is_empty() {
            return;
        }
        let norm = self.normalize(s);
        let mut word = String::new();
        for w in norm.split(char::is_whitespace).filter(|w| !w.is_empty()) {
            word.clear();
            if !w.starts_with('▁') {
                word.push('▁');
            }
            word.push_str(w);
            let mut start = 0;
            // Metaspace split, MergedWithNext: each part starts at a `▁`. Words are independent, so stopping once
            // the limit is reached gives the same first ids as encoding everything and cutting.
            for (i, _) in word.match_indices('▁').skip(1).chain([(word.len(), "")]) {
                if out.len() >= limit {
                    return;
                }
                self.viterbi(&word[start..i], out);
                start = i;
            }
        }
    }

    /// tokenizers' `Precompiled::normalize`: each grapheme under 6 bytes is looked up whole, else char by char.
    fn normalize(&self, s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for g in s.graphemes(true) {
            if g.len() < 6 {
                if let Some(n) = self.transform(g) {
                    out.push_str(n);
                    continue;
                }
            }
            for (i, c) in g.char_indices() {
                match self.transform(&g[i..i + c.len_utf8()]) {
                    Some(n) => out.push_str(n),
                    None => out.push(c),
                }
            }
        }
        out
    }

    /// spm_precompiled's transform: the replacement of the chunk's SHORTEST prefix found in the charsmap.
    fn transform(&self, chunk: &str) -> Option<&str> {
        let unit = |pos: usize| self.trie.get(pos).copied();
        let offset = |u: u32| ((u >> 10) << ((u & (1 << 9)) >> 6)) as usize;
        let mut pos = offset(unit(0)?);
        for &c in chunk.as_bytes() {
            if c == 0 {
                return None;
            }
            pos ^= c as usize;
            let u = unit(pos)?;
            if u & ((1 << 31) | 0xff) != c as u32 {
                return None;
            }
            pos ^= offset(u);
            if (u >> 8) & 1 == 1 {
                let at = (unit(pos)? & ((1 << 31) - 1)) as usize;
                let tail = self.normalized.get(at..)?;
                return Some(&tail[..tail.find('\0').unwrap_or(tail.len())]);
            }
        }
        None
    }

    /// tokenizers' Unigram `encode_optimized` (best path, ties keep the first found, pieces shortest first) and
    /// `tokenize` (a run of unknowns fused into one string, looked up again).
    fn viterbi(&self, s: &str, out: &mut Vec<u32>) {
        let b = s.as_bytes();
        let n = b.len();
        let (mut score, mut from, mut id) = (vec![0f64; n + 1], vec![usize::MAX; n + 1], vec![0u32; n + 1]);
        let mut at = 0;
        while at < n {
            let base = score[at];
            let mblen = s[at..].chars().next().map_or(1, char::len_utf8);
            let mut single = false;
            let mut lo = 0;
            let mut end = at + mblen;
            while end <= n && end - at <= self.max_len {
                let p = &b[at..end];
                lo += self.sorted[lo..].partition_point(|&i| self.piece(i) < p);
                let Some(&cand) = self.sorted.get(lo) else { break };
                if !self.piece(cand).starts_with(p) {
                    break; // no piece goes on with this prefix
                }
                if self.piece(cand) == p {
                    let v = base + self.scores[cand as usize];
                    if from[end] == usize::MAX || v > score[end] {
                        (score[end], from[end], id[end]) = (v, at, cand);
                    }
                    single |= end - at == mblen;
                }
                end += s[end..].chars().next().map_or(1, char::len_utf8);
            }
            if !single {
                let end = at + mblen;
                let v = base + self.unk_score;
                if from[end] == usize::MAX || v > score[end] {
                    (score[end], from[end], id[end]) = (v, at, UNK);
                }
            }
            at += mblen;
        }
        let first = out.len();
        let mut end = n;
        let mut unk_end = None; // end of the unknown run being fused
        while end > 0 {
            let start = from[end];
            if id[end] == UNK {
                unk_end.get_or_insert(end);
            } else {
                if let Some(e) = unk_end.take() {
                    out.push(self.lookup(&b[end..e]));
                }
                out.push(id[end]);
            }
            end = start;
        }
        if let Some(e) = unk_end {
            out.push(self.lookup(&b[..e]));
        }
        out[first..].reverse();
    }

    fn lookup(&self, p: &[u8]) -> u32 {
        let i = self.sorted.partition_point(|&i| self.piece(i) < p);
        self.sorted.get(i).copied().filter(|&id| self.piece(id) == p).unwrap_or(UNK)
    }
}

/// The leftmost special token in `s`, the longest at that place: (byte offset, length, id).
fn find_special(s: &str) -> Option<(usize, usize, u32)> {
    s.match_indices('<').find_map(|(i, _)| {
        SPECIAL
            .iter()
            .filter(|(t, _)| s[i..].starts_with(t))
            .max_by_key(|(t, _)| t.len())
            .map(|&(t, id)| (i, t.len(), id))
    })
}

fn find_charsmap(v: &serde_json::Value) -> Option<&str> {
    if let Some(s) = v.get("precompiled_charsmap").and_then(|s| s.as_str()) {
        return Some(s);
    }
    v.get("normalizers")?.as_array()?.iter().find_map(find_charsmap)
}

/// u32 trie size (bytes), the darts-clone units, then the NUL-separated replacements.
fn parse_charsmap(raw: &[u8]) -> Result<(Vec<u32>, String), String> {
    let size = raw.get(..4).map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize).ok_or("charsmap: short")?;
    let units = raw.get(4..4 + size).ok_or("charsmap: short")?;
    let trie = units.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
    let normalized = String::from_utf8(raw[4 + size..].to_vec()).map_err(|_| "charsmap: not UTF-8")?;
    Ok((trie, normalized))
}

fn base64(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let s = s.trim_end_matches('=').as_bytes();
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for &c in s {
        acc = acc << 6 | val(c)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specials_leftmost_longest() {
        assert_eq!(find_special("ab <s> </s>"), Some((3, 3, 0)));
        assert_eq!(find_special("x</s>"), Some((1, 4, 2)));
        assert_eq!(find_special("<mask>"), Some((0, 6, 250_001)));
        assert_eq!(find_special("< s> <x>"), None);
    }

    #[test]
    fn base64_decodes() {
        assert_eq!(base64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64("aGk").unwrap(), b"hi");
        assert!(base64("a$").is_none());
    }
}
