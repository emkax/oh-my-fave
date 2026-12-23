//! Ranked code search without embeddings.
//!
//! Text is split into terms the way code is written (`verifyToken`,
//! `verify_token` and `VerifyToken` all give `verify` + `token`), terms are
//! lightly stemmed (`authentication`, `authenticated` → `authenticate`), and
//! chunks (one per symbol plus one per file header) are ranked with BM25.
//! Queries are expanded with a small table of related engineering concepts
//! (auth → login, session, token, …) and Indonesian translations
//! (`autentikasi` → authenticate, `kata sandi` → password), so a task
//! description finds code that uses different words. This is lexical
//! matching with synonyms, not a learned embedding model.

use std::collections::HashMap;

/// Common words that say nothing about where code lives.
const STOPWORDS: &[&str] = &[
    // English
    "a",
    "an",
    "and",
    "are",
    "as",
    "at",
    "be",
    "been",
    "but",
    "by",
    "can",
    "could",
    "do",
    "does",
    "for",
    "from",
    "get",
    "got",
    "has",
    "have",
    "how",
    "i",
    "in",
    "into",
    "is",
    "it",
    "its",
    "me",
    "my",
    "no",
    "not",
    "of",
    "on",
    "or",
    "our",
    "please",
    "should",
    "so",
    "some",
    "that",
    "the",
    "their",
    "then",
    "there",
    "this",
    "to",
    "up",
    "us",
    "was",
    "we",
    "what",
    "when",
    "where",
    "which",
    "while",
    "who",
    "why",
    "will",
    "with",
    "would",
    "you",
    "your",
    "fix",
    "bug",
    "issue",
    "problem",
    "make",
    "change",
    "update",
    "add",
    "need",
    "want",
    "work",
    "doesn",
    "don",
    "isn",
    "after",
    "before",
    "also",
    "only",
    "even",
    "still",
    "just",
    "sometimes",
    "always",
    "never",
    "wrong",
    "correct",
    "properly",
    "random",
    "randomly",
    "find",
    "look",
    "see",
    // Indonesian
    "yang",
    "dan",
    "di",
    "ke",
    "dari",
    "untuk",
    "pada",
    "ini",
    "itu",
    "dengan",
    "tidak",
    "tak",
    "perbaiki",
    "perbaikan",
    "tolong",
    "saat",
    "ketika",
    "bisa",
    "dapat",
    "ada",
    "agar",
    "supaya",
    "harus",
    "akan",
    "sudah",
    "belum",
    "masih",
    "juga",
    "atau",
    "karena",
    "jika",
    "kalau",
    "maka",
    "sebuah",
    "suatu",
    "para",
    "oleh",
    "dalam",
    "lebih",
    "sangat",
    "benar",
    "salah",
    "walau",
    "walaupun",
    "meskipun",
    "gagal",
    "selalu",
    "kadang",
    "tiba",
    "saya",
    "kami",
    "kita",
    "anda",
    "mohon",
    "buat",
    "cek",
    "lihat",
    "cari",
    "terjadi",
    // Code keywords that appear everywhere
    "fn",
    "let",
    "mut",
    "const",
    "var",
    "return",
    "if",
    "else",
    "pub",
    "use",
    "import",
    "export",
    "function",
    "class",
    "self",
    "this",
    "new",
    "true",
    "false",
    "null",
    "none",
    "def",
    "async",
    "await",
    "impl",
    "struct",
    "enum",
    "type",
    "default",
    "string",
    "str",
    "int",
    "bool",
    "void",
    "crate",
    "super",
    "mod",
    "match",
    "some",
    "ok",
    "err",
    "result",
    "option",
    "vec",
    "string",
    "value",
    "args",
    "arg",
    "res",
    "req",
    "ctx",
    "len",
    "unwrap",
    "clone",
    "into",
    "iter",
    "map",
    "to",
    "as",
    "is",
    "it",
    "end",
    "then",
    "do",
    "public",
    "private",
    "static",
    "final",
];

