//! Language detection and line-based extraction of symbols and imports.
//!
//! This is not a parser. Definitions are found with one regular expression
//! per construct and language, and a definition's end is found by matching
//! braces (skipping strings and comments) or, for Python and Ruby, by
//! indentation. That covers the common layouts of real code well enough to
//! locate files and line ranges; it can miss definitions produced by
//! macros or unusual formatting. Exact answers come from a language server
//! when one is available (`lsp.rs`).

use std::sync::OnceLock;

use regex::Regex;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    Rust,
    TypeScript,
    JavaScript,
    Python,
    Go,
    Java,
    Kotlin,
    CSharp,
    C,
    Cpp,
    Ruby,
    Php,
    Swift,
    Markdown,
    Config,
    Other,
}

impl Lang {
    pub fn from_path(path: &str) -> Lang {
        let name = path.rsplit('/').next().unwrap_or(path);
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "dockerfile" | "makefile" | "cargo.lock" | "package-lock.json"
        ) {
            return Lang::Config;
        }
        let ext = lower.rsplit_once('.').map_or("", |(_, e)| e);
        match ext {
            "rs" => Lang::Rust,
            "ts" | "tsx" | "mts" | "cts" => Lang::TypeScript,
            "js" | "jsx" | "mjs" | "cjs" => Lang::JavaScript,
            "py" | "pyi" => Lang::Python,
            "go" => Lang::Go,
            "java" => Lang::Java,
            "kt" | "kts" => Lang::Kotlin,
            "cs" => Lang::CSharp,
            "c" | "h" => Lang::C,
            "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => Lang::Cpp,
            "rb" => Lang::Ruby,
            "php" => Lang::Php,
            "swift" => Lang::Swift,
            "md" | "mdx" | "rst" | "txt" => Lang::Markdown,
            "toml" | "yaml" | "yml" | "json" | "ini" | "cfg" | "conf" | "xml" | "gradle"
            | "properties" | "env" | "lock" | "sql" | "proto" | "graphql" | "sh" | "ps1" => {
                Lang::Config
            }
            _ => Lang::Other,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Lang::Rust => "rust",
            Lang::TypeScript => "typescript",
            Lang::JavaScript => "javascript",
            Lang::Python => "python",
            Lang::Go => "go",
            Lang::Java => "java",
            Lang::Kotlin => "kotlin",
            Lang::CSharp => "csharp",
            Lang::C => "c",
            Lang::Cpp => "cpp",
            Lang::Ruby => "ruby",
            Lang::Php => "php",
            Lang::Swift => "swift",
            Lang::Markdown => "markdown",
            Lang::Config => "config",
            Lang::Other => "other",
        }
    }

    pub fn is_code(self) -> bool {
        !matches!(self, Lang::Markdown | Lang::Config | Lang::Other)
    }

    fn indent_based(self) -> bool {
        matches!(self, Lang::Python | Lang::Ruby)
    }

    fn hash_comments(self) -> bool {
        matches!(self, Lang::Python | Lang::Ruby)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SymbolKind {
    Function,
    Method,
    Class,
    Struct,
    Enum,
    Trait,
    Interface,
    Type,
    Module,
    Impl,
    Const,
    Macro,
    Route,
    Test,
}

impl SymbolKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Method => "method",
            Self::Class => "class",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Trait => "trait",
            Self::Interface => "interface",
            Self::Type => "type",
            Self::Module => "module",
            Self::Impl => "impl",
            Self::Const => "const",
            Self::Macro => "macro",
            Self::Route => "route",
            Self::Test => "test",
        }
    }

    /// Kinds that can contain methods.
    pub fn is_container(self) -> bool {
        matches!(
            self,
            Self::Class | Self::Struct | Self::Trait | Self::Interface | Self::Impl | Self::Enum
        )
    }

    pub fn is_callable(self) -> bool {
        matches!(self, Self::Function | Self::Method | Self::Test)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RawSymbol {
    pub name: String,
    pub kind: SymbolKind,
    /// 1-based first line.
    pub line: usize,
    /// 1-based last line (same as `line` for one-line declarations).
    pub end_line: usize,
    /// Enclosing class, impl, trait or interface name.
    pub container: Option<String>,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RawImport {
    /// Module path or file specifier as written (`./token.service`, `crate::a::b`).
    pub spec: String,
    pub line: usize,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Extracted {
    pub symbols: Vec<RawSymbol>,
    pub imports: Vec<RawImport>,
}

struct Def {
    re: Regex,
    kind: SymbolKind,
    /// Capture group holding the name.
    name: usize,
    /// The regex can only match lines that contain one of these.
    needles: &'static [&'static str],
}

struct Patterns {
    defs: Vec<Def>,
    imports: Vec<Regex>,
    /// An import pattern can only match lines that contain one of these.
    import_needles: &'static [&'static str],
}

/// `needles`: the regex can only match lines containing one of these
/// (checked first, so most lines skip the regex). Empty means every line.
fn def(re: &str, kind: SymbolKind, name: usize, needles: &'static [&'static str]) -> Def {
    Def {
        re: Regex::new(re).expect("built-in symbol pattern"),
        kind,
        name,
        needles,
    }
}