/// Groups of related terms (after stemming). A query term in a group adds
/// the other members at a lower weight.
const CONCEPTS: &[&[&str]] = &[
    &[
        "auth",
        "authenticate",
        "login",
        "logout",
        "signin",
        "signon",
        "credential",
        "password",
        "session",
        "identity",
        "sso",
        "oauth",
    ],
    &[
        "token",
        "jwt",
        "bearer",
        "refresh",
        "access",
        "expire",
        "expiry",
        "claim",
        "signature",
        "sign",
        "decode",
        "verify",
    ],
    &[
        "authorize",
        "permission",
        "role",
        "policy",
        "guard",
        "acl",
        "scope",
        "allow",
        "deny",
        "gate",
        "approve",
        "rule",
    ],
    &[
        "middleware",
        "interceptor",
        "filter",
        "guard",
        "hook",
        "pipeline",
        "plugin",
    ],
    &[
        "route",
        "router",
        "handler",
        "controller",
        "endpoint",
        "api",
        "request",
        "response",
        "server",
        "app",
        "view",
        "rest",
        "http",
    ],
    &[
        "model",
        "schema",
        "entity",
        "table",
        "database",
        "db",
        "orm",
        "repository",
        "migration",
        "query",
        "sql",
        "record",
        "store",
        "dao",
        "prisma",
        "sequelize",
        "mongoose",
    ],
    &["test", "spec", "assert", "expect", "fixture", "mock", "e2e"],
    &[
        "config",
        "setting",
        "env",
        "option",
        "environment",
        "dotenv",
        "configuration",
    ],
    &[
        "error",
        "exception",
        "fail",
        "failure",
        "panic",
        "crash",
        "throw",
        "raise",
    ],
    &["user", "account", "member", "profile", "customer"],
    &[
        "payment", "pay", "billing", "invoice", "charge", "refund", "stripe", "amount", "checkout",
    ],
    &[
        "order", "cart", "checkout", "purchase", "discount", "total", "price", "item", "coupon",
    ],
    &["email", "mail", "smtp", "notification", "notify"],
    &["cache", "redis", "memo", "ttl"],
    &["queue", "job", "worker", "background", "schedule", "cron"],
    &["log", "logger", "trace", "tracing", "metric", "telemetry"],
    &["validate", "sanitize", "check", "verify", "parse"],
    &["file", "path", "upload", "download", "directory"],
    &[
        "ui",
        "component",
        "page",
        "form",
        "button",
        "render",
        "frontend",
        "style",
        "css",
        "layout",
    ],
    &[
        "fetch", "url", "client", "network", "redirect", "proxy", "ssrf", "host",
    ],
    &["shell", "bash", "command", "exec", "process", "spawn"],
    &["compact", "summary", "summarize", "context"],
    &["subagent", "agent", "task", "delegate"],
];

/// Indonesian → English, applied before stemming. Multi-word keys first.
const TRANSLATIONS: &[(&str, &str)] = &[
    ("kata sandi", "password"),
    ("basis data", "database"),
    ("masuk log", "login"),
    ("autentikasi", "authenticate"),
    ("otentikasi", "authenticate"),
    ("otorisasi", "authorize"),
    ("izin", "permission"),
    ("hak akses", "permission"),
    ("peran", "role"),
    ("pengguna", "user"),
    ("akun", "account"),
    ("sandi", "password"),
    ("sesi", "session"),
    ("masuk", "login"),
    ("keluar", "logout"),
    ("basisdata", "database"),
    ("tabel", "table"),
    ("pengujian", "test"),
    ("uji", "test"),
    ("tes", "test"),
    ("galat", "error"),
    ("kesalahan", "error"),
    ("pembayaran", "payment"),
    ("bayar", "payment"),
    ("tagihan", "invoice"),
    ("pengembalian", "refund"),
    ("pesanan", "order"),
    ("diskon", "discount"),
    ("potongan", "discount"),
    ("harga", "price"),
    ("jumlah", "amount"),
    ("rute", "route"),
    ("perutean", "route"),
    ("konfigurasi", "config"),
    ("pengaturan", "setting"),
    ("berkas", "file"),
    ("unggah", "upload"),
    ("unduh", "download"),
    ("tampilan", "ui"),
    ("antarmuka", "ui"),
    ("tombol", "button"),
    ("formulir", "form"),
    ("surel", "email"),
    ("notifikasi", "notification"),
    ("antrian", "queue"),
    ("antrean", "queue"),
    ("catatan", "log"),
    ("validasi", "validate"),
    ("verifikasi", "verify"),
    ("kedaluwarsa", "expire"),
    ("kadaluarsa", "expire"),
    ("segarkan", "refresh"),
    ("hapus", "delete"),
    ("registrasi", "register"),
    ("daftar", "register"),
    ("perintah", "command"),
    ("izin akses", "permission"),
    ("ringkasan", "summary"),
];

/// Light suffix stemming for English identifiers and words. A final `e`
/// is dropped after suffix removal, so `expire`, `expired`, `expires` and
/// `expiring` all become `expir`.
pub fn stem(word: &str) -> String {
    let s = stem_suffix(word);
    if s.len() >= 4 && s.ends_with('e') && !s.ends_with("ee") {
        s[..s.len() - 1].to_string()
    } else {
        s
    }
}

fn stem_suffix(word: &str) -> String {
    let w = word.to_ascii_lowercase();
    if w.len() <= 3 || w.chars().any(|c| c.is_ascii_digit()) {
        return w;
    }
    const RULES: &[(&str, &str)] = &[
        ("izations", "ize"),
        ("ization", "ize"),
        ("ations", "ate"),
        ("ation", "ate"),
        ("ators", "ate"),
        ("ator", "ate"),
        ("ating", "ate"),
        ("ated", "ate"),
        ("ates", "ate"),
        ("izing", "ize"),
        ("ized", "ize"),
        ("izes", "ize"),
        ("ments", ""),
        ("ment", ""),
        ("ities", "ity"),
        ("ies", "y"),
        ("ied", "y"),
        ("ings", ""),
        ("ing", ""),
        ("ers", "er"),
        ("ed", ""),
        ("es", ""),
        ("s", ""),
    ];
    for (suf, rep) in RULES {
        if let Some(base) = w.strip_suffix(suf) {
            if base.len() < 3 {
                continue;
            }
            // Keep words like "class", "status", "address", "this".
            if *suf == "s" && (base.ends_with('s') || base.ends_with('u') || base.ends_with('i')) {
                return w;
            }
            // "es" only after s, x, z, ch, sh ("matches" → "match", but "files" → "file").
            if *suf == "es"
                && !(base.ends_with('s')
                    || base.ends_with('x')
                    || base.ends_with('z')
                    || base.ends_with("ch")
                    || base.ends_with("sh"))
            {
                let alt = &w[..w.len() - 1];
                return alt.to_string();
            }
            let mut out = format!("{base}{rep}");
            // running → runn → run; logged → logg → log.
            if rep.is_empty()
                && matches!(*suf, "ing" | "ed" | "ings")
                && out.len() >= 3
                && out.as_bytes()[out.len() - 1] == out.as_bytes()[out.len() - 2]
                && !matches!(out.as_bytes()[out.len() - 1], b'l' | b's' | b'z' | b'e')
            {
                out.pop();
            }
            return out;
        }
    }
    w
}

fn is_stopword(w: &str) -> bool {
    static SET: std::sync::OnceLock<std::collections::HashSet<&'static str>> =
        std::sync::OnceLock::new();
    SET.get_or_init(|| STOPWORDS.iter().copied().collect())
        .contains(w)
}