fn re(s: &str) -> Regex {
    Regex::new(s).expect("built-in import pattern")
}

fn patterns(lang: Lang) -> Option<&'static Patterns> {
    use SymbolKind::*;
    static RUST: OnceLock<Patterns> = OnceLock::new();
    static TS: OnceLock<Patterns> = OnceLock::new();
    static PY: OnceLock<Patterns> = OnceLock::new();
    static GO: OnceLock<Patterns> = OnceLock::new();
    static JVM: OnceLock<Patterns> = OnceLock::new();
    static CS: OnceLock<Patterns> = OnceLock::new();
    static CLIKE: OnceLock<Patterns> = OnceLock::new();
    static RUBY: OnceLock<Patterns> = OnceLock::new();
    static PHP: OnceLock<Patterns> = OnceLock::new();
    static SWIFT: OnceLock<Patterns> = OnceLock::new();
    const VIS: &str = r"(?:pub(?:\s*\([^)]*\))?\s+)?";
    Some(match lang {
        Lang::Rust => RUST.get_or_init(|| Patterns {
            import_needles: &["use ", "mod ", "crate::", "super::"],
            defs: vec![
                def(&format!(r"^\s*{VIS}(?:default\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?(?:extern\s+\S+\s+)?fn\s+([A-Za-z_]\w*)"), Function, 1, &["fn"]),
                def(&format!(r"^\s*{VIS}struct\s+([A-Za-z_]\w*)"), Struct, 1, &["struct"]),
                def(&format!(r"^\s*{VIS}union\s+([A-Za-z_]\w*)"), Struct, 1, &["union"]),
                def(&format!(r"^\s*{VIS}enum\s+([A-Za-z_]\w*)"), Enum, 1, &["enum"]),
                def(&format!(r"^\s*{VIS}(?:unsafe\s+)?trait\s+([A-Za-z_]\w*)"), Trait, 1, &["trait"]),
                def(&format!(r"^\s*{VIS}type\s+([A-Za-z_]\w*)"), Type, 1, &["type"]),
                def(&format!(r"^\s*{VIS}mod\s+([A-Za-z_]\w*)\s*\{{"), Module, 1, &["mod"]),
                def(&format!(r"^\s*{VIS}(?:const|static)\s+(?:mut\s+)?([A-Z_][A-Z0-9_]*)\s*:"), Const, 1, &["const", "static"]),
                def(r"^\s*macro_rules!\s*([A-Za-z_]\w*)", Macro, 1, &["macro_rules"]),
                def(r"^\s*(?:unsafe\s+)?impl\b(?:\s*<[^>{]*>)?\s+(?:[!\w:<>, ]+?\s+for\s+)?(?:\w+::)*([A-Za-z_]\w*)", Impl, 1, &["impl"]),
            ],
            imports: vec![
                re(r"^\s*(?:pub(?:\([^)]*\))?\s+)?use\s+([^;]+);"),
                re(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_]\w*)\s*;"),
                re(r"\b((?:crate|super)(?:::[A-Za-z_]\w*)+)"),
            ],
        }),
        Lang::TypeScript | Lang::JavaScript => TS.get_or_init(|| Patterns {
            import_needles: &["import", "export", "require("],
            defs: vec![
                def(r"^\s*(?:export\s+)?(?:default\s+)?(?:declare\s+)?(?:async\s+)?function\s*\*?\s*([A-Za-z_$][\w$]*)", Function, 1, &["function"]),
                def(r"^\s*(?:export\s+)?(?:default\s+)?(?:declare\s+)?(?:abstract\s+)?class\s+([A-Za-z_$][\w$]*)", Class, 1, &["class"]),
                def(r"^\s*(?:export\s+)?(?:declare\s+)?interface\s+([A-Za-z_$][\w$]*)", Interface, 1, &["interface"]),
                def(r"^\s*(?:export\s+)?(?:declare\s+)?type\s+([A-Za-z_$][\w$]*)\s*(?:<[^=]*>)?\s*=", Type, 1, &["type"]),
                def(r"^\s*(?:export\s+)?(?:declare\s+)?(?:const\s+)?enum\s+([A-Za-z_$][\w$]*)", Enum, 1, &["enum"]),
                def(r"^\s*(?:export\s+)?(?:const|let|var)\s+([A-Za-z_$][\w$]*)\s*(?::[^=]+)?=\s*(?:async\s+)?(?:function\b|\([^)]*\)\s*(?::[^=]+)?=>|[A-Za-z_$][\w$]*\s*=>)", Function, 1, &["=>", "function"]),
                def(r"^\s+(?:(?:public|private|protected|static|async|readonly|override|abstract|get|set)\s+)*(?:async\s+)?\*?([A-Za-z_$][\w$]*)\s*(?:<[^>]*>)?\s*\([^)]*\)?\s*(?::\s*[^={;]+)?\s*\{\s*$", Method, 1, &["{"]),
                def(r#"\b(?:app|router|server|api|route|r)\.(get|post|put|patch|delete|all|use)\(\s*['"`]([^'"`]+)['"`]"#, Route, 2, &[".get(", ".post(", ".put(", ".patch(", ".delete(", ".all(", ".use("]),
                def(r#"^\s*(?:it|test|describe)(?:\.\w+)?\(\s*['"`]([^'"`]+)['"`]"#, Test, 1, &["it(", "test(", "describe(", "it.", "test.", "describe."]),
                def(r"^(?:export\s+)?const\s+([A-Z_][A-Z0-9_]*)\s*=", Const, 1, &["const"]),
            ],
            imports: vec![
                re(r#"^\s*(?:import|export)\b[^'"]*?\bfrom\s+['"]([^'"]+)['"]"#),
                re(r#"^\s*import\s+['"]([^'"]+)['"]"#),
                re(r#"\brequire\(\s*['"]([^'"]+)['"]\s*\)"#),
                re(r#"\bimport\(\s*['"]([^'"]+)['"]\s*\)"#),
            ],
        }),
        Lang::Python => PY.get_or_init(|| Patterns {
            import_needles: &["import"],
            defs: vec![
                def(r"^\s*(?:async\s+)?def\s+([A-Za-z_]\w*)", Function, 1, &["def"]),
                def(r"^\s*class\s+([A-Za-z_]\w*)", Class, 1, &["class"]),
                def(r#"^\s*@\w+(?:\.\w+)*\.(get|post|put|patch|delete|route|api_route)\(\s*['"]([^'"]+)['"]"#, Route, 2, &["@"]),
                def(r"^([A-Z_][A-Z0-9_]*)\s*(?::[^=]+)?=", Const, 1, &["="]),
            ],
            imports: vec![
                re(r"^\s*from\s+([.\w]+)\s+import\s+\(?\s*([^)#]*)"),
                re(r"^\s*import\s+([\w.]+(?:\s*,\s*[\w.]+)*)"),
            ],
        }),
        Lang::Go => GO.get_or_init(|| Patterns {
            import_needles: &["\""],
            defs: vec![
                def(r"^func\s+\([^)]*\)\s*([A-Za-z_]\w*)", Method, 1, &["func"]),
                def(r"^func\s+([A-Za-z_]\w*)", Function, 1, &["func"]),
                def(r"^type\s+([A-Za-z_]\w*)\s+struct\b", Struct, 1, &["struct"]),
                def(r"^type\s+([A-Za-z_]\w*)\s+interface\b", Interface, 1, &["interface"]),
                def(r"^type\s+([A-Za-z_]\w*)\s+", Type, 1, &["type"]),
            ],
            imports: vec![re(r#"^\s*(?:import\s+)?(?:[\w.]+\s+)?"([^"]+)"\s*$"#)],
        }),
        Lang::Java | Lang::Kotlin => JVM.get_or_init(|| Patterns {
            import_needles: &["import"],
            defs: vec![
                def(r"^\s*(?:(?:public|private|protected|internal|static|final|abstract|sealed|open|data|inner|enum|annotation)\s+)*(?:class|object)\s+([A-Za-z_]\w*)", Class, 1, &["class", "object"]),
                def(r"^\s*(?:(?:public|private|protected|internal|static|sealed|fun)\s+)*interface\s+([A-Za-z_]\w*)", Interface, 1, &["interface"]),
                def(r"^\s*(?:(?:public|private|protected|internal|static)\s+)*enum\s+([A-Za-z_]\w*)", Enum, 1, &["enum"]),
                def(r"^\s*(?:(?:public|private|protected|internal|static)\s+)*record\s+([A-Za-z_]\w*)", Struct, 1, &["record"]),
                def(r"^\s*(?:(?:public|private|protected|internal|override|open|suspend|inline|operator|abstract|final)\s+)*fun\s+(?:<[^>]+>\s*)?(?:[\w.]+\.)?([A-Za-z_]\w*)\s*\(", Function, 1, &["fun"]),
                def(r"^\s+(?:(?:public|private|protected|static|final|abstract|synchronized|native|default)\s+)+(?:<[^>]+>\s+)?[\w<>\[\],.?]+(?:\s*<[^>]*>)?\s+([A-Za-z_]\w*)\s*\(", Method, 1, &["("]),
            ],
            imports: vec![re(r"^\s*import\s+(?:static\s+)?([\w.]+(?:\.\*)?)")],
        }),
        Lang::CSharp => CS.get_or_init(|| Patterns {
            import_needles: &["using"],
            defs: vec![
                def(r"^\s*(?:(?:public|private|protected|internal|static|sealed|abstract|partial|readonly)\s+)*(?:class|record)\s+([A-Za-z_]\w*)", Class, 1, &["class", "record"]),
                def(r"^\s*(?:(?:public|private|protected|internal|partial)\s+)*interface\s+([A-Za-z_]\w*)", Interface, 1, &["interface"]),
                def(r"^\s*(?:(?:public|private|protected|internal|readonly)\s+)*struct\s+([A-Za-z_]\w*)", Struct, 1, &["struct"]),
                def(r"^\s*(?:(?:public|private|protected|internal)\s+)*enum\s+([A-Za-z_]\w*)", Enum, 1, &["enum"]),
                def(r"^\s+(?:(?:public|private|protected|internal|static|virtual|override|abstract|async|sealed|extern|new)\s+)+[\w<>\[\],.?]+(?:\s*<[^>]*>)?\s+([A-Za-z_]\w*)\s*(?:<[^>]*>)?\s*\(", Method, 1, &["("]),
            ],
            imports: vec![re(r"^\s*using\s+(?:static\s+)?([\w.]+)\s*;")],
        }),
        Lang::C | Lang::Cpp => CLIKE.get_or_init(|| Patterns {
            import_needles: &["include"],
            defs: vec![
                def(r"^\s*(?:typedef\s+)?struct\s+([A-Za-z_]\w*)\s*\{?\s*$", Struct, 1, &["struct"]),
                def(r"^\s*(?:template\s*<[^>]*>\s*)?class\s+([A-Za-z_]\w*)", Class, 1, &["class"]),
                def(r"^\s*(?:typedef\s+)?enum\s+(?:class\s+)?([A-Za-z_]\w*)", Enum, 1, &["enum"]),
                def(r"^\s*namespace\s+([A-Za-z_]\w*)", Module, 1, &["namespace"]),
                def(r"^(?:static\s+|inline\s+|extern\s+|virtual\s+|const\s+|unsigned\s+|signed\s+)*[A-Za-z_][\w:<>,*&\s]*?[\s*&]((?:[A-Za-z_]\w*::)*~?[A-Za-z_]\w*)\s*\([^;]*$", Function, 1, &["("]),
                def(r"^\s*#define\s+([A-Za-z_]\w*)", Macro, 1, &["#define"]),
            ],
            imports: vec![re(r#"^\s*#\s*include\s+"([^"]+)""#)],
        }),
        Lang::Ruby => RUBY.get_or_init(|| Patterns {
            import_needles: &["require"],
            defs: vec![
                def(r"^\s*def\s+(?:self\.)?([A-Za-z_]\w*[?!=]?)", Function, 1, &["def"]),
                def(r"^\s*class\s+([A-Z]\w*)", Class, 1, &["class"]),
                def(r"^\s*module\s+([A-Z]\w*)", Module, 1, &["module"]),
            ],
            imports: vec![re(r#"^\s*require(?:_relative)?\s*\(?\s*['"]([^'"]+)['"]"#)],
        }),
        Lang::Php => PHP.get_or_init(|| Patterns {
            import_needles: &["require", "include", "use "],
            defs: vec![
                def(r"^\s*(?:(?:public|private|protected|static|abstract|final)\s+)*function\s+&?([A-Za-z_]\w*)", Function, 1, &["function"]),
                def(r"^\s*(?:(?:abstract|final|readonly)\s+)*class\s+([A-Za-z_]\w*)", Class, 1, &["class"]),
                def(r"^\s*interface\s+([A-Za-z_]\w*)", Interface, 1, &["interface"]),
                def(r"^\s*trait\s+([A-Za-z_]\w*)", Trait, 1, &["trait"]),
            ],
            imports: vec![
                re(r#"\b(?:require|include)(?:_once)?\s*\(?\s*['"]([^'"]+)['"]"#),
                re(r"^\s*use\s+([\w\\]+)"),
            ],
        }),
        Lang::Swift => SWIFT.get_or_init(|| Patterns {
            import_needles: &["import"],
            defs: vec![
                def(r"^\s*(?:(?:public|private|internal|fileprivate|open|static|final|override|@\w+)\s+)*func\s+([A-Za-z_]\w*)", Function, 1, &["func"]),
                def(r"^\s*(?:(?:public|private|internal|fileprivate|open|final)\s+)*(?:class|actor)\s+([A-Za-z_]\w*)", Class, 1, &["class", "actor"]),
                def(r"^\s*(?:(?:public|private|internal|fileprivate)\s+)*struct\s+([A-Za-z_]\w*)", Struct, 1, &["struct"]),
                def(r"^\s*(?:(?:public|private|internal|fileprivate)\s+)*enum\s+([A-Za-z_]\w*)", Enum, 1, &["enum"]),
                def(r"^\s*(?:(?:public|private|internal|fileprivate)\s+)*protocol\s+([A-Za-z_]\w*)", Interface, 1, &["protocol"]),
            ],
            imports: vec![re(r"^\s*import\s+([\w.]+)")],
        }),
        _ => return None,
    })
}

/// Words that look like calls or methods but are control flow.
pub const KEYWORDS: &[&str] = &[
    "if",
    "else",
    "for",
    "while",
    "loop",
    "match",
    "switch",
    "case",
    "catch",
    "return",
    "function",
    "fn",
    "new",
    "typeof",
    "sizeof",
    "await",
    "yield",
    "with",
    "elif",
    "except",
    "lambda",
    "super",
    "constructor",
    "do",
    "try",
    "throw",
    "assert",
    "print",
    "defined",
    "foreach",
    "using",
    "when",
    "Some",
    "Ok",
    "Err",
    "None",
    "self",
    "Self",
    "this",
    "import",
    "require",
    "export",
    "async",
];

/// Lexer state carried across lines while matching braces.
#[derive(Default, Clone, Copy)]
struct Lex {
    block_comment: bool,
}

/// Brace delta of one line, skipping strings and comments. Returns
/// (opens, closes, first `;` seen at the line's start depth before any `{`).
fn scan_line(line: &str, lang: Lang, st: &mut Lex) -> (i32, i32, bool) {
    let b = line.as_bytes();
    let (mut opens, mut closes, mut semi_first) = (0, 0, false);
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if st.block_comment {
            if c == b'*' && b.get(i + 1) == Some(&b'/') {
                st.block_comment = false;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        match c {
            b'/' if b.get(i + 1) == Some(&b'/') => break,
            b'/' if b.get(i + 1) == Some(&b'*') => {
                st.block_comment = true;
                i += 2;
                continue;
            }
            b'#' if lang.hash_comments() => break,
            b'"' | b'`' => {
                let q = c;
                i += 1;
                while i < b.len() && b[i] != q {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'\'' => {
                // Rust lifetimes ('a) are not strings; a char literal closes within 4 bytes.
                let close = b[i + 1..].iter().take(5).position(|&x| x == b'\'');
                match close {
                    Some(n) if lang != Lang::Rust || n <= 3 => i += n + 1,
                    _ if lang != Lang::Rust => {
                        // Unterminated within a few bytes: a normal quoted string.
                        i += 1;
                        while i < b.len() && b[i] != b'\'' {
                            if b[i] == b'\\' {
                                i += 1;
                            }
                            i += 1;
                        }
                    }
                    _ => {}
                }
            }
            b'{' => opens += 1,
            b'}' => closes += 1,
            b';' if opens == 0 && closes == 0 => semi_first = true,
            _ => {}
        }
        i += 1;
    }
    (opens, closes, semi_first)
}

fn indent_of(line: &str) -> usize {
    line.chars()
        .take_while(|c| c.is_whitespace())
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

/// Last line (0-based) of the block that starts at `start`.
fn block_end(lines: &[&str], start: usize, lang: Lang) -> usize {
    const MAX_SPAN: usize = 5000;
    if lang.indent_based() {
        let base = indent_of(lines[start]);
        let mut end = start;
        let mut in_doc = false;
        for (k, l) in lines.iter().enumerate().skip(start + 1).take(MAX_SPAN) {
            let t = l.trim();
            if t.contains("\"\"\"") && t.matches("\"\"\"").count() == 1 {
                in_doc = !in_doc;
            }
            if t.is_empty() || in_doc || t.starts_with('#') {
                continue;
            }
            if indent_of(l) <= base {
                if lang == Lang::Ruby && t == "end" {
                    end = k;
                }
                break;
            }
            end = k;
        }
        return end;
    }
    let mut st = Lex::default();
    let mut depth = 0i32;
    let mut opened = false;
    for (k, l) in lines.iter().enumerate().skip(start).take(MAX_SPAN) {
        let (o, c, semi) = scan_line(l, lang, &mut st);
        if !opened && semi && o == 0 {
            return k;
        }
        if o > 0 {
            opened = true;
        }
        depth += o - c;
        if opened && depth <= 0 {
            return k;
        }
        // A declaration without a body on the next lines (Go, C prototypes).
        if !opened && k > start + 12 {
            return start;
        }
    }
    if opened {
        (start + MAX_SPAN).min(lines.len() - 1)
    } else {
        start
    }
}

fn clip(s: &str, max: usize) -> String {
    let t = s.trim();
    if t.chars().count() <= max {
        t.to_string()
    } else {
        format!("{}…", t.chars().take(max).collect::<String>())
    }
}

/// Rust `use` trees: `a::{b, c::{d, e}}` becomes `a::b`, `a::c::d`, `a::c::e`.
/// `x as y` keeps `x`; `a::{self}` becomes `a`; globs drop the `*`.
pub fn expand_use_tree(spec: &str) -> Vec<String> {
    let s = spec.split_whitespace().collect::<Vec<_>>().join(" ");
    let s = s.trim().trim_end_matches(';');
    fn go(prefix: &str, s: &str, out: &mut Vec<String>) {
        let s = s.trim();
        if let Some(open) = s.find('{') {
            let head = s[..open].trim();
            let Some(close) = s.rfind('}') else { return };
            let inner = &s[open + 1..close];
            let base = format!("{prefix}{head}");
            let mut depth = 0;
            let mut start = 0;
            for (i, c) in inner.char_indices() {
                match c {
                    '{' => depth += 1,
                    '}' => depth -= 1,
                    ',' if depth == 0 => {
                        go(&base, &inner[start..i], out);
                        start = i + 1;
                    }
                    _ => {}
                }
            }
            go(&base, &inner[start..], out);
        } else if !s.is_empty() {
            let item = s.split(" as ").next().unwrap_or(s).trim();
            let full = if item == "self" {
                prefix.trim_end_matches("::").to_string()
            } else {
                format!("{prefix}{item}")
            };
            let full = full.trim_end_matches("::*").trim_end_matches("::");
            if !full.is_empty() && full != "*" {
                out.push(full.to_string());
            }
        }
    }
    let mut out = Vec::new();
    go("", s, &mut out);
    out
}

/// Symbols and imports of one file.
pub fn extract(lang: Lang, text: &str) -> Extracted {
    let Some(p) = patterns(lang) else {
        return Extracted::default();
    };
    let lines: Vec<&str> = text.lines().collect();
    let mut symbols: Vec<RawSymbol> = Vec::new();
    let mut imports: Vec<RawImport> = Vec::new();
    let mut seen_imports = std::collections::HashSet::new();
    let mut st = Lex::default();
    for (i, line) in lines.iter().enumerate() {
        if line.len() > 2000 {
            continue;
        }
        let was_comment = st.block_comment;
        scan_line(line, lang, &mut st);
        let t = line.trim_start();
        if was_comment
            || t.starts_with("//")
            || t.starts_with("/*")
            || t.starts_with('*')
            || (lang.hash_comments() && t.starts_with('#'))
        {
            continue;
        }
        for d in &p.defs {
            if !d.needles.is_empty() && !d.needles.iter().any(|n| line.contains(n)) {
                continue;
            }
            let Some(c) = d.re.captures(line) else {
                continue;
            };
            let Some(m) = c.get(d.name) else { continue };
            let mut name = m.as_str().to_string();
            if matches!(d.kind, SymbolKind::Method | SymbolKind::Function)
                && KEYWORDS.contains(&name.as_str())
            {
                continue;
            }
            let mut kind = d.kind;
            if kind == SymbolKind::Route {
                let verb = c.get(1).map_or("", |v| v.as_str()).to_ascii_uppercase();
                name = format!("{verb} {name}");
            }
            if kind == SymbolKind::Function && is_test_fn(&lines, i, lang, &name) {
                kind = SymbolKind::Test;
            }
            let one_line = matches!(
                kind,
                SymbolKind::Route | SymbolKind::Const | SymbolKind::Macro
            ) && lang != Lang::Rust
                || (kind == SymbolKind::Macro && lang == Lang::C);
            let end = if one_line {
                i
            } else {
                block_end(&lines, i, lang)
            };
            symbols.push(RawSymbol {
                name,
                kind,
                line: i + 1,
                end_line: end + 1,
                container: None,
                signature: clip(line, 160),
            });
            break;
        }
        if !p.import_needles.iter().any(|n| line.contains(n)) {
            continue;
        }
        for r in &p.imports {
            for c in r.captures_iter(line) {
                let Some(m) = c.get(1) else { continue };
                let raw = m.as_str();
                let specs: Vec<String> = match lang {
                    Lang::Rust if raw.contains("::") || raw.contains('{') => expand_use_tree(raw),
                    Lang::Python if t.starts_with("import") => raw
                        .split(',')
                        .map(|s| s.split_whitespace().next().unwrap_or("").to_string())
                        .collect(),
                    // `from x.y import a, b as c` → x.y.a, x.y.b (resolution falls back to x.y).
                    Lang::Python => {
                        let names: Vec<String> = c
                            .get(2)
                            .map_or("", |n| n.as_str())
                            .split(',')
                            .filter_map(|n| n.split_whitespace().next())
                            .filter(|n| n.chars().all(|ch| ch.is_alphanumeric() || ch == '_'))
                            .map(|n| {
                                if raw.ends_with('.') {
                                    format!("{raw}{n}")
                                } else {
                                    format!("{raw}.{n}")
                                }
                            })
                            .collect();
                        if names.is_empty() {
                            vec![raw.to_string()]
                        } else {
                            names
                        }
                    }
                    _ => vec![raw.to_string()],
                };
                for spec in specs {
                    let spec = spec.trim().to_string();
                    if spec.is_empty() || !seen_imports.insert(spec.clone()) {
                        continue;
                    }
                    imports.push(RawImport { spec, line: i + 1 });
                }
            }
        }
    }
    assign_containers(&mut symbols);
    Extracted { symbols, imports }
}

fn is_test_fn(lines: &[&str], i: usize, lang: Lang, name: &str) -> bool {
    match lang {
        Lang::Rust => lines[..i]
            .iter()
            .rev()
            .take(4)
            .take_while(|l| l.trim_start().starts_with("#[") || l.trim().is_empty())
            .any(|l| l.contains("test]") || l.contains("::test")),
        Lang::Python => name.starts_with("test_") || name.starts_with("test"),
        Lang::Go => name.starts_with("Test") || name.starts_with("Benchmark"),
        Lang::Java | Lang::Kotlin | Lang::CSharp => lines[..i]
            .iter()
            .rev()
            .take(3)
            .any(|l| l.contains("@Test") || l.contains("[Test") || l.contains("[Fact")),
        _ => false,
    }
}

/// Sets each symbol's container to the innermost enclosing container
/// symbol, and turns functions inside containers into methods.
fn assign_containers(symbols: &mut [RawSymbol]) {
    let spans: Vec<(usize, usize, String, SymbolKind)> = symbols
        .iter()
        .filter(|s| s.kind.is_container() && s.end_line > s.line)
        .map(|s| (s.line, s.end_line, s.name.clone(), s.kind))
        .collect();
    for s in symbols.iter_mut() {
        let inner = spans
            .iter()
            .filter(|(a, b, n, _)| *a < s.line && s.line <= *b && !(*a == s.line && *n == s.name))
            .min_by_key(|(a, b, _, _)| b - a);
        if let Some((_, _, name, _)) = inner {
            s.container = Some(name.clone());
            if s.kind == SymbolKind::Function {
                s.kind = SymbolKind::Method;
            }
        }
    }
}

/// Identifiers in `text`, for reference lookup and search.
pub fn identifiers(text: &str) -> impl Iterator<Item = &str> {
    let b = text.as_bytes();
    let mut i = 0;
    std::iter::from_fn(move || {
        let start_ok = |c: u8| c.is_ascii_alphabetic() || c == b'_' || c == b'$';
        let cont = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$';
        loop {
            while i < b.len() && !start_ok(b[i]) {
                // Skip digits that are part of a number or another word.
                if cont(b[i]) {
                    while i < b.len() && cont(b[i]) {
                        i += 1;
                    }
                } else {
                    i += 1;
                }
            }
            if i >= b.len() {
                return None;
            }
            let start = i;
            while i < b.len() && cont(b[i]) {
                i += 1;
            }
            let len = i - start;
            if (2..=80).contains(&len) {
                return Some(&text[start..i]);
            }
        }
    })
}

/// Call sites `name(`, `name!(`, `.name(` and `name::<T>(` on one line.
/// String literals and line comments are ignored.
pub fn calls_on_line(line: &str) -> Vec<(String, usize)> {
    static CALL: OnceLock<Regex> = OnceLock::new();
    let re = CALL.get_or_init(|| {
        Regex::new(r"([A-Za-z_$][\w$]*)\s*(?:!|::<[^>()]*>)?\s*\(").expect("call pattern")
    });
    let code = code_only(line);
    re.captures_iter(&code)
        .filter_map(|c| {
            let m = c.get(1)?;
            let name = m.as_str();
            (!KEYWORDS.contains(&name)).then(|| (name.to_string(), m.start()))
        })
        .collect()
}

/// The line with string contents blanked and any line comment removed,
/// so byte offsets still match the original.
fn code_only(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_str: Option<char> = None;
    let mut escaped = false;
    let mut chars = line.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if let Some(q) = in_str {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                in_str = None;
                out.push(c);
                continue;
            }
            out.extend(std::iter::repeat_n(' ', c.len_utf8()));
            continue;
        }
        match c {
            '"' | '`' => in_str = Some(c),
            '\'' if line[i + 1..].chars().nth(1) == Some('\'')
                || line[i + 1..].starts_with('\\') =>
            {
                in_str = Some('\'')
            }
            '/' if chars.peek().map(|x| x.1) == Some('/') => break,
            '#' if (i == 0 || line[..i].ends_with(' '))
                && !line[i..].starts_with("#[")
                && !line[i..].starts_with("#!")
                && !line[i..].starts_with("#include")
                && !line[i..].starts_with("#define") =>
            {
                break;
            }
            _ => {}
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(x: &Extracted) -> Vec<(String, &'static str, usize, usize, Option<String>)> {
        x.symbols
            .iter()
            .map(|s| {
                (
                    s.name.clone(),
                    s.kind.as_str(),
                    s.line,
                    s.end_line,
                    s.container.clone(),
                )
            })
            .collect()
    }

    #[test]
    fn rust_symbols_ranges_containers_tests_and_imports() {
        let src = r#"use crate::tools::{bash::BashTool, ToolContext};
use std::path::Path;
mod helper;

/// Doc with { brace
pub struct Gate {
    mode: Mode,
}

impl Gate {
    pub fn check(&self, s: &str) -> bool {
        let x = "}"; // }
        if s.is_empty() { return false; }
        crate::shell_risk::assess(s);
        true
    }
}

pub(crate) async fn run<'a>(x: &'a str) -> &'a str {
    x
}

trait Tool {
    fn name(&self) -> &str;
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn checks_things() {}
}
"#;
        let x = extract(Lang::Rust, src);
        let n = names(&x);
        assert!(n.contains(&("Gate".into(), "struct", 6, 8, None)), "{n:?}");
        assert!(n.contains(&("Gate".into(), "impl", 10, 17, None)), "{n:?}");
        assert!(
            n.contains(&("check".into(), "method", 11, 16, Some("Gate".into()))),
            "{n:?}"
        );
        assert!(
            n.contains(&("run".into(), "function", 19, 21, None)),
            "{n:?}"
        );
        assert!(
            n.contains(&("name".into(), "method", 24, 24, Some("Tool".into()))),
            "{n:?}"
        );
        assert!(
            n.contains(&("checks_things".into(), "test", 30, 30, Some("tests".into())))
                || n.iter().any(|s| s.0 == "checks_things" && s.1 == "test"),
            "{n:?}"
        );
        let specs: Vec<&str> = x.imports.iter().map(|i| i.spec.as_str()).collect();
        assert!(specs.contains(&"crate::tools::bash::BashTool"), "{specs:?}");
        assert!(specs.contains(&"crate::tools::ToolContext"), "{specs:?}");
        assert!(specs.contains(&"helper"), "{specs:?}");
        assert!(specs.contains(&"crate::shell_risk::assess"), "{specs:?}");
    }

    #[test]
    fn typescript_functions_classes_methods_routes_and_imports() {
        let src = r#"import { verifyToken } from '../services/token.service';
import express from "express";
const db = require('./db');

export async function requireAuth(req, res, next) {
  const header = req.headers.authorization ?? '';
  if (!header.startsWith('Bearer ')) { return res.status(401).end(); }
  next();
}

export const login = async (req: Request, res: Response) => {
  return res.json({ ok: true });
};

export class UserService {
  async findByEmail(email: string): Promise<User | null> {
    return db.users.find((u) => u.email === email);
  }
}

router.post('/login', login);
describe('auth', () => {});
"#;
        let x = extract(Lang::TypeScript, src);
        let n = names(&x);
        assert!(
            n.contains(&("requireAuth".into(), "function", 5, 9, None)),
            "{n:?}"
        );
        assert!(
            n.contains(&("login".into(), "function", 11, 13, None)),
            "{n:?}"
        );
        assert!(
            n.contains(&("UserService".into(), "class", 15, 19, None)),
            "{n:?}"
        );
        assert!(
            n.contains(&(
                "findByEmail".into(),
                "method",
                16,
                18,
                Some("UserService".into())
            )),
            "{n:?}"
        );
        assert!(
            n.iter().any(|s| s.0 == "POST /login" && s.1 == "route"),
            "{n:?}"
        );
        assert!(n.iter().any(|s| s.0 == "auth" && s.1 == "test"), "{n:?}");
        let specs: Vec<&str> = x.imports.iter().map(|i| i.spec.as_str()).collect();
        assert_eq!(specs, ["../services/token.service", "express", "./db"]);
    }

    #[test]
    fn python_go_java_ruby_basics() {
        let py = "from .models import Order\nimport app.db, os\n\nclass OrderService:\n    def total(self, order):\n        return sum(i.price for i in order.items)\n\n    def apply(self):\n        pass\n\ndef test_total():\n    assert True\n\n@router.get('/orders')\ndef list_orders():\n    return []\n";
        let x = extract(Lang::Python, py);
        let n = names(&x);
        assert!(
            n.contains(&("OrderService".into(), "class", 4, 9, None)),
            "{n:?}"
        );
        assert!(
            n.contains(&("total".into(), "method", 5, 6, Some("OrderService".into()))),
            "{n:?}"
        );
        assert!(
            n.iter().any(|s| s.0 == "test_total" && s.1 == "test"),
            "{n:?}"
        );
        assert!(
            n.iter().any(|s| s.0 == "GET /orders" && s.1 == "route"),
            "{n:?}"
        );
        let specs: Vec<&str> = x.imports.iter().map(|i| i.spec.as_str()).collect();
        assert_eq!(specs, [".models.Order", "app.db", "os"]);

        let go = "package auth\n\nimport (\n\t\"fmt\"\n\tjwt \"github.com/x/jwt\"\n)\n\ntype Claims struct {\n\tSub string\n}\n\nfunc (c *Claims) Valid() error {\n\treturn nil\n}\n\nfunc TestValid(t *testing.T) {\n}\n";
        let x = extract(Lang::Go, go);
        let n = names(&x);
        assert!(
            n.contains(&("Claims".into(), "struct", 8, 10, None)),
            "{n:?}"
        );
        assert!(
            n.contains(&("Valid".into(), "method", 12, 14, None)),
            "{n:?}"
        );
        assert!(
            n.iter().any(|s| s.0 == "TestValid" && s.1 == "test"),
            "{n:?}"
        );
        let specs: Vec<&str> = x.imports.iter().map(|i| i.spec.as_str()).collect();
        assert_eq!(specs, ["fmt", "github.com/x/jwt"]);

        let java = "package a;\nimport com.acme.auth.TokenService;\n\npublic class AuthController {\n    public ResponseEntity<User> login(String user) {\n        return null;\n    }\n}\n";
        let x = extract(Lang::Java, java);
        let n = names(&x);
        assert!(
            n.contains(&("AuthController".into(), "class", 4, 8, None)),
            "{n:?}"
        );
        assert!(
            n.contains(&(
                "login".into(),
                "method",
                5,
                7,
                Some("AuthController".into())
            )),
            "{n:?}"
        );
        assert_eq!(x.imports[0].spec, "com.acme.auth.TokenService");

        let rb = "require_relative 'token'\nclass Session\n  def valid?\n    true\n  end\nend\n";
        let x = extract(Lang::Ruby, rb);
        let n = names(&x);
        assert!(
            n.contains(&("valid?".into(), "method", 3, 5, Some("Session".into()))),
            "{n:?}"
        );
        assert_eq!(x.imports[0].spec, "token");
    }

    #[test]
    fn use_trees_and_calls() {
        assert_eq!(
            expand_use_tree("crate::a::{b, c::{d, e as f}, self}"),
            [
                "crate::a::b",
                "crate::a::c::d",
                "crate::a::c::e",
                "crate::a"
            ]
        );
        let calls: Vec<String> = calls_on_line(
            "if verify_token(t) { self.store.get::<u8>(k); println!(\"x(\"); } // skip(",
        )
        .into_iter()
        .map(|c| c.0)
        .collect();
        assert_eq!(calls, ["verify_token", "get", "println"]);
        assert_eq!(Lang::from_path("src/a.test.tsx"), Lang::TypeScript);
        assert_eq!(Lang::from_path("Cargo.toml"), Lang::Config);
    }
}