/// Splits identifiers and prose into lower-case words: `verifyJWTToken` →
/// verify, jwt, token; `get_user_by_id` → get, user, by, id.
pub fn split_words(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in text.split(|c: char| !(c.is_alphanumeric())) {
        if raw.is_empty() {
            continue;
        }
        if raw.is_ascii() {
            split_ascii(raw, &mut out);
            continue;
        }
        let chars: Vec<char> = raw.chars().collect();
        let mut cur = String::new();
        for i in 0..chars.len() {
            let c = chars[i];
            let prev = i.checked_sub(1).map(|j| chars[j]);
            let next = chars.get(i + 1).copied();
            let boundary = match prev {
                Some(p) => {
                    (p.is_lowercase() && c.is_uppercase())
                        || (p.is_uppercase()
                            && c.is_uppercase()
                            && next.is_some_and(|n| n.is_lowercase()))
                        || (p.is_alphabetic() && c.is_ascii_digit())
                        || (p.is_ascii_digit() && c.is_alphabetic())
                }
                None => false,
            };
            if boundary && !cur.is_empty() {
                out.push(std::mem::take(&mut cur).to_lowercase());
            }
            cur.push(c);
        }
        if !cur.is_empty() {
            out.push(cur.to_lowercase());
        }
    }
    out
}

fn split_ascii(raw: &str, out: &mut Vec<String>) {
    let b = raw.as_bytes();
    let mut start = 0;
    for i in 1..b.len() {
        let (p, c) = (b[i - 1], b[i]);
        let boundary = (p.is_ascii_lowercase() && c.is_ascii_uppercase())
            || (p.is_ascii_uppercase()
                && c.is_ascii_uppercase()
                && b.get(i + 1).is_some_and(|n| n.is_ascii_lowercase()))
            || (p.is_ascii_alphabetic() && c.is_ascii_digit())
            || (p.is_ascii_digit() && c.is_ascii_alphabetic());
        if boundary {
            out.push(raw[start..i].to_ascii_lowercase());
            start = i;
        }
    }
    out.push(raw[start..].to_ascii_lowercase());
}

/// Search terms of a text: split, stopwords removed, stemmed.
pub fn terms(text: &str) -> Vec<String> {
    split_words(text)
        .into_iter()
        .filter(|w| w.len() >= 2 && !is_stopword(w) && !w.chars().all(|c| c.is_ascii_digit()))
        .map(|w| stem(&w))
        .filter(|w| !is_stopword(w))
        .collect()
}

/// A weighted query.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Query {
    /// (term, weight). Terms from the text weigh 1.0, expansions less.
    pub terms: Vec<(String, f32)>,
}

impl Query {
    pub fn weight(&self, term: &str) -> Option<f32> {
        self.terms.iter().find(|(t, _)| t == term).map(|(_, w)| *w)
    }

    pub fn primary(&self) -> Vec<&str> {
        self.terms
            .iter()
            .filter(|(_, w)| *w >= 1.0)
            .map(|(t, _)| t.as_str())
            .collect()
    }

    pub fn expanded(&self) -> Vec<&str> {
        self.terms
            .iter()
            .filter(|(_, w)| *w < 1.0)
            .map(|(t, _)| t.as_str())
            .collect()
    }
}

/// Builds a query from a task description: translations, terms, then
/// related concepts at weight 0.35 (a term in several groups gets the
/// largest weight once).
pub fn analyze(text: &str) -> Query {
    let mut lower = format!(" {} ", text.to_lowercase());
    for (from, to) in TRANSLATIONS.iter().filter(|(f, _)| f.contains(' ')) {
        lower = lower.replace(&format!(" {from} "), &format!(" {to} "));
    }
    let mut words: Vec<String> = Vec::new();
    for w in split_words(&lower) {
        let translated = TRANSLATIONS
            .iter()
            .find(|(f, _)| !f.contains(' ') && *f == w)
            .map(|(_, t)| t.to_string());
        words.push(translated.unwrap_or(w));
    }
    let mut q = Query::default();
    let add = |t: String, w: f32, q: &mut Query| {
        if let Some(e) = q.terms.iter_mut().find(|(x, _)| *x == t) {
            e.1 = e.1.max(w);
        } else {
            q.terms.push((t, w));
        }
    };
    let base: Vec<String> = terms(&words.join(" "));
    for t in &base {
        add(t.clone(), 1.0, &mut q);
    }
    for t in &base {
        for group in CONCEPTS {
            let stems: Vec<String> = group.iter().map(|g| stem(g)).collect();
            if stems.iter().any(|g| g == t) {
                for g in stems {
                    add(g, 0.35, &mut q);
                }
            }
        }
    }
    q
}

/// Interned words, shared by search terms and identifiers. Append-only, so
/// ids stay valid across incremental index refreshes.
#[derive(Debug, Default, Clone)]
pub struct Vocab {
    map: HashMap<String, u32>,
    words: Vec<String>,
}

impl Vocab {
    pub fn id(&mut self, w: &str) -> u32 {
        if let Some(&i) = self.map.get(w) {
            return i;
        }
        let i = self.words.len() as u32;
        self.words.push(w.to_string());
        self.map.insert(w.to_string(), i);
        i
    }

    pub fn get(&self, w: &str) -> Option<u32> {
        self.map.get(w).copied()
    }

    pub fn word(&self, id: u32) -> &str {
        self.words.get(id as usize).map_or("", String::as_str)
    }

    pub fn len(&self) -> usize {
        self.words.len()
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }
}

/// Term frequencies of a chunk. `weighted` lists (text, repeat) pairs so a
/// symbol name or path can count more than body text. Returns the term
/// counts and the chunk length.
pub fn term_freqs(vocab: &mut Vocab, weighted: &[(&str, u16)]) -> (Vec<(u32, u16)>, u32) {
    let mut tf: HashMap<u32, u16> = HashMap::new();
    let mut len = 0u32;
    for (text, rep) in weighted {
        for t in terms(text) {
            let e = tf.entry(vocab.id(&t)).or_insert(0);
            *e = e.saturating_add(*rep);
            len += u32::from(*rep);
        }
    }
    let mut v: Vec<(u32, u16)> = tf.into_iter().collect();
    v.sort_unstable();
    (v, len)
}

/// BM25 over chunks of pre-counted terms.
#[derive(Debug, Default, Clone)]
pub struct Bm25 {
    /// term id → (chunk id, term frequency).
    postings: HashMap<u32, Vec<(u32, u16)>>,
    doc_len: Vec<u32>,
    avg_len: f32,
}

pub const K1: f32 = 1.2;
pub const B: f32 = 0.75;

impl Bm25 {
    /// Adds one chunk. Returns its id.
    pub fn add(&mut self, tf: &[(u32, u16)], len: u32) -> u32 {
        let id = self.doc_len.len() as u32;
        for &(tid, f) in tf {
            self.postings.entry(tid).or_default().push((id, f));
        }
        self.doc_len.push(len);
        let n = self.doc_len.len() as f32;
        self.avg_len += (len as f32 - self.avg_len) / n;
        id
    }

    pub fn len(&self) -> usize {
        self.doc_len.len()
    }

    pub fn is_empty(&self) -> bool {
        self.doc_len.is_empty()
    }

    /// Inverse document frequency of a term (0 when unknown).
    pub fn idf(&self, tid: u32) -> f32 {
        let Some(p) = self.postings.get(&tid) else {
            return 0.0;
        };
        let n = self.doc_len.len() as f32;
        let df = p.len() as f32;
        ((n - df + 0.5) / (df + 0.5) + 1.0).ln()
    }

    /// Number of chunks that contain the term.
    pub fn df(&self, tid: u32) -> usize {
        self.postings.get(&tid).map_or(0, Vec::len)
    }

    /// Scores every chunk that contains a query term. Returns
    /// (chunk id, score, matched term ids) sorted by score.
    pub fn search(&self, q: &[(u32, f32)]) -> Vec<(u32, f32, Vec<u32>)> {
        let mut acc: HashMap<u32, (f32, Vec<u32>)> = HashMap::new();
        let avg = self.avg_len.max(1.0);
        for &(tid, weight) in q {
            let Some(posting) = self.postings.get(&tid) else {
                continue;
            };
            let idf = self.idf(tid);
            for &(doc, tf) in posting {
                let tf = f32::from(tf);
                let dl = self.doc_len[doc as usize] as f32;
                let s = idf * (tf * (K1 + 1.0)) / (tf + K1 * (1.0 - B + B * dl / avg));
                let e = acc.entry(doc).or_insert((0.0, Vec::new()));
                e.0 += s * weight;
                e.1.push(tid);
            }
        }
        let mut out: Vec<(u32, f32, Vec<u32>)> =
            acc.into_iter().map(|(d, (s, t))| (d, s, t)).collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        out
    }
}

/// Query terms that exist in the vocabulary, as ids with weights.
pub fn query_ids(vocab: &Vocab, q: &Query) -> Vec<(u32, f32)> {
    q.terms
        .iter()
        .filter_map(|(t, w)| vocab.get(t).map(|id| (id, *w)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_identifiers_and_stems() {
        assert_eq!(
            split_words("verifyJWTToken get_user_by_id HTTPServer2"),
            [
                "verify", "jwt", "token", "get", "user", "by", "id", "http", "server", "2"
            ]
        );
        for (a, b) in [
            ("authentication", "authenticat"),
            ("authenticated", "authenticat"),
            ("authenticator", "authenticat"),
            ("authenticate", "authenticat"),
            ("validation", "validat"),
            ("expired", "expir"),
            ("expires", "expir"),
            ("expiring", "expir"),
            ("tokens", "token"),
            ("users", "user"),
            ("logged", "log"),
            ("running", "run"),
            ("matches", "match"),
            ("files", "fil"),
            ("file", "fil"),
            ("status", "status"),
            ("class", "class"),
            ("policies", "policy"),
            ("middleware", "middlewar"),
            ("free", "free"),
        ] {
            assert_eq!(stem(a), b, "{a}");
        }
        assert_eq!(
            terms("Fix the bug in verifyToken when users log in"),
            ["verify", "token", "user", "log"]
        );
    }

    #[test]
    fn analyze_translates_indonesian_and_expands_concepts() {
        let q = analyze("perbaiki bug autentikasi: login gagal walau kata sandi benar");
        let primary = q.primary();
        assert!(primary.contains(&"authenticat"), "{q:?}");
        assert!(primary.contains(&"login"), "{q:?}");
        assert!(primary.contains(&"password"), "{q:?}");
        assert!(!primary.contains(&"perbaiki") && !primary.contains(&"gagal"));
        let expanded = q.expanded();
        assert!(
            expanded.contains(&"session") && expanded.contains(&"credential"),
            "{q:?}"
        );
        assert_eq!(q.weight("login"), Some(1.0));
        assert!(
            q.weight("jwt").is_none(),
            "only groups of matched terms expand"
        );
        let q = analyze("token refresh rejects valid users");
        assert_eq!(q.weight("jwt"), Some(0.35));
    }

    #[test]
    fn bm25_ranks_specific_matches_first() {
        let mut v = Vocab::default();
        let mut idx = Bm25::default();
        let mut add = |parts: &[(&str, u16)], v: &mut Vocab| {
            let (tf, len) = term_freqs(v, parts);
            idx.add(&tf, len)
        };
        let a = add(
            &[
                ("src/services/token.service.ts", 3),
                ("verifyToken signToken jwt decode", 1),
            ],
            &mut v,
        );
        let b = add(
            &[
                ("src/routes/payment.routes.ts", 3),
                ("charge refund amount token", 1),
            ],
            &mut v,
        );
        let c = add(&[("src/utils/logger.ts", 3), ("log info warn", 1)], &mut v);
        let hits = idx.search(&query_ids(&v, &analyze("verify jwt token")));
        assert_eq!(hits[0].0, a);
        assert!(hits.iter().any(|h| h.0 == b));
        assert!(!hits.iter().any(|h| h.0 == c));
        assert!(idx.idf(v.get("jwt").unwrap()) > idx.idf(v.get("token").unwrap()));
        assert_eq!(idx.idf(9999), 0.0);
        assert_eq!(idx.df(v.get("token").unwrap()), 2);
    }
}
